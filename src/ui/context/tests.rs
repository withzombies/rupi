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

#[tokio::test]
async fn document_commands_preview_the_next_turn_without_rewriting_the_last_one() -> Result<()> {
    let (root, mut ui, mut model) = testing::project()?;
    git2::Repository::init(root.path())?;
    let workspace = ui.settings.workspace.root().to_path_buf();
    std::fs::write(root.path().join("AGENTS.md"), "parent rules")?;
    std::fs::write(
        workspace.join("README.md"),
        format!("{}\n## Details\nlast page", "x".repeat(2400)),
    )?;
    ui.submit("first");
    let first = model.next(&mut ui).await;
    assert!(!first.users[0].contains("parent rules"));
    assert!(!first.users[0].contains("last page"));
    first.answer("checked");
    model.finish(&mut ui, "checked").await;
    let past = ui.session.last_documents.clone();
    assert!(past.contains("Details"));
    ui.pending.clear();
    ui.submit("/scope repo");
    ui.submit("/context full");
    let output = ui
        .pending
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    for label in [
        "Last turn",
        "Details",
        "Next turn (full)",
        "AGENTS.md",
        "README.md",
    ] {
        assert!(output.contains(label), "{label}: {output}");
    }
    assert_eq!(ui.session.last_documents, past);
    ui.submit("/context unknown");
    ui.submit("/scope unknown");
    assert!(
        ui.pending
            .iter()
            .any(|line| line.to_string().contains("Use /scope"))
    );
    assert!(
        ui.pending
            .iter()
            .any(|line| line.to_string().contains("Use /context"))
    );
    ui.submit("second");
    let second = model.next(&mut ui).await;
    let task = second.users.last().unwrap();
    assert!(task.contains("parent rules") && task.contains("last page"));
    second.answer("ok");
    model.finish(&mut ui, "ok").await;
    ui.submit("/scope local");
    ui.submit("/context default");
    ui.submit("/context");
    assert!(!ui.settings.workspace.full_documents);
    assert!(
        ui.pending
            .iter()
            .any(|line| line.to_string().contains("Next turn (default)"))
    );
    assert!(
        !ui.settings
            .workspace
            .project_context()
            .0
            .contains("parent rules")
    );
    Ok(())
}
