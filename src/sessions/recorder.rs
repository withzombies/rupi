//! One in-flight record per agent and call ID. Replacing or dropping a
//! call discards its baseline and observed paths together. A recorder never
//! keeps a cancelled turn's journal locked across an await.
use super::{Checkpoint, Journal, Progress};
use crate::operations::{Operation, Tracker};
use crate::{
    activity::{self, Action},
    changes::ShellSnapshot,
};
use anyhow::Result;
use rupi::{Call, Event, ShellPhase};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, Weak},
};

#[derive(Clone)]
pub struct Recorder {
    operations: Arc<Mutex<Tracker>>,
    pub root: PathBuf,
    log: Weak<Mutex<Progress>>,
    calls: Arc<Mutex<HashMap<(String, String), InFlight>>>,
}

struct InFlight {
    action: Action,
    before: Option<ShellSnapshot>,
    recap: Option<String>,
}

#[cfg(test)]
impl Journal {
    pub fn recorder(&self) -> Recorder {
        Recorder::new(&self.workspace, Some(self))
    }
}

impl Recorder {
    pub fn new(root: &Path, journal: Option<&Journal>) -> Self {
        let turn_id = journal.and_then(|j| j.cursor.as_ref()).map_or_else(
            || {
                use std::sync::atomic::{AtomicU64, Ordering};
                static NEXT: AtomicU64 = AtomicU64::new(1);
                format!(
                    "local-{}-{}",
                    std::process::id(),
                    NEXT.fetch_add(1, Ordering::Relaxed)
                )
            },
            |cursor| format!("{}-{}", cursor.id, cursor.revision),
        );
        Self {
            operations: Arc::new(Mutex::new(Tracker::new(turn_id))),
            root: root.into(),
            log: journal
                .and_then(|journal| journal.pending.as_ref())
                .map(|pending| Arc::downgrade(&pending.log))
                .unwrap_or_default(),
            calls: Default::default(),
        }
    }

    pub fn turn_id(&self) -> String {
        self.operations.lock().unwrap().turn_id.clone()
    }

    /// Keep delivering events even if the journal becomes unavailable.
    fn track(
        &self,
        update: impl FnOnce(&mut Tracker) -> Vec<Operation>,
    ) -> (Vec<Operation>, Result<()>) {
        let mut tracker = self.operations.lock().unwrap();
        let operations = update(&mut tracker);
        let mut saved = Ok(());
        if !operations.is_empty()
            && let Some(log) = self.log.upgrade()
        {
            let mut progress = log.lock().unwrap();
            saved = operations.iter().try_for_each(|op| {
                progress.checkpoint(&super::Record::Operation {
                    operation: op.clone(),
                    at_ns: Some(super::database::now()?),
                })
            });
        }
        (operations, saved)
    }

    pub fn operations(&self, who: &str, event: &Event<'_>) -> (Vec<Operation>, Result<()>) {
        match event {
            Event::Tool(_)
            | Event::Result(_)
            | Event::FinishDecision { .. }
            | Event::Start(_)
            | Event::WorkerFailed(_)
            | Event::WorkerCancelled(_)
            | Event::Done => self.track(|tracker| tracker.event(who, event)),
            _ => (vec![], Ok(())),
        }
    }

    pub fn close(&self) -> (Vec<Operation>, Result<()>) {
        self.track(Tracker::close)
    }

    pub fn inferred(&self, who: &str, reply: &rupi::Reply) -> Result<()> {
        if let Some(log) = self.log.upgrade() {
            let log = log.lock().unwrap();
            if let Some(writer) = &log.writer {
                writer.inference(who, reply)?;
            }
        }
        Ok(())
    }

    pub fn admitted(&self, text: &str) -> Result<()> {
        if let Some(log) = self.log.upgrade() {
            log.lock().unwrap().checkpoint(&super::Record::Correction {
                text: text.to_owned(),
            })?;
        }
        Ok(())
    }

    pub fn recording(&self) -> bool {
        self.log.strong_count() != 0
    }

