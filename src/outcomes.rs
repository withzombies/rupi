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
        if !result.error && result.name == "finish_goal" && who == "lead" {
            self.blocked = result.content.starts_with("blocked:");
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
#[test]
fn interruption_wins_over_tool_failures() {
    let log = Outcomes {
        interrupted: true,
        ..Default::default()
    };
    assert_eq!(log.status(true, true), ("interrupted", 130));
}

#[cfg(test)]
mod checks {
    use super::*;
    fn run(log: &mut Outcomes, who: &str, command: &str, seconds: u64, error: bool) -> Vec<String> {
        let call = Call {
            id: "reused".into(),
            name: "bash".into(),
            args: serde_json::json!({"command":command,"timeout":seconds}),
        };
        let result = ToolResult {
            id: call.id.clone(),
            name: call.name.clone(),
            error,
            content: String::new(),
        };
        log.start(who, &call);
        log.record(who, &result).1
    }

    #[test]
    fn only_the_same_check_by_the_same_agent_clears_failures() {
        let mut log = Outcomes::default();
        run(&mut log, "dev", "build", 10, true);
        assert!(run(&mut log, "lead", "build", 10, false).is_empty());
        assert!(run(&mut log, "dev", "pwd", 10, false).is_empty());
        assert_eq!(log.status(false, true), ("failed", 1));
        assert_eq!(log.status(false, false), ("completed", 0));
        assert_eq!(run(&mut log, "dev", "build", 30, false), ["check-1"]);
        assert_eq!(log.status(false, true), ("completed", 0));
    }

    #[test]
    fn an_unpaired_failure_cannot_silently_pass_strict_mode() {
        let mut log = Outcomes::default();
        let result = ToolResult {
            id: "missing".into(),
            name: "bash".into(),
            error: true,
            content: "failed".into(),
        };
        log.record("lead", &result);
        assert_eq!(log.status(false, true), ("failed", 1));
    }
}
