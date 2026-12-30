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

#[test]
fn interruption_wins_over_tool_failures() {
    let log = Outcomes {
        interrupted: true,
        ..Default::default()
    };
    assert_eq!(log.status(true, true), ("interrupted", 130));
}
