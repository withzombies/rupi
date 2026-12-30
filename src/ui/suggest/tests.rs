use super::*;
use testing::{key, project};

#[tokio::test]
async fn suggested_prompts_cannot_become_commands_or_expand_an_unrelated_paste() -> Result<()> {
    let (_root, mut ui, mut model) = project()?;
    ui.submit("inspect this");
    model.complete(&mut ui, "ready").await;
    for invalid in [
        r#""   /yolo  ""#,
        r#"" !!echo x""#,
        "/auto",
        "!echo",
        "two\nlines",
        "one\rtwo",
        "   ",
    ] {
        ui.submit("/suggest on");
        model.suggest(&mut ui, invalid).await;
        ui.submit("/next");
        assert!(
            ui.edit.is_empty(),
            "accepted {invalid:?} as a suggested prompt"
        );
    }
    let private = ui.pastes.fold("draft only ".repeat(200));
    let suggested = format!("Explain {private} in context.");
    ui.submit("/suggest on");
    model.suggest(&mut ui, &suggested).await;
    key(&mut ui, K::Tab, Mod::NONE);
    let prompt = ui
        .input(event::Event::Key(KeyEvent::new(K::Enter, Mod::NONE)))
        .unwrap();
    ui.submit(&prompt);
    let request = model.next(&mut ui).await;
    assert_eq!(request.users.last().unwrap(), &suggested);
    ui.cancel();
    Ok(())
}

#[tokio::test]
async fn a_suggestion_belongs_only_to_the_answer_that_requested_it() -> Result<()> {
    for command in ["/suggest off", "/new", "start again", "close"] {
        let (_root, mut ui, mut model) = project()?;
        ui.submit("/suggest on");
        ui.submit("a question");
        model.complete(&mut ui, "an answer").await;
        let mut pending = model.suggestion_request().await;
        if command == "close" {
            drop(ui);
        } else {
            ui.submit(command);
            ui.tick().await;
        }
        pending.cancelled().await;
    }
    Ok(())
}
