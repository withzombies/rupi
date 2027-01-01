use crate::ui::{
    testing::{key, project, render},
    *,
};

#[tokio::test]
async fn approval_starts_a_chat_turn_with_the_actual_plan_and_the_same_permissions() -> Result<()> {
    let (_root, mut ui, mut model) = project()?;
    ui.submit("/plan");
    ui.submit("write a greeting");
    let request = model.next(&mut ui).await;
    assert!(!request.tools.iter().any(|s| s == "write"));
    let proposal = "Create greeting.txt with a short welcome.";
    request.answer(proposal);
    model.finish(&mut ui, proposal).await;
    assert_eq!(
        ui.pending
            .iter()
            .filter(|s| s.to_string() == proposal)
            .count(),
        1
    );
    let frame = render(&mut ui, 82, 6);
    for label in ["Plan ready", "Implement", "Revise", "Enter", "Esc"] {
        assert!(frame.contains(label), "missing {label} in {frame}");
    }
    assert!(!ui.busy());
    key(&mut ui, K::Enter, Mod::NONE);
    assert!(ui.busy() && ui.default_mode == Mode::Chat && ui.mode() == Mode::Chat);
    assert_eq!(ui.settings.access, Access::Ask);
    let run = model.next(&mut ui).await;
    assert_eq!(run.answers, [proposal]);
    assert!(run.users.last().unwrap().starts_with("Implement"));
    assert!(run.tools.iter().any(|s| s == "write"));
    run.call(
        "write",
        serde_json::json!({"path":"greeting.txt","content":"Hello"}),
    );
    model.prompt(&mut ui).await;
    let file = ui.settings.workspace.root().join("greeting.txt");
    assert!(!file.exists());
    key(&mut ui, K::Char('y'), Mod::NONE);
    model.complete(&mut ui, "greeting written").await;
    assert_eq!(std::fs::read_to_string(file)?, "Hello");
    assert!(!render(&mut ui, 82, 6).contains("Plan ready"));
    let saved = ui.journal.as_ref().unwrap().load("latest")?;
    assert_eq!(saved.turns.len(), 2);
    assert_eq!(saved.turns[0].answer.as_deref(), Some(proposal));
    assert_eq!(saved.turns[1].answer.as_deref(), Some("greeting written"));
    Ok(())
}

#[tokio::test]
async fn approved_plans_can_launch_workers_in_either_swarm_mode() -> Result<()> {
    for (arrow, mode) in [(K::Right, Mode::Swarm), (K::Left, Mode::PersistentSwarm)] {
        let (_root, mut ui, mut model) = project()?;
        ui.submit("/plan");
        ui.submit("add a parser test");
        let proposal = format!(
            "{}\nCheck empty input.\n{}",
            "inspect ".repeat(90),
            "verify ".repeat(150)
        );
        model.complete(&mut ui, &proposal).await;
        key(&mut ui, K::Char('g'), Mod::CONTROL);
        if mode == Mode::Swarm {
            ui.submit("/restart");
        } else {
            let before = ui.context.tokens();
            ui.submit("/compact");
            assert!(ui.context.tokens() < before);
        }
        ui.paste_text("draft for later");
        key(&mut ui, K::Char('g'), Mod::CONTROL);
        key(&mut ui, arrow, Mod::NONE);
        key(&mut ui, K::Char('g'), Mod::CONTROL);
        key(&mut ui, K::Char('g'), Mod::CONTROL);

        // With two steps the lead assigns a worker and collects its report.
        ui.settings.max_steps = 2;
        ui.settings.workers = Some(1);
        key(&mut ui, K::Enter, Mod::NONE);
        let lead = model.next(&mut ui).await;
        assert_eq!(ui.mode(), mode);
        assert_eq!(ui.default_mode, Mode::Chat);
        assert_eq!(ui.settings.access, Access::Ask);
        assert!(ui.swarm().is_some() && !ui.board.detached);
        assert!(ui.board.tasks["lead"].starts_with("Implement"));
        assert_eq!(lead.agent, "lead");
        assert_eq!(lead.answers.iter().filter(|a| *a == &proposal).count(), 1);
        assert!(!lead.users.iter().any(|s| s.contains("draft for later")));
        assert!(lead.tools.iter().any(|name| name == "subagent"));
        if mode.is_persistent() {
            assert_eq!(ui.session.objective, Some((mode, ui.last_prompt.clone())));
            assert!(ui.last_prompt.contains("add a parser test"));
        } else {
            assert!(ui.session.objective.is_none());
        }
        lead.call(
            "subagent",
            serde_json::json!({
                "tasks":[{"name":"dev","task":"test empty input"}]
            }),
        );
        let worker = model.next(&mut ui).await;
        assert_eq!(worker.agent, "dev");
        worker.answer("verified empty input");
        model.complete(&mut ui, "implemented").await;
        assert_eq!(ui.mode(), Mode::Chat);
        assert_eq!(ui.edit.lines(), ["draft for later"]);
        assert!(!ui.plan.focused());
        let saved = ui.journal.as_ref().unwrap().load("latest")?;
        assert_eq!(saved.turns[1].mode, mode);
        assert_eq!(saved.state.objective, ui.session.objective);
    }
    Ok(())
}

