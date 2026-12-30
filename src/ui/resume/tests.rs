use super::*;

fn steer(ui: &mut Ui, message: &str) {
    ui.edit = editor(message);
    assert!(ui.key(KeyEvent::new(K::Enter, Mod::NONE)).is_none());
    assert!(ui.edit.is_empty());
}

#[tokio::test]
async fn interrupt_keeps_delivered_corrections_as_context_and_only_requeues_the_rest() -> Result<()>
{
    for restart in [false, true] {
        let (_root, mut ui, mut script) = testing::project()?;
        if restart {
            ui.submit("/queue save on");
        } else {
            ui.journal = None;
        }
        ui.submit("change the files");
        let first = script.next(&mut ui).await;
        steer(&mut ui, "only review them");
        steer(&mut ui, "keep all files unchanged");
        first.answer("checking");
        let second = script.next(&mut ui).await;
        assert_eq!(
            second.users,
            [
                "change the files",
                "only review them",
                "keep all files unchanged"
            ]
        );
        steer(&mut ui, "next question");
        ui.key(KeyEvent::new(K::Esc, Mod::NONE));
        ui.tick().await;
        if restart {
            let saved = ui.journal.as_ref().unwrap().load("latest").unwrap();
            ui.restore(saved, "");
            assert_eq!(ui.edit.lines(), ["keep all files unchanged"]);
            ui.edit = editor("");
        }
        assert!(ui.queue.paused);
        assert_eq!(ui.queue.items.len(), 1);
        assert_eq!(ui.queue.items[0].draft, "next question");
        ui.submit("continue");
        let resumed = script.next(&mut ui).await;
        assert_eq!(
            resumed.users,
            [
                "change the files",
                "only review them",
                "keep all files unchanged",
                "continue"
            ]
        );
        resumed.answer("done");
        script.finish(&mut ui, "done").await;
        if restart {
            let saved = ui.journal.as_ref().unwrap().load("latest").unwrap();
            assert_eq!(
                serde_json::to_value(saved.state.messages).unwrap(),
                serde_json::to_value(&ui.session.messages).unwrap()
            );
        }
    }
    Ok(())
}
#[tokio::test]
async fn failed_inference_saves_only_its_own_delivered_input() -> Result<()> {
    let (_root, mut ui, mut script) = testing::project()?;
    let long = "only review this file\n".repeat(100);
    ui.submit("first task");
    let first = script.next(&mut ui).await;
    steer(&mut ui, "first correction");
    first.answer("initial");
    script.next(&mut ui).await.answer("done");
    script.finish(&mut ui, "done").await;
    ui.submit("second task");
    let initial = script.next(&mut ui).await;
    ui.paste_text(&long);
    ui.key(KeyEvent::new(K::Enter, Mod::NONE));
    initial.answer("checking");
    let failed = script.next(&mut ui).await;
    assert_eq!(failed.users.last().unwrap(), &long);
    failed.fail("provider disconnected");
    script.failed(&mut ui, "provider disconnected").await;
    assert!(ui.queue.items.is_empty());
    let saved = ui.journal.as_ref().unwrap().load("latest").unwrap();
    assert_eq!(saved.turns[0].steering, ["first correction"]);
    assert_eq!(saved.turns[1].steering, [long.as_str()]);
    ui.restore(saved, "");
    assert_eq!(ui.pastes.expand(&ui.edit.lines().join("\n")), long);
    ui.edit = editor("");
    ui.submit("continue");
    let next = script.next(&mut ui).await;
    assert_eq!(
        next.users,
        [
            "first task",
            "first correction",
            "second task",
            long.as_str(),
            "continue"
        ]
    );
    next.answer("done");
    script.finish(&mut ui, "done").await;
    Ok(())
}

#[tokio::test]
async fn replay_shows_delivered_steering_once_even_when_it_looks_like_an_internal_notice()
-> Result<()> {
    let (_root, mut ui, mut script) = testing::project()?;
    ui.submit("test and commit it");
    let lead = script.next(&mut ui).await;
    let first = "Use 3 subagents";
    let second = "[Worker reports] is text I typed";
    steer(&mut ui, first);
    steer(&mut ui, second);
    lead.answer("checking");
    script.complete(&mut ui, "finished").await;
    let saved = ui.journal.as_ref().unwrap().load("latest")?;
    assert_eq!(saved.turns[0].steering, [first, second]);
    ui.pending.clear();
    ui.restore(saved, "");
    for input in [first, second] {
        assert_eq!(
            ui.pending
                .iter()
                .filter(|line| line.to_string() == format!("› {input}"))
                .count(),
            1
        );
    }
    ui.submit("continue");
    let next = script.next(&mut ui).await;
    assert_eq!(
        next.users,
        ["test and commit it", first, second, "continue"]
    );
    next.answer("ok");
    script.finish(&mut ui, "ok").await;
    Ok(())
}

