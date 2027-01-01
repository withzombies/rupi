use super::*;
use serde_json::json;
use testing::{key, project, render, shown, ui};
use tokio::time::advance;

#[test]
fn permission_uses_the_selected_action_independently_of_its_display_label() {
    let mut ui = ui();
    for (keycode, allowed) in [(K::Enter, false), (K::Char('y'), true), (K::Esc, false)] {
        let (mut prompt, mut result) = Prompt::approval("Write?".into());
        prompt.options = vec!["Skip".into(), "Confirm".into()];
        ui.request_input(prompt);
        key(&mut ui, K::Char('j'), Mod::NONE);
        assert_eq!(ui.scroll.offset, 4);
        key(&mut ui, K::PageDown, Mod::NONE);
        assert_eq!(ui.scroll.offset, 12);
        key(&mut ui, K::PageUp, Mod::NONE);
        key(&mut ui, K::Char('k'), Mod::NONE);
        assert_eq!(ui.scroll.offset, 0);
        key(&mut ui, keycode, Mod::NONE);
        assert_eq!(result.try_recv().unwrap(), allowed);
    }
}

#[test]
fn a_withdrawn_question_cannot_transfer_its_answer_to_the_next_one() {
    let mut ui = ui();
    let (first, withdrawn) = Prompt::question("Where?".into(), vec![], None);
    let (second, mut answer) =
        Prompt::question("Which?".into(), vec!["red".into(), "blue".into()], None);
    ui.request_input(first);
    ui.paste_text("nowhere");
    ui.request_input(second);
    drop(withdrawn);
    ui.prune_prompts();
    assert!(ui.answer.is_empty() && ui.panel == Panel::Question);
    key(&mut ui, K::Down, Mod::NONE);
    key(&mut ui, K::Up, Mod::NONE);
    key(&mut ui, K::Enter, Mod::NONE);
    assert_eq!(answer.try_recv().unwrap().as_deref(), Some("red"));
    assert!(ui.panel == Panel::None);
}

fn decision() -> serde_json::Value {
    json!({"question":"Where should we store it? Local works offline.",
        "options":["Remote", "Local"], "recommended":2})
}

