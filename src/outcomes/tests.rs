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

fn edited(
    log: &mut Outcomes,
    who: &str,
    id: &str,
    path: &str,
    indent: usize,
    replaces: Option<&str>,
    error: bool,
) -> Vec<String> {
    let prefix = " ".repeat(indent);
    let mut args = json!({"path":path,"edits":[{
        "oldText":format!("{prefix}assert old"),
        "newText":format!("{prefix}assert new")
    }]});
    if let Some(earlier) = replaces {
        args["supersedes"] = json!(earlier);
    }
    let call = Call {
        id: id.into(),
        name: "edit".into(),
        args,
    };
    log.start(who, &call);
    log.record(
        who,
        &ToolResult {
            id: call.id,
            name: call.name,
            content: String::new(),
            error,
        },
    )
    .1
}

#[test]
fn corrected_edit_requires_an_explicit_successful_retry_from_the_same_owner_on_the_same_path() {
    let mut log = Outcomes::default();
    edited(&mut log, "dev", "bad", "src/a", 4, None, true);
    for (who, path, prior) in [
        ("dev", "src/a", None),
        ("dev", "src/a", Some("typo")),
        ("dev", "src/b", Some("bad")),
        ("lead", "src/a", Some("bad")),
    ] {
        assert!(edited(&mut log, who, "other", path, 8, prior, false).is_empty());
    }
    assert!(edited(&mut log, "dev", "retry", "src/a", 8, Some("bad"), true).is_empty());
    assert_eq!(log.status(false, true), ("failed", 1));
    let fixed = edited(&mut log, "dev", "fixed", "src/a", 8, Some("bad"), false);
    assert_eq!(fixed, ["check-1", "check-6"]);
    assert_eq!(log.status(false, true), ("completed", 0));
}

#[test]
fn ambiguous_edit_call_ids_cannot_clear_two_different_failures() {
    let mut log = Outcomes::default();
    edited(&mut log, "dev", "repeated", "a", 2, None, true);
    edited(&mut log, "dev", "repeated", "a", 4, None, true);
    assert!(edited(&mut log, "dev", "again", "a", 8, Some("repeated"), false).is_empty());
    assert_eq!(log.unresolved().len(), 2);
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

fn observe(
    log: &mut Outcomes,
    tracker: &mut crate::operations::Tracker,
    who: &str,
    event: Event<'_>,
) -> Vec<Value> {
    tracker
        .event(who, &event)
        .into_iter()
        .filter_map(|op| log.operation(op, Some(&event)))
        .collect()
}

#[test]
fn worker_resolution_requires_the_same_task_and_success() {
    let mut log = Outcomes::default();
    let mut tracker = crate::operations::Tracker::new("turn".into());
    let mut worker = |event| observe(&mut log, &mut tracker, "dev", event);
    worker(Event::Start("test"));
    let first = worker(Event::WorkerFailed("offline")).pop().unwrap();
    assert!(worker(Event::Done).is_empty());
    worker(Event::Start("unrelated"));
    worker(Event::Done);
    assert_eq!(log.status(false, true), ("failed", 1));
    observe(&mut log, &mut tracker, "dev", Event::Start("test"));
    let retry = observe(&mut log, &mut tracker, "dev", Event::Done)
        .pop()
        .unwrap();
    assert_eq!(retry["resolves"][0], first["id"]);
    assert_ne!(first["id"], retry["id"]);
    assert_eq!(log.status(false, true), ("completed", 0));
}

#[test]
fn unfinished_assignments_and_operations_remain_identifiable_at_shutdown() {
    let mut log = Outcomes::default();
    let mut tracker = crate::operations::Tracker::new("turn".into());
    observe(&mut log, &mut tracker, "dev", Event::Start("check"));
    let call = Call {
        id: "first".into(),
        name: "bash".into(),
        args: serde_json::json!({"command":"check"}),
    };
    observe(&mut log, &mut tracker, "dev", Event::Tool(&call));
    let events: Vec<_> = tracker
        .close()
        .into_iter()
        .filter_map(|op| log.operation(op, None))
        .collect();
    assert!(tracker.close().is_empty());
    assert_eq!(events.len(), 2);
    assert_eq!(events[0]["result"]["id"], "first");
    assert_eq!(events[1]["status"], "interrupted");
    assert_eq!(
        log.unresolved_workers(),
        [&("dev".into(), "assignment-1".into())]
    );
    assert_eq!(log.unresolved(), [&("dev".into(), "check-1".into())]);
    assert_eq!(log.status(false, true), ("failed", 1));
}

#[test]
fn replacement_checks_require_an_explicit_reference_and_success() {
    let mut log = Outcomes::default();
    run(&mut log, "lead", "verify", 1, true);
    assert!(run(&mut log, "lead", "verify && next", 2, false).is_empty());
    let mut attempt = |who: &str, refers: &str, background: bool, error: bool| {
        let call = Call {
            id: "x".into(),
            name: "bash".into(),
            args: serde_json::json!({"command":"alternate","supersedes":refers,"background":background}),
        };
        log.start(who, &call);
        log.record(
            who,
            &ToolResult {
                id: "x".into(),
                name: "bash".into(),
                content: String::new(),
                error,
            },
        )
        .1
    };
    assert!(attempt("dev", "verify", false, false).is_empty());
    assert!(attempt("lead", "verify", true, false).is_empty());
    assert!(attempt("lead", "verify", false, true).is_empty());
    assert_eq!(attempt("lead", "other", false, false), ["check-5"]);
    assert_eq!(attempt("lead", "verify", false, false), ["check-1"]);
    assert!(log.unresolved().is_empty());
}
