//! Live status for one participant. A model request owns its own clock,
//! unreported byte count and retry handle, even when a worker name is reused.
use super::*;
use tokio::sync::oneshot;

mod rate;
use rate::Minute;

struct Inference {
    identity: Arc<()>,
    started: Instant,
    first: Option<Instant>,
    retry: Option<oneshot::Sender<()>>,
    bytes: usize,
    streamed: Minute<usize>,
    draft: Option<code::Draft>,
}

impl Inference {
    fn durations(&self, at: Instant) -> (Duration, Option<Duration>) {
        let wait = self.first.unwrap_or(at).duration_since(self.started);
        (wait, self.first.map(|first| at.duration_since(first)))
    }

    fn timing(&self, at: Instant, completed: bool) -> String {
        let (wait, stream) = self.durations(at);
        let wait = wait.as_secs_f64();
        match stream {
            Some(s) => format!("wait {wait:.1}s · stream {:.1}s", s.as_secs_f64()),
            None if completed => format!("{wait:.1}s · no streamed output"),
            None => format!("waiting {wait:.1}s"),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum End {
    Done,
    Failed,
    Cancelled,
    Stopped,
    Reviewed,
    Saved,
}

#[derive(Default)]
pub(super) enum Phase {
    #[default]
    Working,
    Thinking,
    Replying,
    Preparing(String),
    Assigning,
    Reviewing,
    Resting(Instant),
    BoardWait(Instant),
    Waiting,
    Finished(End),
}

#[derive(Default)]
pub(super) struct Member {
    pub transcript: transcript::Transcript,
    pub shell: Option<tools::ShellControl>,
    pub action: Option<activity::Action>,
    pub operation: Option<crate::operations::Operation>,
    pub phase: Phase,
    pub started: Option<Instant>,
    pub elapsed: Duration,
    request: Option<Inference>,
}

impl Member {
    pub fn state(&self) -> &str {
        match &self.phase {
            Phase::Working => self.action.as_ref().map_or("working", |a| &a.label),
            Phase::Replying => "replying",
            Phase::Thinking => "thinking",
            Phase::Preparing(label) => label,
            Phase::Assigning => "assigning",
            Phase::Reviewing => "reviewing",
            Phase::Resting(_) => "resting",
            Phase::BoardWait(_) => "waiting for posts",
            Phase::Waiting => "waiting for you",
            Phase::Finished(end) => match end {
                End::Done => "done",
                End::Failed => "failed",
                End::Cancelled => "cancelled",
                End::Stopped => "stopped",
                End::Reviewed => "reviewed",
                End::Saved => "saved posts",
            },
        }
    }

    pub fn coordinating(&self) -> bool {
        matches!(
            self.phase,
            Phase::Thinking | Phase::Replying | Phase::Assigning
        ) || matches!(self.phase, Phase::Working)
            && self.action.as_ref().is_none_or(|a| a.coordinating())
    }
    pub fn done(&self) -> bool {
        matches!(self.phase, Phase::Finished(_))
    }
    pub fn resting(&self) -> bool {
        matches!(self.phase, Phase::Resting(_) | Phase::BoardWait(_))
    }
    pub fn failed(&self) -> bool {
        matches!(self.phase, Phase::Finished(End::Failed))
    }
    pub fn icon(&self) -> &'static str {
        if self.failed() {
            "!"
        } else if self.done() {
            "·"
        } else {
            "●"
        }
    }

    pub fn shell(&self) -> Option<&tools::ShellControl> {
        self.shell.as_ref().filter(|s| s.active())
    }

    pub fn start_request(
        &mut self,
        meter: &mut Meter,
        started: Instant,
        retry: oneshot::Sender<()>,
    ) -> bool {
        self.started.get_or_insert(started);
        let replaced = self.end_request(meter);
        self.request = Some(Inference {
            identity: Arc::new(()),
            started,
            first: None,
            retry: Some(retry),
            bytes: 0,
            streamed: Minute::default(),
            draft: None,
        });
        // The lead signals its intent just before starting the request.
        if !matches!(self.phase, Phase::Assigning) {
            self.phase = Phase::Working;
        }
        replaced
    }

    pub fn preview(&mut self, draft: code::Draft) {
        if let Some(request) = &mut self.request {
            request.draft = Some(draft);
        }
    }

    pub fn draft(&self) -> Option<&code::Draft> {
        self.request.as_ref()?.draft.as_ref()
    }

    pub fn received(&mut self, meter: &Meter, bytes: usize, at: Instant) {
        if bytes > 0
            && let Some(request) = &mut self.request
        {
            request.first.get_or_insert(at);
            request.bytes += bytes;
            *request.streamed.bucket(meter.second(at)) += bytes;
        }
    }

    pub fn pending_bytes(&self) -> usize {
        self.request.as_ref().map_or(0, |r| r.bytes)
    }

    pub fn usage(
        &mut self,
        meter: &mut Meter,
        who: &str,
        tokens: Option<u64>,
        bytes: usize,
        at: Instant,
    ) {
        let count = meter.record(tokens, bytes, self.request.as_ref(), at);
        if matches!(self.phase, Phase::Assigning) {
            self.phase = Phase::Working;
        }
        if let Some(request) = self.request.take() {
            let mark = if tokens.is_none() { "~" } else { "" };
            meter.recent.push_back(format!(
                "{who} · {} · {mark}{count} tokens",
                request.timing(at, true)
            ));
            if meter.recent.len() > 12 {
                meter.recent.pop_front();
            }
        }
    }

    /// Discarded attempts may never receive a usage event. Account for the
    /// work once, then close the handle before any future assignment.
    fn end_request(&mut self, meter: &mut Meter) -> bool {
        let Some(request) = self.request.take() else {
            return false;
        };
        if request.bytes > 0 {
            meter.record(None, request.bytes, Some(&request), Instant::now());
        }
        true
    }

    pub fn finish(&mut self, meter: &mut Meter, end: End) {
        self.end_request(meter);
        self.action = None;
        self.shell = None;
        if !self.done() {
            if let Some(start) = self.started.take() {
                self.elapsed = start.elapsed()
            }
            self.phase = Phase::Finished(end);
        }
    }

    pub fn request_id(&self) -> Option<Arc<()>> {
        self.request
            .as_ref()
            .filter(|_| self.retryable())
            .map(|r| r.identity.clone())
    }
    pub fn retryable(&self) -> bool {
        self.request
            .as_ref()
            .and_then(|r| r.retry.as_ref())
            .is_some_and(|tx| !tx.is_closed())
    }

    pub fn take_retry(&mut self) -> Option<oneshot::Sender<()>> {
        self.request.as_mut()?.retry.take()
    }

    pub fn slow_request(&self) -> Option<(Instant, String)> {
        let request = self.request.as_ref()?;
        let now = Instant::now();
        if now.duration_since(request.started) < Duration::from_secs(10) {
            return None;
        }
        let (wait, stream) = request.durations(now);
        let label = if let Some(stream) = stream {
            let elapsed = format!("{}s · wait {}s", stream.as_secs(), wait.as_secs());
            if matches!(self.phase, Phase::Preparing(_)) {
                format!("{} · {elapsed}", self.state())
            } else {
                format!(
                    "{} {elapsed} · {:.1} KiB",
                    self.state(),
                    request.bytes as f64 / 1024.
                )
            }
        } else if matches!(self.phase, Phase::Assigning) {
            format!("assigning · model {}s · waiting", wait.as_secs())
        } else {
            format!("model {}s · waiting", wait.as_secs())
        };
        Some((request.started, label))
    }

    pub fn timing(&self) -> String {
        if self.resting() {
            return self.activity();
        }
        let elapsed = self.started.map(|t| t.elapsed()).unwrap_or(self.elapsed);
        self.slow_request()
            .map(|(_, label)| label)
            .unwrap_or_else(|| format!("{}s · {}", elapsed.as_secs(), self.state()))
    }

    pub fn activity(&self) -> String {
        if let Phase::Resting(deadline) | Phase::BoardWait(deadline) = self.phase {
            let left = deadline
                .saturating_duration_since(Instant::now())
                .as_secs_f64()
                .ceil();
            let mut label = format!("{} · {left:.0}s left", self.state());
            if let Some(next) = self.action.as_ref().and_then(activity::Action::next_check) {
                label.push_str(" · ");
                label.push_str(next);
            }
            return label;
        }
        self.slow_request()
            .map(|(_, s)| s)
            .unwrap_or_else(|| self.state().to_owned())
    }
}

#[derive(Default)]
pub(super) struct Meter {
    pub started: Option<Instant>,
    pub elapsed: Duration,
    pub tokens: u64,
    pub estimated: bool,
    pub(super) recent: VecDeque<String>,
    pub(super) minute: Minute<rate::Tokens>,
}
impl Meter {
    pub fn time(&self) -> Duration {
        self.started.map(|t| t.elapsed()).unwrap_or(self.elapsed)
    }
    pub fn finish(&mut self) {
        self.elapsed = self.time();
        self.started = None
    }
}

impl Ui {
    pub(super) fn output_tokens(&self) -> (u64, &'static str) {
        let pending: usize = self.members.values().map(Member::pending_bytes).sum();
        let tokens = self.meter.tokens + pending.div_ceil(4) as u64;
        let mark = if self.meter.estimated || pending > 0 {
            "~"
        } else {
            ""
        };
        (tokens, mark)
    }

    pub(super) fn show_usage(&mut self) {
        let (tokens, mark) = self.output_tokens();
        let mut lines = vec![format!(
            "Turn · {mark}{tokens} output tokens · {}",
            self.usage_label()
        )];
        if let Some(rates) = self.output_rates() {
            lines.push(format!("All agents · {}", rates.full()));
        }
        lines.push(self.context.history.breakdown());
        lines.extend(self.meter.recent.iter().cloned());
        let now = Instant::now();
        for (name, member) in &self.members {
            if let Some(request) = &member.request {
                lines.push(format!("{name} · {} · active", request.timing(now, false)));
            }
        }
        self.note(lines.join("\n"), LILAC);
    }
}