#[test]
fn implementation_selector_wraps_and_leaves_revision_cursor_keys_alone() {
    let mut ui = testing::ui();
    ui.offer_plan();
    for (arrow, label) in [
        (K::Right, "Swarm"),
        (K::Right, "Persistent Swarm"),
        (K::Right, "Chat"),
        (K::Left, "Persistent Swarm"),
        (K::Left, "Swarm"),
    ] {
        key(&mut ui, arrow, Mod::NONE);
        let frame = render(&mut ui, 80, 6);
        assert!(frame.contains(&format!("← {label} →")), "{frame}");
        for height in 1..=6 {
            let frame = render(&mut ui, 36, height);
            assert!(
                frame.contains(&format!("←{label}→")) && frame.contains("Enter"),
                "{frame}"
            );
        }
    }
    key(&mut ui, K::Down, Mod::NONE);
    key(&mut ui, K::Left, Mod::NONE);
    key(&mut ui, K::Up, Mod::NONE);
    assert!(render(&mut ui, 80, 6).contains("← Swarm →"));
    ui.paste_text("ac");
    key(&mut ui, K::Left, Mod::NONE);
    key(&mut ui, K::Char('b'), Mod::NONE);
    assert_eq!(ui.answer.lines(), ["abc"]);
    assert!(render(&mut ui, 80, 6).contains("Enter revise"));
    key(&mut ui, K::Esc, Mod::NONE);
    assert!(!ui.plan.focused() && !ui.busy());
}

#[tokio::test]
async fn a_different_persistent_plan_for_the_same_request_gets_a_fresh_checklist() -> Result<()> {
    let (_root, mut ui, mut model) = project()?;
    for proposal in ["Test the parser.", "Test the evaluator."] {
        ui.submit("/plan improve coverage");
        model.complete(&mut ui, proposal).await;
        key(&mut ui, K::Right, Mod::NONE);
        key(&mut ui, K::Right, Mod::NONE);
        key(&mut ui, K::Enter, Mod::NONE);
        let _lead = model.next(&mut ui).await;
        assert_eq!(ui.mode(), Mode::PersistentSwarm);
        assert!(ui.session.todos.is_empty());
        ui.session.todos.push(Todo {
            step: proposal.into(),
            status: Status::InProgress,
        });
        ui.cancel();
    }
    Ok(())
}

#[tokio::test]
async fn typed_or_pasted_revisions_stay_read_only_until_the_latest_plan_is_approved() -> Result<()>
{
    let (_root, mut ui, mut model) = project()?;
    ui.submit("/plan design a server");
    model.complete(&mut ui, "first draft").await;
    key(&mut ui, K::Right, Mod::NONE);
    key(&mut ui, K::Char('U'), Mod::SHIFT);
    ui.paste_text("se kqueue\nskip TLS");
    let frame = render(&mut ui, 50, 6);
    assert!(frame.contains("Use kqueue"), "{frame}");
    key(&mut ui, K::Enter, Mod::NONE);
    let revision = model.next(&mut ui).await;
    assert_eq!(ui.mode(), Mode::Plan);
    assert!(
        revision
            .users
            .last()
            .unwrap()
            .ends_with("Use kqueue\nskip TLS")
    );
    assert!(!revision.tools.iter().any(|s| s == "bash" || s == "edit"));
    revision.answer("second draft");
    model.finish(&mut ui, "second draft").await;
    assert!(render(&mut ui, 45, 6).contains("Plan ready"));
    assert!(render(&mut ui, 80, 6).contains("← Chat →"));
    key(&mut ui, K::Enter, Mod::NONE);
    let run = model.next(&mut ui).await;
    assert_eq!(run.answers, ["first draft", "second draft"]);
    run.answer("done");
    model.finish(&mut ui, "done").await;
    Ok(())
}