    pub fn phase(&self, who: &str, phase: rupi::RunPhase) -> Result<()> {
        use rupi::RunPhase;
        let Some(log) = self.log.upgrade() else {
            return Ok(());
        };
        let mut log = log.lock().unwrap();
        let label = match phase {
            RunPhase::ModelRequest => "model request started",
            RunPhase::WaitingForWorkers => "waiting for workers",
            RunPhase::WaitingForApproval => "waiting for approval",
            RunPhase::WaitingForAnswer => "waiting for an answer",
            RunPhase::PlanningAssignments => {
                return log.notice(
                    who,
                    Checkpoint::Worker,
                    "planning the next swarm assignments",
                );
            }
            RunPhase::WaitingForBoard(duration) => {
                return log.notice(
                    who,
                    Checkpoint::Activity,
                    &format!("waiting for board posts for up to {}s", duration.as_secs()),
                );
            }
            RunPhase::Resting(duration) => {
                return log.notice(
                    who,
                    Checkpoint::Activity,
                    &format!("resting for up to {} ms", duration.as_millis()),
                );
            }
            RunPhase::WorkerReports(count) => {
                let noun = if count == 1 { "report" } else { "reports" };
                return log.notice(
                    who,
                    Checkpoint::Worker,
                    &format!("received {count} worker {noun}"),
                );
            }
        };
        log.notice(who, Checkpoint::Activity, label)
    }

    pub async fn shell_boundary(&self, who: &str, call: &Call, phase: ShellPhase) {
        let key = (who.to_owned(), call.id.clone());
        // Keep the action registered while the blocking scan is pending.
        // Steering may cancel this future and still deliver a skipped result.
        let before = {
            let mut calls = self.calls.lock().unwrap();
            let Some(active) = calls.get_mut(&key) else {
                return;
            };
            active.before.take()
        };
        let root = self.root.clone();
        let report = tokio::task::spawn_blocking(move || match phase {
            ShellPhase::Before => (Some(ShellSnapshot::capture(&root)), None),
            ShellPhase::After => (
                None,
                before.and_then(|old| old.recap(&ShellSnapshot::capture(&root))),
            ),
        })
        .await;
        if let Ok((before, recap)) = report
            && let Some(active) = self.calls.lock().unwrap().get_mut(&key)
        {
            active.before = before;
            active.recap = recap;
        }
    }

    pub fn observe(&self, who: &str, event: &Event<'_>) -> Result<Option<String>> {
        match event {
            Event::Tool(c) => {
                let active = InFlight {
                    action: Action::begin(c, &self.root),
                    before: None,
                    recap: None,
                };
                self.calls
                    .lock()
                    .unwrap()
                    .insert((who.into(), c.id.clone()), active);
            }
            Event::Result(r) => {
                let Some(mut active) = self
                    .calls
                    .lock()
                    .unwrap()
                    .remove(&(who.into(), r.id.clone()))
                else {
                    return Ok(None);
                };
                if r.name == "bash"
                    && !active.action.background()
                    && let Some(counts) = activity::reported_counts(&r.content)
                {
                    active.recap = Some(match active.recap {
                        Some(paths) => format!("{counts} · {paths}"),
                        None => counts,
                    });
                }
                if let Some(log) = self.log.upgrade() {
                    if r.name == "continue_solo" && !r.error {
                        // This explains an idle roster. It is not an effect
                        // to replay into the conversation after interruption.
                        log.lock().unwrap().notice(
                            who,
                            Checkpoint::Worker,
                            &active.action.label,
                        )?;
                    } else if let Some(mut summary) = active.action.finish(who, r) {
                        if let Some(paths) = &active.recap {
                            summary.push_str(" · ");
                            summary.push_str(paths);
                        }
                        log.lock().unwrap().record(Checkpoint::Work, summary)?;
                    }
                }
                return Ok(active.recap);
            }
            _ => {
                if let Some(log) = self.log.upgrade() {
                    log.lock().unwrap().observe(who, event)?;
                }
            }
        }
        Ok(None)
    }
}