#[tokio::test(start_paused = true)]
async fn queuing_the_next_task_withdraws_an_unanswered_background_question() -> Result<()> {
    let (_root, mut ui, mut model) = project()?;
    ui.submit("/persistent choose storage");
    model.next(&mut ui).await.call("ask_user_async", decision());
    let action = model.next(&mut ui).await;
    model.prompt(&mut ui).await;
    key(&mut ui, K::Char('g'), Mod::CONTROL);
    ui.edit = editor("next task");
    key(&mut ui, K::Tab, Mod::NONE);
    action.call("ls", json!({"path":"."}));
    let report = model.next(&mut ui).await;
    assert!(report.tools.is_empty());
    assert!(ui.inputs.is_empty());
    assert!(
        report
            .users
            .iter()
            .any(|s| s.contains("\"dismissed\":true"))
    );
    assert!(!shown(&ui).contains("Auto #"));
    report.answer("paused");
    let next = model.next(&mut ui).await;
    assert_eq!(next.users.last().unwrap(), "next task");
    ui.cancel();
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn persistent_question_expires_at_sixty_seconds_with_the_models_choice() -> Result<()> {
    let (_root, mut ui, mut model) = project()?;
    ui.settings.max_steps = 2;
    ui.submit("/persistent choose storage");
    model.next(&mut ui).await.call("ask_user", decision());
    model.prompt(&mut ui).await;
    let frame = render(&mut ui, 90, 19);
    assert!(
        frame.contains("Auto #2 in 60s")
            && frame.contains("Local")
            && frame.contains("recommended"),
        "{frame}"
    );
    assert_eq!(ui.index, 1);
    // Moving the cursor and starting an answer are not submissions.
    key(&mut ui, K::Up, Mod::NONE);
    ui.paste_text("unfinished draft");
    advance(Duration::from_millis(59_999)).await;
    ui.tick().await;
    let frame = render(&mut ui, 40, 14);
    assert!(frame.contains("Auto #2 in 1s"), "{frame}");
    advance(Duration::from_millis(1)).await;
    ui.tick().await;
    assert!(ui.inputs.is_empty() && ui.panel == Panel::None);
    assert!(shown(&ui).contains("Local") && shown(&ui).contains("60s"));
    let next = model.next(&mut ui).await;
    let result = &next.results[0];
    assert!(
        !result.error && result.content.contains("Local") && result.content.contains("automatic"),
        "{result:?}"
    );
    assert!(!result.content.contains("unfinished draft"));
    next.answer("used local");
    model.finish(&mut ui, "used local").await;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn persistent_questions_accept_manual_answers_and_dismissal_before_expiry() -> Result<()> {
    let (_root, mut ui, mut model) = project()?;
    ui.submit("/persistent select an option");
    let mut turn = model.next(&mut ui).await;
    for (keycode, input, expected) in [
        (K::Enter, "1", "Remote"),
        (K::Enter, "Neither", "Neither"),
        (K::Esc, "", "dismissed"),
    ] {
        turn.call("ask_user", decision());
        model.prompt(&mut ui).await;
        advance(Duration::from_secs(59)).await;
        ui.tick().await;
        ui.paste_text(input);
        key(&mut ui, keycode, Mod::NONE);
        turn = model.next(&mut ui).await;
        let result = turn.results.last().unwrap();
        assert_eq!(result.error, keycode == K::Esc);
        assert!(result.content.contains(expected), "{result:?}");
    }
    assert!(!shown(&ui).contains("Auto #"));
    ui.cancel();
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn ordinary_questions_and_persistent_permissions_never_auto_answer() -> Result<()> {
    let (_root, mut ui, mut model) = project()?;
    ui.submit("choose storage");
    model.next(&mut ui).await.call("ask_user", decision());
    model.prompt(&mut ui).await;
    advance(Duration::from_secs(120)).await;
    ui.tick().await;
    let frame = render(&mut ui, 90, 20);
    assert!(
        frame.contains("recommended") && !frame.contains("Auto #"),
        "{frame}"
    );
    key(&mut ui, K::Enter, Mod::NONE);
    assert_eq!(model.next(&mut ui).await.results[0].content, "Local");
    ui.cancel();
    ui.submit("/persistent write");
    model
        .next(&mut ui)
        .await
        .call("write", json!({"path":"new.txt","content":"draft"}));
    model.prompt(&mut ui).await;
    advance(Duration::from_secs(120)).await;
    ui.tick().await;
    assert!(ui.approving());
    assert!(!render(&mut ui, 90, 20).contains("Auto #"));
    assert!(!ui.settings.workspace.root().join("new.txt").exists());
    ui.cancel();
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn each_queued_question_gets_a_full_minute_and_switching_does_not_reset_it() {
    let mut ui = ui();
    let timed = || {
        Prompt::question(
            "Where?".into(),
            vec!["Here".into()],
            Some(Recommendation {
                index: 0,
                timeout: Some(Duration::from_secs(60)),
            }),
        )
    };
    let (approval, mut allowed) = Prompt::approval("Write?".into());
    let (first, mut answer) = timed();
    let (second, mut other) = timed();
    ui.request_input(approval);
    ui.request_input(first);
    ui.request_input(second);
    advance(Duration::from_secs(125)).await;
    ui.tick().await;
    assert!(ui.approving() && ui.inputs.len() == 3);
    key(&mut ui, K::Char('n'), Mod::NONE);
    assert!(!allowed.try_recv().unwrap());
    advance(Duration::from_secs(20)).await;
    key(&mut ui, K::Char('g'), Mod::CONTROL);
    ui.edit = editor("my new draft");
    let frame = render(&mut ui, 56, 15);
    assert!(
        frame.contains("Auto #1 in 40s") && frame.contains("^G"),
        "{frame}"
    );
    advance(Duration::from_secs(40)).await;
    ui.tick().await;
    assert!(answer.try_recv().unwrap().unwrap().contains("Here"));
    assert!(other.try_recv().is_err());
    assert!(render(&mut ui, 56, 15).contains("Auto #1 in 60s"));
    // A second automatic decision must not steal focus while composing.
    assert!(ui.panel == Panel::None);
    advance(Duration::from_secs(60)).await;
    ui.tick().await;
    assert!(other.try_recv().unwrap().unwrap().contains("Here"));
    assert_eq!(ui.edit.lines(), ["my new draft"]);
    assert!(ui.panel == Panel::None && ui.inputs.is_empty());
}

#[tokio::test(start_paused = true)]
async fn enter_at_the_deadline_cannot_override_the_choice_or_touch_the_next_approval() {
    let mut ui = ui();
    let (question, mut answer) = Prompt::question(
        "Which?".into(),
        vec!["First".into(), "Second".into()],
        Some(Recommendation {
            index: 1,
            timeout: Some(Duration::from_secs(60)),
        }),
    );
    let (approval, mut allowed) = Prompt::approval("Edit?".into());
    ui.request_input(question);
    ui.request_input(approval);
    key(&mut ui, K::Up, Mod::NONE);
    advance(Duration::from_secs(60)).await;
    // The terminal drains its key batch before the next timer tick.
    key(&mut ui, K::Enter, Mod::NONE);
    let result = answer.try_recv().unwrap().unwrap();
    assert!(
        result.contains("automatic") && result.contains("Second"),
        "{result}"
    );
    assert!(ui.approving() && allowed.try_recv().is_err());
}

#[tokio::test(start_paused = true)]
async fn cancelled_persistent_question_never_selects_an_answer() -> Result<()> {
    let (_root, mut ui, mut model) = project()?;
    ui.submit("/persistent choose storage");
    model.next(&mut ui).await.call("ask_user", decision());
    model.prompt(&mut ui).await;
    advance(Duration::from_secs(59)).await;
    ui.cancel();
    advance(Duration::from_secs(5)).await;
    ui.tick().await;
    assert!(!shown(&ui).contains("Auto #"));
    assert!(ui.inputs.is_empty() && !ui.busy());
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn typing_on_after_sending_a_draft_cannot_decide_a_revealed_approval() {
    for (typed, decision) in [("you", 'y'), ("now", 'n'), ("\n", 'y')] {
        let mut ui = ui();
        let _run = testing::mark_busy(&mut ui, Mode::Chat);
        key(&mut ui, K::Char('h'), Mod::NONE);
        let mut reply = testing::approval(&mut ui, "lead", "Write?");
        assert!(ui.panel == Panel::None);
        key(&mut ui, K::Tab, Mod::NONE);
        assert!(ui.approving());
        for c in typed.chars() {
            let code = if c == '\n' { K::Enter } else { K::Char(c) };
            key(&mut ui, code, Mod::NONE);
            advance(Duration::from_millis(600)).await;
        }
        assert!(reply.try_recv().is_err(), "{typed:?} decided the approval");
        advance(Duration::from_secs(1)).await;
        key(&mut ui, K::Char(decision), Mod::NONE);
        assert_eq!(reply.try_recv().unwrap(), decision == 'y');
    }
}

#[tokio::test]
async fn every_decision_is_reachable_by_typing_without_function_keys() {
    let send = |ui: &mut Ui, text: &str| {
        for c in text.chars() {
            key(ui, K::Char(c), Mod::NONE);
        }
        key(ui, K::Enter, Mod::NONE);
    };
    // An approval and an open question during a run.
    let mut ui = ui();
    let _run = testing::mark_busy(&mut ui, Mode::Chat);
    let mut reply = testing::approval(&mut ui, "lead", "Write?");
    send(&mut ui, "/draft");
    assert!(ui.panel == Panel::None && reply.try_recv().is_err());
    assert!(render(&mut ui, 80, 6).contains("/decide question"));
    send(&mut ui, "/decide");
    assert!(ui.approving());
    key(&mut ui, K::Char('y'), Mod::NONE);
    assert!(reply.try_recv().unwrap());
    let (prompt, mut answer) = Prompt::question("Where?".into(), vec![], None);
    ui.request_input(prompt);
    send(&mut ui, "/draft");
    assert!(ui.panel == Panel::None && answer.try_recv().is_err());
    send(&mut ui, "/decide");
    send(&mut ui, "here");
    assert_eq!(answer.try_recv().unwrap().as_deref(), Some("here"));

    // A plan offered while the user is read-only.
    let mut ui = testing::ui();
    ui.submit("/read");
    ui.offer_plan();
    assert!(render(&mut ui, 80, 6).contains("Type /ask"));
    send(&mut ui, "/draft");
    assert!(!ui.plan.focused());
    assert!(render(&mut ui, 80, 6).contains("Plan ready · /decide"));
    ui.submit("/decide");
    assert!(ui.plan.focused());
    send(&mut ui, "/ask");
    assert!(ui.plan.focused() && ui.settings.access == Access::Ask && !ui.busy());
}