#[tokio::test]
async fn dismiss_or_empty_revision_cannot_start_implementation() -> Result<()> {
    let (_root, mut ui, mut model) = project()?;
    ui.submit("/plan example");
    model.complete(&mut ui, "step one").await;
    key(&mut ui, K::Down, Mod::NONE);
    key(&mut ui, K::Enter, Mod::NONE);
    assert!(!ui.busy() && render(&mut ui, 40, 6).contains("Revise"));
    key(&mut ui, K::Esc, Mod::NONE);
    assert!(!ui.busy() && !render(&mut ui, 60, 6).contains("Plan ready"));
    assert_eq!(ui.journal.as_ref().unwrap().load("latest")?.turns.len(), 1);
    Ok(())
}

#[tokio::test]
async fn a_plan_does_not_take_over_a_draft_or_borrow_its_attachments() -> Result<()> {
    let (_root, mut ui, mut model) = project()?;
    ui.submit("/plan add tests");
    let request = model.next(&mut ui).await;
    ui.paste_text("different task");
    ui.images.push(Image::new("image/png", b"later")?);
    request.answer("Test the parser first");
    model.finish(&mut ui, "Test the parser first").await;
    let frame = render(&mut ui, 80, 6);
    assert!(
        frame.contains("^G") && frame.contains("different task"),
        "{frame}"
    );
    key(&mut ui, K::Char('g'), Mod::CONTROL);
    assert!(render(&mut ui, 80, 6).contains("Implement now"));
    key(&mut ui, K::Enter, Mod::NONE);
    let request = model.next(&mut ui).await;
    assert_eq!(request.images, 0);
    assert!(!request.users.iter().any(|s| s.contains("different task")));
    request.answer("tested");
    model.finish(&mut ui, "tested").await;
    assert_eq!(ui.edit.lines(), ["different task"]);
    assert_eq!(ui.images.len(), 1);
    Ok(())
}

#[tokio::test]
async fn only_a_successful_planning_turn_opens_the_implementation_prompt() -> Result<()> {
    let (_root, mut ui, mut model) = project()?;
    ui.submit("ordinary work");
    model.next(&mut ui).await.call(
        "update_plan",
        serde_json::json!({
            "plan":[{"step":"Test","status":"completed"}]
        }),
    );
    model.complete(&mut ui, "all done").await;
    assert!(!render(&mut ui, 72, 6).contains("Plan ready"));
    ui.changes = "some diff".into();
    ui.submit("/review");
    assert_eq!(ui.mode(), Mode::Plan);
    model.complete(&mut ui, "no findings").await;
    assert!(!render(&mut ui, 72, 6).contains("Plan ready"));
    ui.submit("/plan fail");
    model.next(&mut ui).await.fail("offline");
    model.failed(&mut ui, "offline").await;
    assert!(!render(&mut ui, 72, 6).contains("Plan ready"));
    ui.submit("/plan cancelled");
    let _pending = model.next(&mut ui).await;
    key(&mut ui, K::Esc, Mod::NONE);
    assert!(!ui.busy() && !render(&mut ui, 72, 6).contains("Plan ready"));
    Ok(())
}

#[tokio::test]
async fn queued_followup_outranks_an_offer_to_implement_an_earlier_plan() -> Result<()> {
    let (_root, mut ui, mut model) = project()?;
    ui.submit("/plan first");
    let request = model.next(&mut ui).await;
    ui.paste_text("separate question");
    key(&mut ui, K::Tab, Mod::NONE);
    request.answer("a plan");
    let next = model.next(&mut ui).await;
    assert_eq!(next.users, ["first", "separate question"]);
    assert!(!render(&mut ui, 80, 6).contains("Plan ready"));
    next.answer("other answer");
    model.finish(&mut ui, "other answer").await;
    assert!(!render(&mut ui, 80, 6).contains("Plan ready"));
    Ok(())
}

