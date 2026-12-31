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
