//! One-shot exit status and the unresolved checks reported in JSON mode.
use rupi::{Call, ToolResult};
use std::collections::{BTreeMap, HashMap};

type Key = (String, String);

#[derive(Default)]
pub(super) struct Outcomes {
    calls: HashMap<Key, Call>,
    // Background jobs and unpaired errors have no matching foreground retry.
    failed: BTreeMap<Key, Option<Call>>,
    sequence: u64,
    blocked: bool,
    pub interrupted: bool,
    pub answer: Option<String>,
}

impl Outcomes {
    // A finish request can be followed by another step, e.g. when the
    // persistent lead is asked to look beyond a blocked task. Only the
    // terminal request can set the exit code. Keep genuine failed checks.
    pub fn next_lead_step(&mut self) {
        self.blocked = false;
    }

    pub fn start(&mut self, who: &str, call: &Call) {
        let mut call = call.clone();
        if call.name == "bash"
            && let Some(args) = call.args.as_object_mut()
        {
            args.remove("timeout");
        }
        self.calls.insert((who.into(), call.id.clone()), call);
    }

    pub fn fail_background(&mut self, id: &str) {
        self.failed.insert(("background".into(), id.into()), None);
    }

    pub fn unresolved(&self) -> Vec<&Key> {
        self.failed.keys().collect()
    }

    pub fn record(&mut self, who: &str, result: &ToolResult) -> (String, Vec<String>) {
        self.sequence += 1;
        let id = format!("check-{}", self.sequence);
        let mut resolves = vec![];
        let call = self.calls.remove(&(who.into(), result.id.clone()));
        if result.error {
            self.failed.insert((who.into(), id.clone()), call);
        } else if let Some(call) = call {
            // The model can include any words in its summary. Only a
            // validated finish call can set the process exit status.
            if who == "lead" && matches!(call.name.as_str(), "finish_goal" | "finish_persistent") {
                self.blocked = call.args["status"].as_str().map(str::trim) == Some("blocked");
            }
            self.failed.retain(|(owner, prior), old| {
                let matched = owner == who
                    && old
                        .as_ref()
                        .is_some_and(|old| old.name == call.name && old.args == call.args);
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
        } else if self.blocked {
            ("blocked", 2)
        } else if strict && !self.failed.is_empty() {
            ("failed", 1)
        } else {
            ("completed", 0)
        }
    }
}

#[cfg(test)]
mod tests;