#[tokio::test]
async fn a_held_enter_and_empty_feedback_cannot_approve_a_plan() -> Result<()> {
    let (_root, mut ui, mut model) = project()?;
    ui.submit("/plan first");
    model.complete(&mut ui, "a plan").await;
    let frame = render(&mut ui, 36, 6);
    assert!(frame.contains("Enter") && frame.contains("Esc"), "{frame}");
    ui.input(event::Event::Key(KeyEvent {
        kind: event::KeyEventKind::Repeat,
        ..KeyEvent::new(K::Enter, Mod::NONE)
    }));
    assert!(!ui.busy());
    ui.paste_text("  ");
    key(&mut ui, K::Enter, Mod::NONE);
    assert!(!ui.busy());
    key(&mut ui, K::Char('g'), Mod::CONTROL);
    key(&mut ui, K::Char('g'), Mod::CONTROL);
    key(&mut ui, K::Enter, Mod::NONE);
    assert!(!ui.busy());
    Ok(())
}

#[tokio::test]
async fn a_short_terminal_keeps_the_decision_and_revision_editor_visible() -> Result<()> {
    let (_root, mut ui, mut model) = project()?;
    ui.submit("/plan inspect");
    model.complete(&mut ui, "write a report").await;
    for height in 1..=6 {
        let frame = render(&mut ui, 36, height);
        assert!(
            frame.contains("Plan ready") && frame.contains("Enter"),
            "{height}: {frame}"
        );
    }
    key(&mut ui, K::Char('x'), Mod::NONE);
    for height in 1..=6 {
        let frame = render(&mut ui, 36, height);
        assert!(
            frame.contains("Enter revise") && frame.contains('x'),
            "{height}: {frame}"
        );
        assert!(!frame.contains("Enter run"));
    }
    key(&mut ui, K::Enter, Mod::NONE);
    assert_eq!(ui.mode(), Mode::Plan);
    model.complete(&mut ui, "revised").await;
    Ok(())
}

#[tokio::test]
async fn read_only_keeps_the_plan_available_without_granting_write_access() -> Result<()> {
    let (_root, mut ui, mut model) = project()?;
    ui.submit("/read");
    ui.submit("/plan inspect");
    model.complete(&mut ui, "save the report").await;
    for (width, height) in [(32, 2), (36, 6), (72, 6)] {
        let frame = render(&mut ui, width, height);
        assert!(frame.contains("/ask"), "{frame}");
        assert!(
            !frame.contains("Enter implement") && !frame.contains("Enter run"),
            "{frame}"
        );
    }
    for name in ["Chat", "Swarm", "Persistent Swarm"] {
        key(&mut ui, K::Enter, Mod::NONE);
        assert!(!ui.busy() && ui.settings.access == Access::Read);
        let frame = render(&mut ui, 72, 6);
        assert!(
            frame.contains("/ask") && frame.contains(&format!("←{name}→")),
            "{frame}"
        );
        key(&mut ui, K::Right, Mod::NONE);
    }
    key(&mut ui, K::Char('g'), Mod::CONTROL);
    ui.submit("/ask");
    key(&mut ui, K::Char('g'), Mod::CONTROL);
    key(&mut ui, K::Enter, Mod::NONE);
    assert!(ui.busy() && ui.settings.access == Access::Ask);
    model.complete(&mut ui, "done").await;
    Ok(())
}

#[tokio::test]
async fn revision_focus_survives_a_trip_to_the_composer_and_preserves_literal_text() -> Result<()> {
    let (_root, mut ui, mut model) = project()?;
    let marker = ui.pastes.fold("private draft ".repeat(120));
    ui.submit("/plan inspect");
    model.complete(&mut ui, "first").await;
    key(&mut ui, K::Tab, Mod::NONE);
    key(&mut ui, K::Char('g'), Mod::CONTROL);
    key(&mut ui, K::Char('g'), Mod::CONTROL);
    key(&mut ui, K::Enter, Mod::NONE);
    assert!(!ui.busy());
    ui.paste_text("/yolo");
    key(&mut ui, K::Char('j'), Mod::CONTROL);
    ui.paste_text(&format!("!!echo {marker}"));
    key(&mut ui, K::Enter, Mod::NONE);
    let next = model.next(&mut ui).await;
    assert_eq!(ui.settings.access, Access::Ask);
    assert!(ui.user_shell.is_none());
    assert!(
        next.users
            .last()
            .unwrap()
            .ends_with(&format!("/yolo\n!!echo {marker}"))
    );
    next.answer("second");
    model.finish(&mut ui, "second").await;
    key(&mut ui, K::Char('c'), Mod::CONTROL);
    assert!(!render(&mut ui, 72, 6).contains("Plan ready"));
    Ok(())
}

