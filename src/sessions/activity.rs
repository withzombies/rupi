//! Metadata for session inspection. Only work summaries belong in the
//! conversation after an interruption. A live stream is not evidence of work.
use super::{Progress, RECENT_ACTIONS, Record, Turn, dated_action};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use tokio::time::{Duration, Instant};

#[derive(Clone, Copy, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Checkpoint {
    #[default]
    Work,
    Activity,
    Worker,
}

#[derive(Default)]
pub(super) struct Activity {
    workers: VecDeque<String>,
    latest: Option<String>,
}

impl Activity {
    pub fn details(&self, unfinished: bool) -> impl Iterator<Item = &String> {
        self.workers
            .iter()
            .chain(self.latest.iter().filter(move |_| unfinished))
    }
}

impl Turn {
    pub(super) fn observe(&mut self, kind: Checkpoint, summary: String) {
        self.activity.latest = None;
        match kind {
            Checkpoint::Work => self.actions.push(summary),
            Checkpoint::Activity => self.activity.latest = Some(summary),
            Checkpoint::Worker => {
                let workers = &mut self.activity.workers;
                if workers.len() == RECENT_ACTIONS {
                    workers.pop_front();
                }
                workers.push_back(summary);
            }
        }
    }
}

#[derive(Default)]
pub(super) struct Timing {
    last_output: HashMap<String, Instant>,
    failed: HashSet<String>,
}

impl Progress {
    pub(super) fn record(&mut self, kind: Checkpoint, summary: String) -> Result<()> {
        if self.writer.is_none() {
            return Ok(());
        }
        let at = Some(time::OffsetDateTime::now_utc().unix_timestamp());
        if matches!(kind, Checkpoint::Work) {
            if self.recent.len() == RECENT_ACTIONS {
                self.recent.remove(0);
            }
            self.recent.push(dated_action(&summary, at));
        }
        self.checkpoint(&Record::Action { kind, summary, at })
    }

    pub(super) fn notice(&mut self, who: &str, kind: Checkpoint, label: &str) -> Result<()> {
        self.record(
            kind,
            format!("{} · {label}", crate::activity::short(who, 48)),
        )
    }

    pub(super) fn observe(&mut self, who: &str, event: &rupi::Event<'_>) -> Result<()> {
        use rupi::Event;
        let worker = match event {
            Event::Plan(todos) if who == "lead" && self.writer.is_some() => {
                return self.checkpoint(&Record::Plan {
                    todos: todos.to_vec(),
                });
            }
            Event::Shell(control) => {
                return self.notice(
                    who,
                    Checkpoint::Activity,
                    &format!("shell started · {} at launch", control.countdown()),
                );
            }
            Event::Start(_) => {
                self.timing.failed.remove(who);
                "worker started"
            }
            Event::WorkerCancelled(_) => {
                self.timing.failed.insert(who.into());
                "worker cancelled"
            }
            Event::WorkerFailed(_) => {
                self.timing.failed.insert(who.into());
                "worker failed"
            }
            Event::Done => {
                self.timing.last_output.remove(who);
                // Done also closes a failed assignment.
                if self.timing.failed.remove(who) {
                    return Ok(());
                }
                "worker finished"
            }
            Event::Thinking(s) | Event::Delta(s) if !s.is_empty() => return self.output(who),
            Event::Preparing(p) if p.added > 0 => return self.output(who),
            _ => return Ok(()),
        };
        self.notice(who, Checkpoint::Worker, worker)
    }

    fn output(&mut self, who: &str) -> Result<()> {
        const INTERVAL: Duration = Duration::from_secs(15);
        let now = Instant::now();
        if let Some(last) = self.timing.last_output.get_mut(who) {
            if now.duration_since(*last) < INTERVAL {
                return Ok(());
            }
            *last = now;
        } else {
            self.timing.last_output.insert(who.into(), now);
        }
        self.notice(who, Checkpoint::Activity, "model response activity")
    }
}
