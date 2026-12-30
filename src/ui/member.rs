//! Live status for one participant. A model request owns its own clock,
//! unreported byte count and retry handle, even when a worker name is reused.
use super::*;
use tokio::sync::oneshot;

struct Inference {
    started: tokio::time::Instant,
    retry: Option<oneshot::Sender<()>>,
    bytes: usize,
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
    Reviewing,
    Waiting,
    Finished(End),
}

#[derive(Default)]
pub(super) struct Member {
    pub transcript: transcript::Transcript,
    pub shell: Option<tools::ShellControl>,
    pub action: Option<activity::Action>,
    pub phase: Phase,
    request: Option<Inference>,
}

impl Member {
    pub fn state(&self) -> &str {
        match &self.phase {
            Phase::Working => self.action.as_ref().map_or("working", |a| &a.label),
            Phase::Replying => "replying",
            Phase::Thinking => "thinking",
            Phase::Preparing(label) => label,
            Phase::Reviewing => "reviewing",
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
        matches!(self.phase, Phase::Thinking | Phase::Replying)
            || matches!(self.phase, Phase::Working)
                && self.action.as_ref().is_none_or(|a| a.coordinating())
    }
    pub fn done(&self) -> bool {
        matches!(self.phase, Phase::Finished(_))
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
        started: tokio::time::Instant,
        retry: oneshot::Sender<()>,
    ) -> bool {
        let replaced = self.end_request(meter);
        self.request = Some(Inference {
            started,
            retry: Some(retry),
            bytes: 0,
        });
        self.phase = Phase::Working;
        replaced
    }

    pub fn received(&mut self, bytes: usize) {
        if let Some(request) = &mut self.request {
            request.bytes += bytes;
        }
    }

    pub fn pending_bytes(&self) -> usize {
        self.request.as_ref().map_or(0, |r| r.bytes)
    }

    pub fn usage(&mut self, meter: &mut Meter, tokens: Option<u64>, bytes: usize) {
        self.request = None;
        meter.record(tokens, bytes);
    }

    /// Discarded attempts may never receive a usage event. Account for the
    /// work once, then close the handle before any future assignment.
    fn end_request(&mut self, meter: &mut Meter) -> bool {
        let Some(request) = self.request.take() else {
            return false;
        };
        if request.bytes > 0 {
            meter.record(None, request.bytes);
        }
        true
    }

    pub fn finish(&mut self, meter: &mut Meter, end: End) {
        self.end_request(meter);
        self.action = None;
        self.shell = None;
        if !self.done() {
            self.phase = Phase::Finished(end);
        }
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

    pub fn slow_request(&self) -> Option<(tokio::time::Instant, String)> {
        let request = self.request.as_ref()?;
        let seconds = request.started.elapsed().as_secs();
        if seconds < 10 {
            return None;
        }
        let label = if request.bytes == 0 {
            format!("model {seconds}s · waiting")
        } else if matches!(self.phase, Phase::Preparing(_)) {
            format!("{} · {seconds}s", self.state())
        } else {
            format!(
                "{} {seconds}s · {:.1} KiB",
                self.state(),
                request.bytes as f64 / 1024.
            )
        };
        Some((request.started, label))
    }

    pub fn activity(&self) -> String {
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
}
impl Meter {
    pub fn time(&self) -> Duration {
        self.started.map(|t| t.elapsed()).unwrap_or(self.elapsed)
    }
    pub fn finish(&mut self) {
        self.elapsed = self.time();
        self.started = None
    }
    fn record(&mut self, tokens: Option<u64>, bytes: usize) {
        self.estimated |= tokens.is_none();
        self.tokens += tokens.unwrap_or(bytes.div_ceil(4) as u64);
    }
}