#[tokio::test]
async fn a_saved_plan_selected_from_the_session_picker_waits_for_f2_and_uses_the_original_model()
-> Result<()> {
    use testing::{key, render};
    let (_root, mut ui, mut model) = testing::project()?;
    ui.submit("/sessions");
    assert!(
        ui.panel == Panel::None
            && ui
                .pending
                .iter()
                .any(|s| s.to_string().contains("No saved conversations"))
    );
    ui.submit("/plan make a greeting");
    model.complete(&mut ui, "Write hello.txt").await;
    let plan = ui.journal.as_ref().unwrap().id().unwrap().to_owned();
    key(&mut ui, K::Esc, Mod::NONE);
    ui.submit("/new");
    let mut other = ui.choice.clone().unwrap();
    other.id = "other".into();
    ui.list.models.push(other.clone());
    ui.use_model(other);
    ui.submit("unrelated");
    model.complete(&mut ui, "different answer").await;
    ui.submit("/resume");
    assert!(ui.panel == Panel::Sessions);
    key(&mut ui, K::Down, Mod::NONE);
    assert_eq!(ui.index, 1);
    if ui.saved_sessions[ui.index].id != plan {
        key(&mut ui, K::Up, Mod::NONE);
    }
    for width in [40, 100] {
        let screen = render(&mut ui, width, 14);
        assert!(
            screen.contains(&plan) && screen.contains("make a greeting"),
            "{screen}"
        );
    }
    key(&mut ui, K::Char('x'), Mod::CONTROL);
    assert!(matches!(ui.clipboard.paste()?, clipboard::Content::Text(s) if s == "make a greeting"));
    key(&mut ui, K::Enter, Mod::NONE);
    assert!(ui.panel == Panel::None && !ui.busy());
    assert_eq!(ui.choice.as_ref().unwrap().id, "test");
    assert_eq!(ui.last_answer, "Write hello.txt");
    assert_eq!(ui.journal.as_ref().unwrap().id(), Some(plan.as_str()));
    assert!(render(&mut ui, 78, 7).contains("F2 review"));
    key(&mut ui, K::F(2), Mod::NONE);
    key(&mut ui, K::Enter, Mod::NONE);
    let run = model.next(&mut ui).await;
    assert_eq!(run.answers, ["Write hello.txt"]);
    run.answer("implemented");
    model.finish(&mut ui, "implemented").await;
    Ok(())
}

