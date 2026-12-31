//! One-shot exit status and the unresolved checks reported in JSON mode.
use crate::operations::{Effect, Operation, Status};
use rupi::{Call, Event, ToolResult};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};

type Key = (String, String);

#[derive(Default)]
pub(super) struct Outcomes {
    calls: HashMap<Key, Call>,
    // Background jobs and unpaired errors have no matching foreground retry.
    failed: BTreeMap<Key, Option<Call>>,
    pub turn_id: Option<String>,
    tasks: HashMap<String, String>,
    failed_tasks: BTreeMap<Key, String>,
    sequence: u64,
    pub requests: u64,
    pub changes: u64,
    pub completion: Option<rupi::Completion>,
    pub interrupted: bool,
    pub answer: Option<String>,
}

impl Outcomes {
    /// Attach print-only payloads and retry resolution to the same operation
    /// that the terminal and the journal receive.
    pub fn operation(&mut self, op: Operation, event: Option<&Event<'_>>) -> Option<Value> {
        let who = &op.agent;
        if op.status == Status::Started {
            match event {
                Some(Event::Start(task)) => {
                    self.tasks.insert(op.operation_id, (*task).into());
                }
                Some(Event::Tool(call)) => self.start(who, call),
                _ => (),
            }
            return None;
        }
        let mut row = json!(op);
        row["version"] = json!(1);
        if let Some(name) = &op.tool {
            let interrupted;
            let result = match event {
                Some(Event::Result(r)) => *r,
                _ => {
                    interrupted = ToolResult {
                        id: op.call_id.clone().unwrap_or_default(),
                        name: name.clone(),
                        error: true,
                        content:
                            "Interrupted before observing a result. Check for completed effects."
                                .into(),
                    };
                    &interrupted
                }
            };
            if op.effect == Effect::FileChanged {
                self.changes += 1;
            }
            let (check_id, resolves) = self.record(who, result);
            row["type"] = json!("tool_result");
            row["result"] = json!(result);
            row["check_id"] = json!(check_id);
            row["resolves"] = json!(resolves);
        } else {
            let id = &op.operation_id;
            let task = self.tasks.remove(id)?;
            let mut resolves = vec![];
            if op.status != Status::Completed {
                self.failed_tasks.insert((who.clone(), id.clone()), task);
            } else {
                self.failed_tasks.retain(|(owner, old), old_task| {
                    let matched = owner == who && old_task == &task;
                    if matched {
                        resolves.push(old.clone());
                    }
                    !matched
                });
            }
            row["type"] = json!("worker_result");
            row["id"] = json!(id);
            row["error"] = match event {
                Some(Event::WorkerFailed(reason) | Event::WorkerCancelled(reason)) => json!(reason),
                _ => Value::Null,
            };
            row["resolves"] = json!(resolves);
        }
        Some(row)
    }

    pub fn unresolved_workers(&self) -> Vec<&Key> {
        self.failed_tasks.keys().collect()
    }

    pub fn finish(&mut self, completion: Option<rupi::Completion>) {
        self.completion = completion;
    }

    pub fn start(&mut self, who: &str, call: &Call) {
        self.calls
            .insert((who.into(), call.id.clone()), call.clone());
    }

    pub fn fail_background(&mut self, id: &str) {
        self.failed.insert(("background".into(), id.into()), None);
    }

    pub fn unresolved(&self) -> Vec<&Key> {
        self.failed.keys().collect()
    }

    // A worker correcting oldText after a fresh read must name the failed
    // call. Providers can reuse IDs across steps, so reject ambiguous links.
    fn replaced_edit(&self, who: &str, call: &Call) -> Option<String> {
        if call.name != "edit" {
            return None;
        }
        let id = call.args["supersedes"].as_str().filter(|s| !s.is_empty())?;
        let path = call.args["path"].as_str().filter(|s| !s.is_empty())?;
        let mut matches = self.failed.iter().filter_map(|((owner, check), failed)| {
            let previous = failed.as_ref()?;
            (owner == who
                && previous.name == "edit"
                && previous.id == id
                && previous.args["path"] == path)
                .then_some(check)
        });
        let check = matches.next()?;
        matches.next().is_none().then(|| check.clone())
    }

    pub fn record(&mut self, who: &str, result: &ToolResult) -> (String, Vec<String>) {
        self.sequence += 1;
        let id = format!("check-{}", self.sequence);
        let mut resolves = vec![];
        let call = self.calls.remove(&(who.into(), result.id.clone()));
        if result.error {
            self.failed.insert((who.into(), id.clone()), call);
        } else if let Some(call) = call {
            let replaced_edit = self.replaced_edit(who, &call);
            self.failed.retain(|(owner, prior), old| {
                let matched = owner == who
                    && old.as_ref().is_some_and(|old| {
                        if old.name == "bash" {
                            !old.is_background_shell()
                                && !result.moved_to_background()
                                && old.args["command"]
                                    .as_str()
                                    .is_some_and(|command| call.covers_shell_check(command))
                        } else {
                            old.name == call.name
                                && (old.args == call.args || replaced_edit.as_ref() == Some(prior))
                        }
                    });
                if matched {
                    resolves.push(prior.clone());
                }
                !matched
            });
        }
        (id, resolves)
    }
    pub fn status(&self, error: bool, strict: bool) -> (&'static str, u8) {
        if self.interrupted {
            ("interrupted", 130)
        } else if error {
            ("failed", 1)
        } else if self.completion == Some(rupi::Completion::Blocked) {
            ("blocked", 2)
        } else if strict && (!self.failed.is_empty() || !self.failed_tasks.is_empty()) {
            ("failed", 1)
        } else {
            ("completed", 0)
        }
    }
}

#[cfg(test)]
mod tests;
