use super::*;

#[test]
fn compact_keeps_user_guidance_separate_from_automatic_followups_and_swarm_reports() {
    let mut ui = testing::ui_with_model();
    ui.choice.as_mut().unwrap().input_limit = Some(512);
    ui.session
        .messages
        .push(Message::User("original task ".repeat(2000)));
    ui.session
        .messages
        .push(Message::User("leave the files unchanged".into()));
    for n in 0..10 {
        ui.session.messages.push(Message::User(format!(
            "[Swarm posts] qa: report {n} {}",
            "status ".repeat(300)
        )));
        ui.session.messages.push(Message::User(format!(
            "[Automatic follow-up for original task] run check {n}"
        )));
    }
    ui.compact("");
    assert_eq!(ui.session.messages.len(), 2);
    let Message::Assistant(summary) = &ui.session.messages[1] else {
        panic!()
    };
    assert!(summary.text.contains("leave the files unchanged"));
    assert!(summary.text.contains("qa: report"));
    ui.session.messages.push(Message::Assistant(Reply {
        text: "the next response".repeat(2500),
        ..Default::default()
    }));
    ui.compact("");
    let Message::Assistant(summary) = &ui.session.messages[1] else {
        panic!()
    };
    assert!(summary.text.contains("leave the files unchanged"));
    assert!(summary.text.contains("the next response"));
    assert!(
        !summary
            .text
            .contains("Review the previous conversation summary.")
    );
    ui.compact("undo");
    assert_eq!(ui.session.messages.len(), 23);
    assert!(
        matches!(&ui.session.messages[1], Message::User(s) if s == "leave the files unchanged")
    );
}

#[test]
fn compact_preserves_results_and_queued_input() {
    let mut ui = testing::ui_with_model();
    ui.choice.as_mut().unwrap().input_limit = Some(1024);
    ui.session.messages.push(Message::User("old ".repeat(4000)));
    ui.session.messages.push(Message::Results(vec![ToolResult {
        id: "x".into(),
        name: "bash".into(),
        content: "tool diagnostic".into(),
        error: true,
    }]));
    ui.session.posts.push(Post {
        from: "dev".into(),
        message: "worker report".into(),
        to: None,
    });
    ui.edit = editor("pending correction");
    ui.queue_turn();
    ui.recount();
    assert!(ui.usage_label().contains("/compact"));
    ui.compact("");
    let summary = format!("{:?}", ui.session.messages);
    assert!(summary.contains("worker report") && summary.contains("tool diagnostic"));
    assert!(ui.context.tokens < 1024);
    assert_eq!(ui.queue.items[0].draft, "pending correction");
    ui.session.messages.push(Message::User("later".into()));
    ui.compact("undo");
    assert_eq!(ui.session.messages.len(), 3);
    assert!(matches!(ui.session.messages[1], Message::Results(_)));
}