#[tokio::test]
async fn restored_team_posts_and_missing_images_are_visible_without_restarting_workers()
-> Result<()> {
    let (_root, mut ui, _model) = testing::project()?;
    ui.log_start(sessions::Prompt::plain("review screenshot", Mode::Swarm), 1)?;
    ui.session.messages.push(Message::user(
        "review screenshot",
        vec![Image::new("image/png", b"sample")?],
    ));
    for (from, message) in [("you", "focus on status"), ("qa", "looks good")] {
        ui.session.posts.push(Post {
            from: from.into(),
            to: None,
            message: message.into(),
        });
    }
    ui.log_finish(Some("finished"), sessions::AnswerKind::Reply);
    ui.submit("/restart");
    assert!(!ui.busy() && !ui.members.contains_key("you"));
    assert_eq!(ui.members["qa"].activity(), "saved posts");
    assert_eq!(ui.board.post().unwrap().message, "looks good");
    assert!(
        ui.pending
            .iter()
            .any(|line| line.to_string().contains("1 image(s) omitted"))
    );
    assert!(matches!(&ui.session.messages[0], Message::User(text) if text.contains("omitted")));
    assert!(ui.images.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_busy_session_stays_selected_so_enter_can_retry_once_the_writer_exits() -> Result<()> {
    use testing::{key, render};
    let (root, mut ui, _model) = testing::project()?;
    let mut other = sessions::Journal::new(
        root.path().join("logs"),
        ui.settings.workspace.root().to_owned(),
    );
    other.begin(
        &ui.choice.as_ref().unwrap().into(),
        "work elsewhere",
        Mode::Plan,
        0,
        &Session::default(),
    )?;
    let write = Call {
        id: "touch".into(),
        name: "write".into(),
        args: serde_json::json!({"path":"file.txt","content":"hello"}),
    };
    let log = other.recorder();
    log.observe("lead", &Event::Tool(&write))?;
    log.observe(
        "lead",
        &Event::Result(&ToolResult::from_call(&write, Ok("ok".into()))),
    )?;
    ui.submit("/sessions");
    key(&mut ui, K::Enter, Mod::NONE);
    assert!(ui.panel == Panel::Sessions);
    assert!(render(&mut ui, 76, 12).contains("session busy"));
    assert!(ui.session.messages.is_empty() && ui.edit.is_empty());
    other.interrupt();
    key(&mut ui, K::Enter, Mod::NONE);
    assert!(ui.panel == Panel::None);
    assert_eq!(ui.edit.lines(), ["/plan work elsewhere"]);
    assert!(
        ui.pending
            .iter()
            .any(|s| s.to_string().contains("file.txt"))
    );
    assert!(!ui.busy());
    Ok(())
}

#[tokio::test]
async fn an_outside_reader_can_distinguish_inference_worker_wait_and_report_receipt() -> Result<()>
{
    let (_root, mut ui, mut model) = testing::project()?;
    let details = |ui: &Ui| -> Result<String> {
        let saved = ui.journal.as_ref().unwrap().load("latest")?;
        Ok(saved.turns[0]
            .details()
            .cloned()
            .collect::<Vec<_>>()
            .join("\n"))
    };
    ui.submit("check the project");
    let first = model.next(&mut ui).await;
    assert!(details(&ui)?.contains("lead · model request started"));
    first.call(
        "subagent",
        serde_json::json!({
            "tasks":[{"name":"qa","task":"PRIVATE assignment"}]
        }),
    );
    let a = model.next(&mut ui).await;
    let b = model.next(&mut ui).await;
    let (lead, worker) = if a.agent == "lead" { (a, b) } else { (b, a) };
    assert_eq!(worker.agent, "qa");
    assert!(details(&ui)?.contains("qa · worker started"));
    lead.call("wait_for_workers", serde_json::json!({}));
    model
        .pump_until(&mut ui, |ui| {
            ui.members["lead"].state().contains("wait_for_workers")
        })
        .await;
    let waiting = details(&ui)?;
    assert!(waiting.contains("lead · waiting for workers"), "{waiting}");
    worker.answer("PRIVATE report");
    let integrated = model.next(&mut ui).await;
    assert!(
        integrated
            .users
            .iter()
            .any(|s| s.contains("PRIVATE report"))
    );
    let ready = details(&ui)?;
    assert!(
        ready.contains("qa · worker finished") && ready.contains("lead · received 1 worker report"),
        "{ready}"
    );
    assert!(!ready.contains("PRIVATE"), "{ready}");
    ui.cancel();
    let saved = ui.journal.as_ref().unwrap().load("latest")?;
    let state = format!("{:?}", saved.state.messages);
    assert!(
        !state.contains("PRIVATE") && !state.contains("worker finished"),
        "{state}"
    );
    Ok(())
}

#[tokio::test]
async fn an_interruption_before_any_action_recovers_only_the_draft() -> Result<()> {
    for (current, explicit) in [(Mode::Goal, false), (Mode::Chat, false), (Mode::Chat, true)] {
        let (_root, mut ui, mut model) = testing::project()?;
        ui.default_mode = current;
        let prompt = if explicit {
            "/goal inspect the parser"
        } else {
            "inspect the parser"
        };
        if explicit {
            ui.submit(prompt);
        } else {
            ui.start(prompt, Mode::Goal);
        }
        let _pending = model.next(&mut ui).await;
        ui.cancel();
        ui.pending.clear();
        ui.submit("/restart");
        let shown = testing::shown(&ui);
        assert!(shown.contains("only in the draft"), "{shown}");
        assert!(
            shown.contains("continue") && !shown.contains("/goal continue"),
            "{shown}"
        );
        assert_eq!(
            shown.contains("Prefix the draft with /goal"),
            current != Mode::Goal && !explicit
        );
        assert_eq!(ui.edit.lines(), [prompt]);
        assert!(ui.session.messages.is_empty() && !ui.busy());
        ui.edit = editor("");
        ui.submit("continue");
        let request = model.next(&mut ui).await;
        assert_eq!(request.users, ["continue"]);
        ui.cancel();
    }
    Ok(())
}

#[tokio::test]
async fn supplying_a_new_prompt_does_not_claim_the_old_prompt_was_restored() -> Result<()> {
    let (_root, mut ui, mut model) = testing::project()?;
    ui.submit("original");
    let _pending = model.next(&mut ui).await;
    ui.cancel();
    let saved = ui.journal.as_ref().unwrap().load_for_resume("latest")?;
    ui.pending.clear();
    ui.restore(saved, "new request");
    assert!(ui.edit.is_empty());
    let shown = testing::shown(&ui);
    assert!(
        shown.contains("isn't in model history") && !shown.contains("draft"),
        "{shown}"
    );
    ui.submit("new request");
    assert_eq!(model.next(&mut ui).await.users, ["new request"]);
    ui.cancel();
    Ok(())
}

#[tokio::test]
async fn interrupted_goal_explains_how_to_continue_without_changing_mode_or_access() -> Result<()> {
    let (_root, mut ui, mut model) = testing::project()?;
    ui.settings.access = Access::Read;
    ui.submit("/goal inspect this project");
    model
        .next(&mut ui)
        .await
        .call("read", serde_json::json!({"path":"missing.txt"}));
    let _held = model.next(&mut ui).await;
    ui.cancel();
    ui.pending.clear();
    ui.submit("/restart");
    let text = testing::shown(&ui);
    for part in [
        "[interrupted] · Goal",
        "prior edits",
        "Plain messages use Chat",
        "/goal continue",
    ] {
        assert!(text.contains(part), "missing {part} in {text}");
    }
    assert!(!ui.busy());
    assert_eq!(ui.edit.lines(), ["/goal inspect this project"]);
    assert_eq!(ui.mode(), Mode::Chat);
    assert_eq!(ui.settings.access, Access::Read);
    ui.edit = editor("");
    ui.submit("/goal continue");
    let next = model.next(&mut ui).await;
    assert!(next.tools.iter().any(|t| t == "finish_goal"));
    assert!(!next.tools.iter().any(|t| t == "write" || t == "bash"));
    assert_eq!(next.users, ["inspect this project", "continue"]);
    ui.cancel();
    Ok(())
}

#[tokio::test]
async fn tool_heavy_resume_suggests_reversible_compaction_below_the_context_warning() -> Result<()>
{
    let (_root, mut ui, mut model) = testing::project()?;
    ui.choice.as_mut().unwrap().context = Some(1_000_000);
    ui.settings.access = Access::Write;
    std::fs::write(
        ui.settings.workspace.root().join("source"),
        "x".repeat(40 * 1024),
    )?;
    ui.submit("inspect this");
    for _ in 0..3 {
        model
            .next(&mut ui)
            .await
            .call("read", serde_json::json!({"path":"source"}));
    }
    model.complete(&mut ui, "reviewed").await;

    ui.submit("/goal implement");
    for i in 0..5 {
        let path = format!("part-{i}-{}", "a".repeat(70));
        model
            .next(&mut ui)
            .await
            .call("write", serde_json::json!({"path":path,"content":"work"}));
    }
    let active = model.next(&mut ui).await;
    steer(&mut ui, "keep existing edits");
    active.answer("checking");
    let _held = model.next(&mut ui).await;
    ui.cancel();
    ui.pending.clear();
    ui.submit("/restart");
    let restored = testing::shown(&ui);
    assert!(!ui.busy());
    assert!(
        restored.contains("tool results 120 KiB") && restored.contains("/compact undo"),
        "{restored}"
    );
    assert!(
        !ui.usage_label().contains("/compact"),
        "{}",
        ui.usage_label()
    );
    let all = serde_json::to_value(&ui.session.messages)?;
    let count = ui.session.messages.len();
    let recovery = &all.as_array().unwrap()[count - 3..];
    let draft = ui.edit.lines().to_vec();
    assert_eq!(draft, ["keep existing edits"]);
    ui.submit("/compact");
    let smaller = serde_json::to_value(&ui.session.messages)?;
    assert!(smaller.as_array().unwrap().len() < count);
    assert!(
        smaller.as_array().unwrap().ends_with(recovery),
        "{}",
        smaller
    );
    ui.submit("/compact");
    ui.submit("/compact undo");
    assert_eq!(serde_json::to_value(&ui.session.messages)?, all);
    assert_eq!(ui.edit.lines(), draft);
    Ok(())
}

#[tokio::test]
async fn a_later_paste_cannot_replace_a_correction_in_recovery_or_the_journal() -> Result<()> {
    let literal = "keep [pasted 1 lines #1] as text";
    let unsent = "unsubmitted draft ".repeat(200);
    for delivered in [false, true] {
        let (_root, mut ui, mut script) = testing::project()?;
        ui.submit("/queue save on");
        ui.submit("initial");
        let first = script.next(&mut ui).await;
        steer(&mut ui, literal);
        ui.paste_text(&unsent);
        if delivered {
            first.answer("checking");
            let second = script.next(&mut ui).await;
            assert_eq!(second.users, ["initial", literal]);
            second.answer("done");
            script.finish(&mut ui, "done").await;
        } else {
            ui.cancel();
            ui.tick().await;
        }
        let saved = ui.journal.as_ref().unwrap().load("latest")?;
        let recovered = if delivered {
            &saved.turns[0].steering[0]
        } else {
            &saved.waiting.as_ref().unwrap()[0].0
        };
        assert_eq!(recovered, literal, "delivered={delivered}");
        assert_eq!(ui.pastes.expand(&ui.edit.lines().join("\n")), unsent);
    }
    Ok(())
}