#[tokio::test]
async fn a_failed_revision_can_be_retried_without_losing_the_feedback() -> Result<()> {
    let (_root, mut ui, mut model) = project()?;
    ui.submit("/plan inspect");
    model.complete(&mut ui, "first").await;
    let choice = ui.choice.take();
    ui.paste_text("include a benchmark");
    key(&mut ui, K::Enter, Mod::NONE);
    let frame = render(&mut ui, 80, 6);
    assert!(
        frame.contains("Couldn't start") && frame.contains("include a benchmark"),
        "{frame}"
    );
    ui.choice = choice;
    key(&mut ui, K::Enter, Mod::NONE);
    let next = model.next(&mut ui).await;
    assert!(next.users.last().unwrap().ends_with("include a benchmark"));
    next.answer("second");
    model.finish(&mut ui, "second").await;
    Ok(())
}

#[tokio::test]
async fn retrying_a_rejected_one_shot_request_keeps_its_mode_and_review_scope() -> Result<()> {
    for command in ["/plan inspect this", "/review focus on I/O"] {
        let (_root, mut ui, mut model) = project()?;
        ui.changes = "diff for review".into();
        let selected = ui.choice.take();
        ui.submit(command);
        assert!(!ui.busy());
        let retry = ui.edit.lines().join("\n");
        assert_eq!(retry, command);
        ui.choice = selected;
        let next = ui.key(KeyEvent::new(K::Enter, Mod::NONE)).unwrap();
        ui.submit(&next);
        let run = model.next(&mut ui).await;
        assert_eq!(ui.mode(), Mode::Plan);
        assert!(!run.tools.iter().any(|t| t == "write"));
        let review = command.starts_with("/review");
        assert_eq!(
            run.users.iter().any(|s| s.contains("diff for review")),
            review
        );
        run.answer("result");
        model.finish(&mut ui, "result").await;
        assert_eq!(render(&mut ui, 64, 6).contains("Plan ready"), !review);
    }
    Ok(())
}

#[tokio::test]
async fn plan_decisions_show_the_current_access_and_preserve_it_for_implementation() -> Result<()> {
    for (access, label) in [(Access::Write, "auto"), (Access::All, "yolo")] {
        let (_root, mut ui, mut model) = project()?;
        ui.set_access(access);
        ui.submit("/plan test");
        model.complete(&mut ui, "run checks").await;
        let frame = render(&mut ui, 80, 6);
        assert!(
            frame.contains(&format!("Implement now · ← Chat → · {label}")),
            "{frame}"
        );
        key(&mut ui, K::Down, Mod::NONE);
        assert!(render(&mut ui, 80, 6).contains("Enter revise"));
        key(&mut ui, K::Up, Mod::NONE);
        key(&mut ui, K::Enter, Mod::NONE);
        let request = model.next(&mut ui).await;
        assert_eq!(
            request.tools.iter().any(|t| t == "bash"),
            access == Access::All
        );
        assert_eq!(ui.settings.access, access);
        request.answer("implemented");
        model.finish(&mut ui, "implemented").await;
    }
    Ok(())
}

#[tokio::test]
async fn a_paused_queue_stays_paused_while_reviewing_and_running_a_plan() -> Result<()> {
    let (_root, mut ui, mut model) = project()?;
    ui.submit("/plan first");
    ui.paste_text("leave this one until later");
    key(&mut ui, K::Tab, Mod::NONE);
    ui.queue.pause();
    model.complete(&mut ui, "do the first task").await;
    assert!(render(&mut ui, 80, 6).contains("Plan ready"));
    key(&mut ui, K::Enter, Mod::NONE);
    model.complete(&mut ui, "implemented").await;
    assert!(ui.queue.paused && !ui.busy());
    assert_eq!(ui.queue.items[0].draft, "leave this one until later");
    Ok(())
}

