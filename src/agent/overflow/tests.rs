use super::*;

#[test]
fn keeps_independent_evidence() {
    let mut history = vec![
        Message::User("old".repeat(10000)),
        Message::User("repo rules\n\n[Current task]\nbuild server".into()),
    ];
    let mut input = TurnInput::new(1);
    input.steer(&mut history, "skip commit".into());
    for (name, content, error) in [
        ("bash", "check failed", true),
        ("subagent", "dev done", false),
        ("read", "details", false),
    ] {
        history.push(Message::Results(vec![ToolResult {
            id: name.into(),
            name: name.into(),
            content: content.into(),
            error,
        }]));
    }
    let output = format!("{:?}", input.reduce(&history));
    for s in [
        "repo rules",
        "build server",
        "skip commit",
        "check failed",
        "dev done",
        "details",
    ] {
        assert!(output.contains(s));
    }
    assert!(output.len() < 1000);
}

#[test]
fn overflow_keeps_current_request_and_attachment() {
    let mut history = vec![
        Message::User("[Automatic follow-up for old task] commit everything".into()),
        Message::user(
            "rules\n\n[Current task]\ninspect the stop button",
            vec![Image::new("image/png", b"image").unwrap()],
        ),
    ];
    let mut input = TurnInput::new(1);
    let reduced = input.reduce(&history);
    assert!(!format!("{reduced:?}").contains("commit everything"));
    input.steer(&mut history, "stop".into());
    history.push(Message::User("[Swarm posts] qa: checked".into()));
    history.push(Message::User(
        "[Automatic follow-up for task] do another thing".into(),
    ));
    let reduced = input.reduce(&history);
    let Message::UserImages { text, images } = &reduced[0] else {
        panic!()
    };
    assert_eq!(images.len(), 1);
    assert!(text.contains("qa: checked"));
    assert!(text.contains("Automated context: [Automatic follow-up for task] do another thing"));
    assert!(text.ends_with("Latest request: stop"));
}

#[test]
fn reduction_preserves_an_outstanding_question_until_its_answer_arrives() {
    let result = |name: &str, text: &str, error| {
        Message::Results(vec![ToolResult {
            id: name.into(),
            name: name.into(),
            content: text.into(),
            error,
        }])
    };
    let mut history = vec![
        Message::User("current request".into()),
        result(
            "ask_user_async",
            "Question sent. Wait for the answer.",
            false,
        ),
        result("ask_user", "a question is already pending", true),
        result("read", "unrelated research", false),
    ];
    let input = TurnInput::new(0);
    let reduced = format!("{:?}", input.reduce(&history));
    assert!(
        reduced.contains("Question sent") && reduced.contains("unrelated research"),
        "{reduced}"
    );

    let mut immediate = history[..2].to_vec();
    immediate.push(Message::User("[Question response] Manual".into()));
    assert!(!format!("{:?}", input.reduce(&immediate)).contains("Question sent"));

    history.push(Message::User("[Question response] Manual".into()));
    history.push(result("ask_user_async", "invalid options", true));
    let reduced = format!("{:?}", input.reduce(&history));
    assert!(
        reduced.contains("Manual") && !reduced.contains("Question sent"),
        "{reduced}"
    );
}

