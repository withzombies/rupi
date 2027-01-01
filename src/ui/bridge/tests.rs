use super::*;
use serde_json::json;

#[tokio::test]
async fn steering_dismisses_a_real_approval_and_preserves_a_later_draft() -> Result<()> {
    let (_root, mut ui, mut script) = testing::project()?;
    ui.submit("make a change");
    script
        .next(&mut ui)
        .await
        .call("write", json!({"path":"old.txt","content":"draft"}));
    script.prompt(&mut ui).await;
    assert!(ui.panel == Panel::Question);
    assert!(ui.inputs[0].permission() && ui.inputs[0].title.contains("old.txt"));
    let logged = ui.journal.as_ref().unwrap().load("latest")?;
    let note = logged.turns[0].details().last().unwrap();
    assert!(note.ends_with("lead · waiting for approval"), "{note}");
    assert!(logged.turns[0].actions.is_empty());
    ui.key(KeyEvent::new(K::Char('g'), Mod::CONTROL));
    ui.paste_text("hold off");
    ui.key(KeyEvent::new(K::Enter, Mod::NONE));
    ui.edit = editor("draft after correction");
    let reconsider = script.next(&mut ui).await;
    assert_eq!(reconsider.users.last().unwrap(), "hold off");
    assert!(reconsider.results[0].error);
    assert!(
        ui.panel == Panel::None && ui.inputs.is_empty(),
        "approval stayed open"
    );
    assert_eq!(ui.edit.lines(), ["draft after correction"]);
    reconsider.answer("stopped");
    script.finish(&mut ui, "stopped").await;
    assert!(!ui.settings.workspace.root().join("old.txt").exists());
    Ok(())
}
#[tokio::test]
async fn queued_turn_is_persisted_while_the_agent_waits_for_an_answer() -> Result<()> {
    let (_root, mut ui, mut script) = testing::project()?;
    ui.submit("/queue save on");
    ui.submit("ask a question");
    let first = script.next(&mut ui).await;
    ui.edit = editor("next");
    ui.key(KeyEvent::new(K::Tab, Mod::NONE));
    first.call(
        "ask_user",
        json!({"question":"Which color?","options":["red","blue"],"recommended":1}),
    );
    script.prompt(&mut ui).await;
    assert!(!ui.inputs[0].permission());
    let saved = ui.journal.as_ref().unwrap().load("latest").unwrap();
    let note = saved.turns[0].details().last().unwrap();
    assert!(note.ends_with("lead · waiting for an answer"), "{note}");
    assert_eq!(saved.waiting, Some(vec![("next".into(), Mode::Chat)]));
    ui.key(KeyEvent::new(K::Tab, Mod::NONE));
    ui.key(KeyEvent::new(K::Enter, Mod::NONE));
    let reply = script.next(&mut ui).await;
    assert_eq!(reply.results[0].content, "blue");
    reply.answer("picked");
    let queued = script.next(&mut ui).await;
    assert_eq!(queued.users.last().unwrap(), "next");
    queued.answer("done");
    script.finish(&mut ui, "done").await;
    Ok(())
}

#[test]
fn approval_is_a_reviewable_diff() {
    let text = describe(
        "edit",
        &tools::Preview::File {
            path: "/work/lib.rs".into(),
            before: Some("a\nb\n".into()),
            after: "a\nc\n".into(),
        },
        std::path::Path::new("/work"),
    );
    assert!(text.contains("lib.rs") && !text.contains("/work"));
    assert!(text.contains("Edit file?") && text.contains("-b\n+c") && text.contains("+1 −1"));
}

#[test]
fn bash_permission_shows_the_effective_deadline_including_no_timeout() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let ws = Workspace::new(dir.path())?;
    for (args, label) in [
        (json!({"command":"ctest"}), "no timeout"),
        (json!({"command":"ctest","timeout":3600}), "3600s limit"),
    ] {
        let preview = ws.preview("bash", &args)?;
        let text = describe("bash", &preview, ws.root());
        assert!(text.contains(label), "{text}");
    }
    Ok(())
}