#[tokio::test]
async fn resuming_an_interrupted_plan_keeps_the_recovered_draft_read_only() -> Result<()> {
    let (_root, mut ui, mut model) = project()?;
    let request = "inspect this\n".repeat(160);
    ui.submit(&format!("/plan {request}"));
    let _held = model.next(&mut ui).await;
    key(&mut ui, K::Esc, Mod::NONE);
    ui.submit("/restart");
    assert!(!ui.busy());
    let draft = ui
        .input(event::Event::Key(KeyEvent::new(K::Enter, Mod::NONE)))
        .unwrap();
    assert!(draft.starts_with("/plan "), "{draft}");
    ui.submit(&draft);
    let retried = model.next(&mut ui).await;
    assert_eq!(retried.users.last().unwrap(), request.trim());
    assert!(!retried.tools.iter().any(|t| t == "write"));
    retried.answer("the revised plan");
    model.finish(&mut ui, "the revised plan").await;
    assert!(render(&mut ui, 80, 6).contains("Plan ready"));
    Ok(())
}

#[tokio::test]
async fn a_correction_recovered_from_a_cancelled_plan_cannot_silently_enable_writes() -> Result<()>
{
    for recall in [false, true] {
        let (_root, mut ui, mut model) = project()?;
        ui.submit("/plan add tests");
        let _held = model.next(&mut ui).await;
        ui.paste_text("include integration tests");
        key(&mut ui, K::Enter, Mod::NONE);
        key(&mut ui, K::Esc, Mod::NONE);
        if recall {
            key(&mut ui, K::Up, Mod::ALT);
            let draft = ui
                .input(event::Event::Key(KeyEvent::new(K::Enter, Mod::NONE)))
                .unwrap();
            ui.submit(&draft);
        } else {
            ui.submit("/queue resume");
        }
        let retry = model.next(&mut ui).await;
        assert_eq!(retry.users.last().unwrap(), "include integration tests");
        assert!(!retry.tools.iter().any(|t| t == "write"));
        retry.answer("new plan");
        model.finish(&mut ui, "new plan").await;
        assert!(render(&mut ui, 80, 6).contains("Plan ready"));
    }
    Ok(())
}

#[tokio::test]
async fn reviewing_a_compacted_conversation_still_operates_on_the_complete_plan() -> Result<()> {
    for feedback in ["", "skip the last step"] {
        let (_root, mut ui, mut model) = project()?;
        let plan = format!(
            "{}\nKeep the data file intact.\n{}",
            "inspect ".repeat(90),
            "test ".repeat(150)
        );
        ui.submit(&format!("/plan {}", "old history ".repeat(1000)));
        model.complete(&mut ui, &plan).await;
        key(&mut ui, K::Char('g'), Mod::CONTROL);
        let used = ui.context.tokens();
        ui.submit("/compact");
        assert!(ui.context.tokens() < used);
        key(&mut ui, K::Char('g'), Mod::CONTROL);
        if !feedback.is_empty() {
            ui.paste_text(feedback);
        }
        key(&mut ui, K::Enter, Mod::NONE);
        let next = model.next(&mut ui).await;
        assert_eq!(
            next.answers
                .iter()
                .filter(|answer| *answer == &plan)
                .count(),
            1
        );
        assert_eq!(
            next.tools.iter().any(|name| name == "write"),
            feedback.is_empty()
        );
        next.answer("done");
        model.finish(&mut ui, "done").await;
        ui.submit("/compact undo");
        let original = ui
            .session
            .messages
            .iter()
            .filter(|msg| matches!(msg, Message::Assistant(r) if r.text == plan))
            .count();
        assert_eq!(original, 1);
    }
    Ok(())
}

#[tokio::test]
async fn a_clarification_during_planning_waits_for_input_before_offering_implementation()
-> Result<()> {
    let (_root, mut ui, mut model) = project()?;
    ui.submit("/plan add an endpoint");
    let call = model.next(&mut ui).await;
    call.call(
        "ask_user",
        serde_json::json!({"question":"Where should it listen?"}),
    );
    model.prompt(&mut ui).await;
    key(&mut ui, K::Enter, Mod::NONE);
    assert!(ui.panel == Panel::Question);
    let frame = render(&mut ui, 90, 18);
    assert!(frame.contains("Where should it listen?") && !frame.contains("Implement now"));
    assert!(frame.contains("Enter an answer"), "{frame}");
    ui.paste_text("local only");
    key(&mut ui, K::Char('j'), Mod::CONTROL);
    ui.paste_text("port 8080");
    key(&mut ui, K::Enter, Mod::NONE);
    let next = model.next(&mut ui).await;
    assert_eq!(next.results[0].content, "local only\nport 8080");
    next.call(
        "ask_user",
        serde_json::json!({"question":"Choose","options":["first","second"],"recommended":1}),
    );
    model.prompt(&mut ui).await;
    key(&mut ui, K::Char('2'), Mod::NONE);
    key(&mut ui, K::Enter, Mod::NONE);
    let next = model.next(&mut ui).await;
    assert_eq!(next.results[0].content, "second");
    next.answer("Bind localhost on port 8080.");
    model.finish(&mut ui, "Bind localhost on port 8080.").await;
    assert!(ui.plan.focused() && ui.answer.is_empty());
    Ok(())
}