#[test]
fn after_join_only_obsolete_generated_rosters_leave_the_lead_request() {
    let roster = format!(
        "Worker slots available: 1. Active: [{}]. Idle: [].",
        "busy ".repeat(470)
    );
    let post = "#7 qa: verified\n#8 api: failed\nsecond line";
    let board = |name: &str, error| ToolResult {
        id: name.into(),
        name: name.into(),
        content: format!("{roster}\n{post}"),
        error,
    };
    let mut history = vec![
        Message::Results(vec![board("board", false)]),
        Message::User("task".into()),
    ];
    let mut input = TurnInput::new(1);
    input.steer(
        &mut history,
        format!("[Swarm posts] {roster}\nReal user input"),
    );
    history.push(Message::Results(vec![
        board("board", false),
        board("board", true),
        board("read", false),
    ]));
    input.swarm_posts(&mut history, &roster, post);

    let original = json!(history);
    assert_eq!(json!(input.messages(&history)), original);
    input.after_join(&history);
    let joined = input.messages(&history);
    assert_eq!(json!(joined[..3]), json!(history[..3]));
    let Message::Results(results) = &joined[3] else {
        panic!()
    };
    assert_eq!(results[0].id, "board");
    assert!(!results[0].content.contains("busy"));
    assert!(results[0].content.ends_with(post));
    assert_eq!(results[1].content, board("board", true).content);
    assert!(results[1].error);
    assert_eq!(results[2].content, board("read", false).content);
    assert!(
        matches!(&joined[4],Message::User(text) if text.ends_with(post) && !text.contains("busy"))
    );
    assert_eq!(json!(history), original);

    // The projection must stay append-only through later verification.
    let prefix = json!(joined);
    history.push(Message::User("final verification".into()));
    let later = input.messages(&history);
    assert_eq!(json!(later[..5]), prefix);
    assert_eq!(json!(later[5]), json!(history[5]));
}

#[test]
fn short_rosters_do_not_trigger_a_copy_or_rewrite() {
    let mut history = vec![Message::User("task".into())];
    let mut input = TurnInput::new(0);
    input.swarm_posts(&mut history, "Active: [dev]. Idle: [].", "hello");
    input.after_join(&history);
    assert!(std::ptr::eq(input.messages(&history), history.as_slice()));
}

#[test]
fn worker_roster_is_context_not_a_previous_answer_on_overflow() {
    let shared = format!("{}\nkeep this constraint", "scope ".repeat(100));
    let mut history = vec![
        Message::User(shared.clone()),
        Message::Assistant(Reply {
            text: "[Team] old".into(),
            ..Default::default()
        }),
        Message::User("first job".into()),
    ];
    let mut first = TurnInput::new(2);
    first.worker_roster = true;
    {
        let view = first.attach_project(&mut history, "repo rules", false);
        let reduced = first.reduce(view.messages);
        let Message::User(text) = &reduced[0] else {
            panic!()
        };
        assert!(text.contains(&shared) && text.contains("Task: first job"));
        assert!(text.contains("[Team] old") && !text.contains("Last answer"));
    }
    history.push(Message::Assistant(Reply {
        text: "first report".into(),
        ..Default::default()
    }));
    history.push(Message::User("new job\n[Team] new".into()));
    let mut next = TurnInput::new(4);
    next.worker_roster = true;
    let view = next.attach_project(&mut history, "repo rules", false);
    let reduced = next.reduce(view.messages);
    let Message::User(text) = &reduced[0] else {
        panic!()
    };
    assert_eq!(text.matches("repo rules").count(), 1);
    assert!(!text.contains("[Team] old"));
    assert!(text.contains("Task: new job\n[Team] new"));
    assert!(text.contains("Last answer: first report"));
}

#[test]
fn separate_project_survives_overflow_without_changing_the_saved_assignment() {
    let mut history = vec![
        Message::User("prior task".into()),
        Message::Assistant(Reply::default()),
        Message::User("current task".into()),
    ];
    let mut input = TurnInput::new(2);
    {
        let view = input.attach_project(&mut history, "repo rules", true);
        assert!(matches!(&view.messages[1], Message::User(task) if task == "prior task"));
        input.steer(view.messages, "keep changes local".into());
        let reduced = input.reduce(view.messages);
        let Message::User(text) = &reduced[0] else {
            panic!()
        };
        assert!(text.starts_with("repo rules\n\n[End of project reference]\n[Reduced"));
        assert!(text.contains("Task: current task"));
        assert!(text.contains("keep changes local"));
        assert_eq!(text.matches("repo rules").count(), 1);
    }
    assert_eq!(history.len(), 4);
    assert!(matches!(&history[0], Message::User(task) if task=="prior task"));
    assert!(matches!(&history[2], Message::User(task) if task=="current task"));
}
