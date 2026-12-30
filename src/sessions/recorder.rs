//! One in-flight record per agent and call ID. Replacing or dropping a
//! call discards its baseline and observed paths together. A recorder never
//! keeps a cancelled turn's journal locked across an await.
use super::{Journal, Progress, RECENT_ACTIONS, Record};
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

pub struct Recorder {
    pub root: PathBuf,
    log: Weak<Mutex<Progress>>,
    calls: Mutex<HashMap<(String, String), InFlight>>,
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
        Self {
            root: root.into(),
            log: journal
                .and_then(|journal| journal.pending.as_ref())
                .map(|pending| Arc::downgrade(&pending.log))
                .unwrap_or_default(),
            calls: Mutex::default(),
        }
    }

    pub fn recording(&self) -> bool {
        self.log.strong_count() != 0
    }

    pub async fn shell_boundary(&self, who: &str, call: &Call, phase: ShellPhase) {
        let key = (who.to_owned(), call.id.clone());
        let Some(mut active) = self.calls.lock().unwrap().remove(&key) else {
            return;
        };
        let root = self.root.clone();
        if let Ok(active) = tokio::task::spawn_blocking(move || {
            match phase {
                ShellPhase::Before => active.before = Some(ShellSnapshot::capture(&root)),
                ShellPhase::After => {
                    active.recap = active
                        .before
                        .take()
                        .and_then(|before| before.recap(&ShellSnapshot::capture(&root)));
                }
            }
            active
        })
        .await
        {
            self.calls.lock().unwrap().insert(key, active);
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
                if let Some(log) = self.log.upgrade()
                    && let Some(mut summary) = active.action.finish(who, r)
                {
                    if let Some(paths) = &active.recap {
                        summary.push_str(" · ");
                        summary.push_str(paths);
                    }
                    log.lock().unwrap().record_action(summary)?;
                }
                return Ok(active.recap);
            }
            _ => {}
        }
        Ok(None)
    }
}

impl Progress {
    fn record_action(&mut self, summary: String) -> Result<()> {
        if self.closed {
            return Ok(());
        }
        if self.recent.len() == RECENT_ACTIONS {
            self.recent.remove(0);
        }
        let at = Some(time::OffsetDateTime::now_utc().unix_timestamp());
        self.recent.push(super::dated_action(&summary, at));
        self.checkpoint(&Record::Action { summary, at })
    }
}