#[tokio::test]
async fn resuming_a_completed_proposal_offers_review_without_taking_over_the_composer() -> Result<()>
{
    let (_root, mut ui, mut model) = project()?;
    ui.submit("/plan write a test");
    model.complete(&mut ui, "first draft").await;
    ui.paste_text("include the rollback");
    key(&mut ui, K::Enter, Mod::NONE);
    model
        .complete(&mut ui, "verified proposal with rollback")
        .await;
    key(&mut ui, K::Char('g'), Mod::CONTROL);
    ui.submit("/clear");
    ui.submit("/resume latest");
    assert_eq!(ui.last_answer, "verified proposal with rollback");
    assert!(render(&mut ui, 80, 6).contains("Plan ready · /decide"));
    assert!(!ui.plan.focused() && !ui.busy());
    ui.paste_text("draft for later");
    key(&mut ui, K::Char('g'), Mod::CONTROL);
    assert!(render(&mut ui, 80, 6).contains("Implement now"));
    key(&mut ui, K::Enter, Mod::NONE);
    let run = model.next(&mut ui).await;
    assert_eq!(ui.mode(), Mode::Chat);
    assert_eq!(
        run.answers,
        ["first draft", "verified proposal with rollback"]
    );
    assert_eq!(ui.edit.lines(), ["draft for later"]);
    run.answer("implemented");
    model.finish(&mut ui, "implemented").await;
    ui.submit("/restart");
    assert!(!render(&mut ui, 80, 6).contains("Plan ready"));
    Ok(())
}

#[tokio::test]
async fn resuming_an_ordinary_answer_or_a_diff_review_never_offers_execution() -> Result<()> {
    for command in ["a chat", "/review look for errors"] {
        let (_root, mut ui, mut model) = project()?;
        ui.changes = "diff --git a/test b/test".into();
        ui.submit(command);
        model.complete(&mut ui, "Plan ready · looks fine").await;
        ui.submit("/restart");
        key(&mut ui, K::Char('g'), Mod::CONTROL);
        assert!(!ui.plan.focused() && !ui.busy());
        assert!(!render(&mut ui, 80, 6).contains("Plan ready"));
        assert_eq!(ui.last_answer, "Plan ready · looks fine");
    }
    Ok(())
}

#[tokio::test]
async fn an_approved_revision_keeps_every_instruction_from_planning() -> Result<()> {
    for restart in [false, true] {
        let (_root, mut ui, mut model) = project()?;
        ui.submit("/plan an unrelated report");
        model.complete(&mut ui, "report plan").await;
        key(&mut ui, K::Esc, Mod::NONE);
        ui.submit("/plan fix the parser and stop after verification");
        model.complete(&mut ui, "first draft").await;
        ui.paste_text("cover empty input");
        key(&mut ui, K::Enter, Mod::NONE);
        let revision = model.next(&mut ui).await;
        ui.paste_text("keep the public API");
        key(&mut ui, K::Enter, Mod::NONE);
        revision.answer("partial draft");
        model.complete(&mut ui, "second draft").await;
        if restart {
            ui.submit("/restart");
            key(&mut ui, K::Char('g'), Mod::CONTROL);
        }
        key(&mut ui, K::Left, Mod::NONE);
        key(&mut ui, K::Enter, Mod::NONE);
        let _lead = model.next(&mut ui).await;
        assert_eq!(ui.mode(), Mode::PersistentSwarm);
        for text in [
            "fix the parser and stop after verification",
            "cover empty input",
            "keep the public API",
        ] {
            assert_eq!(
                ui.last_prompt.matches(text).count(),
                1,
                "restart={restart} {text}: {}",
                ui.last_prompt
            );
        }
        assert!(!ui.last_prompt.contains("unrelated report"));
        ui.cancel();
    }
    Ok(())
}
