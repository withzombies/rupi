use super::*;
use testing::key;

#[tokio::test]
async fn recover_only_unconsumed_steers() {
    let mut ui = testing::ui_with_model();
    for text in ["sent", "unsent"] {
        ui.edit = editor(text);
        ui.queue_turn();
        let (tx, rx) = tokio::sync::oneshot::channel();
        if text == "sent" {
            tx.send(()).unwrap();
        }
        ui.queue
            .steering
            .push((ui.queue.items.pop_back().unwrap(), rx));
    }
    ui.edit = editor("newer");
    ui.queue.recover();
    assert!(ui.queue.paused);
    assert_eq!(ui.queue.items.len(), 1);
    assert_eq!(ui.queue.items[0].draft, "unsent");
    assert_eq!(ui.edit.lines(), ["newer"]);
}
#[tokio::test]
async fn edit_and_remove_in_order() {
    let mut ui = testing::ui_with_model();
    for text in ["a", "b", "c"] {
        ui.edit = editor(text);
        ui.queue_turn();
    }
    ui.submit("/queue pause");
    ui.submit("/queue remove 2");
    ui.submit("/queue edit 1 first task");
    assert_eq!(ui.queue.items[0].draft, "first task");
    assert_eq!(ui.queue.items[1].draft, "c");
    assert!(!ui.submit("/quit"));
    assert!(ui.submit("/quit discard"));
}
#[tokio::test]
async fn queue_recovers_paused_without_shell_dispatch() -> Result<()> {
    let (_root, mut ui, mut model) = testing::project()?;
    ui.start("initial", Mode::Chat);
    ui.commands.set_live("/queue save on");
    key(&mut ui, K::Enter, Mod::NONE);
    assert!(ui.queue.save);
    for text in ["!echo literal", "/yolo"] {
        ui.edit = editor(text);
        ui.queue_turn();
        ui.sync_queue();
    }
    ui.cancel();
    assert!(ui.submit("/quit"));
    let saved = ui.journal.as_ref().unwrap().load("latest")?;
    ui.restore(saved, "");
    assert!(ui.queue.paused && !ui.busy() && ui.queue.items.len() == 2);
    ui.submit("/queue resume");
    assert_eq!(ui.last_prompt, "!echo literal");
    assert!(ui.user_shell.is_none());
    model.complete(&mut ui, "ok").await;
    assert_eq!(ui.last_prompt, "/yolo");
    assert_eq!(ui.settings.access, Access::Ask);
    model.complete(&mut ui, "ok").await;
    assert!(
        ui.journal
            .as_ref()
            .unwrap()
            .load("latest")?
            .waiting
            .unwrap()
            .is_empty()
    );
    Ok(())
}
#[tokio::test]
async fn tab_waits_for_the_whole_turn_and_keeps_later_drafts_separate() -> Result<()> {
    let (_root, mut ui, mut model) = testing::project()?;
    ui.submit("/vision on");
    // With two steps the lead must join its worker before reporting.
    ui.settings.max_steps = 2;
    ui.settings.workers = Some(1);
    ui.start("initial", Mode::Swarm);
    let lead = model.next(&mut ui).await;
    assert_eq!(lead.agent, "lead");
    lead.call(
        "subagent",
        serde_json::json!({"tasks":[{"name":"qa","task":"check the result"}]}),
    );
    let worker = model.next(&mut ui).await;
    assert_eq!(worker.agent, "qa");
    ui.commands.suggest = true;
    key(&mut ui, K::Tab, Mod::NONE);
    assert!(ui.queue.items.is_empty());
    let long = format!("{}\n  [pasted 1 lines #123]\n", "test ".repeat(500));
    ui.paste_text(&long);
    ui.images.push(Image::new("image/png", b"first")?);
    key(&mut ui, K::Tab, Mod::NONE);
    ui.edit = editor("then document it");
    key(&mut ui, K::Tab, Mod::NONE);
    assert_eq!(ui.last_prompt, "initial");
    assert!(testing::render(&mut ui, 40, 6).contains("2 queued"));
    ui.edit = editor("still typing");
    ui.images.push(Image::new("image/jpeg", b"unsent")?);
    worker.answer("checked");
    model.complete(&mut ui, "integrated").await;
    assert_eq!(ui.mode(), Mode::Chat);
    assert_eq!(ui.last_prompt, long);
    assert!(!ui.commands.next.pending());
    model.complete(&mut ui, "tested").await;
    assert_eq!(ui.last_prompt, "then document it");
    assert!(!ui.commands.next.pending());
    ui.commands.suggest = false;
    model.complete(&mut ui, "documented").await;
    assert!(!ui.busy());
    assert_eq!(ui.edit.lines(), ["still typing"]);
    assert_eq!(ui.images[0].media_type(), "image/jpeg");
    let saved = ui.journal.as_ref().unwrap().load("latest")?;
    let prompts = saved
        .turns
        .iter()
        .map(|t| (t.prompt.as_str(), t.images))
        .collect::<Vec<_>>();
    assert_eq!(
        prompts,
        [("initial", 0), (long.as_str(), 1), ("then document it", 0)]
    );
    assert!(saved.turns.iter().all(|t| t.answer.is_some()));
    Ok(())
}

#[tokio::test]
async fn tab_explains_literal_commands_and_shows_the_actual_queued_mode() {
    let mut ui = testing::ui_with_model();
    testing::mark_busy(&mut ui, Mode::Swarm);
    ui.default_mode = Mode::Goal;
    ui.history
        .remember("check edge cases", Some(Mode::Persistent));
    key(&mut ui, K::Up, Mod::NONE);
    let frame = testing::render(&mut ui, 72, 6);
    assert!(
        frame.contains("/persistent is text · Tab queues Goal"),
        "{frame}"
    );
    key(&mut ui, K::Tab, Mod::NONE);
    assert_eq!(ui.queue.items[0].draft, "/persistent check edge cases");
    assert_eq!(ui.queue.items[0].purpose.mode(), Mode::Goal);
    assert!(ui.hint.contains("Queued as Goal text") && ui.hint.contains("Alt-Up"));

    ui.default_mode = Mode::Persistent;
    ui.paste_text("  /yolo");
    let frame = testing::render(&mut ui, 72, 6);
    assert!(frame.contains("/yolo is text · Tab queues Chat"), "{frame}");
    key(&mut ui, K::Tab, Mod::NONE);
    assert_eq!(ui.queue.items[1].draft, "  /yolo");
    assert_eq!(ui.queue.items[1].purpose.mode(), Mode::Chat);

    ui.commands.set_live("/queue");
    key(&mut ui, K::Enter, Mod::NONE);
    let queue = testing::shown(&ui);
    assert!(
        queue.contains("Goal ·") && queue.contains("Chat ·"),
        "{queue}"
    );
    assert_eq!(ui.mode(), Mode::Swarm);
    assert_eq!(ui.settings.access, Access::Ask);
    ui.cancel();
}

#[tokio::test]
async fn escaped_commands_and_absolute_paths_queue_without_a_command_warning() {
    let mut ui = testing::ui_with_model();
    testing::mark_busy(&mut ui, Mode::Chat);
    for (draft, expected) in [
        (r"\/goal explain", "/goal explain"),
        ("/tmp/goal check", "/tmp/goal check"),
        ("read /persistent", "read /persistent"),
    ] {
        ui.edit = editor(draft);
        assert!(!testing::render(&mut ui, 72, 6).contains("is text"));
        key(&mut ui, K::Tab, Mod::NONE);
        assert!(ui.hint.is_empty(), "{}", ui.hint);
        assert_eq!(ui.queue.items.back().unwrap().draft, expected);
    }
    ui.cancel();
}

#[tokio::test]
async fn persistent_finish_shows_the_full_summary_once() -> Result<()> {
    let (_root, mut ui, mut model) = testing::project()?;
    ui.submit("/persistent monitor and stop after this check");
    model.next(&mut ui).await.call(
        "finish_persistent",
        serde_json::json!({"status":"user_limit","limit":"stop after this check","summary":"Monitor verified","evidence":"One check complete"}),
    );
    model
        .finish(
            &mut ui,
            "Monitor verified\nUser limit reached: stop after this check\nOne check complete",
        )
        .await;
    let shown = testing::shown(&ui);
    assert_eq!(shown.matches("Monitor verified").count(), 1, "{shown}");
    assert!(shown.contains("One check complete"), "{shown}");
    Ok(())
}

#[tokio::test]
async fn persistent_rest_shows_the_next_check_and_wakes_for_enter_or_tab() -> Result<()> {
    for queue in [false, true] {
        let (_root, mut ui, mut model) = testing::project()?;
        ui.submit("/persistent watch the build");
        model.next(&mut ui).await.call(
            "sleep",
            serde_json::json!({"duration_ms":60000,"next":"Check build results"}),
        );
        assert!(
            model
                .pump_until(&mut ui, |u| {
                    u.members.get("lead").is_some_and(|m| m.action.is_some())
                })
                .await
                .is_none()
        );
        let interval = ui.tick().await.expect("refresh countdown while sleeping");
        assert!(interval >= Duration::from_millis(200), "{interval:?}");
        let screen = testing::render(&mut ui, 96, 8);
        assert!(
            screen.contains("resting")
                && screen.contains("60s left")
                && screen.contains("Check build results"),
            "{screen}"
        );
        let timing = ui.members["lead"].timing();
        assert!(
            timing.contains("60s left") && timing.contains("Check build results"),
            "{timing}"
        );
        ui.edit = editor("new request");
        key(&mut ui, if queue { K::Tab } else { K::Enter }, Mod::NONE);
        let lead = model.next(&mut ui).await;
        assert_eq!(lead.agent, "lead");
        assert!(lead.results[0].content.contains("input"));
        if queue {
            assert!(
                lead.tools.is_empty(),
                "the lead should give a final report before starting queued work"
            );
            lead.answer("paused monitor");
            let queued = model.next(&mut ui).await;
            assert_eq!(ui.mode(), Mode::Chat);
            assert_eq!(queued.users.last().unwrap(), "new request");
            queued.answer("finished");
            model.finish(&mut ui, "finished").await;
        } else {
            assert_eq!(lead.users.last().unwrap(), "new request");
            assert!(lead.tools.iter().any(|t| t == "sleep"));
            ui.cancel();
        }
    }
    Ok(())
}

#[tokio::test]
async fn persistent_toggles_without_starting_work_and_combines_with_swarm() -> Result<()> {
    let (_root, mut ui, _model) = testing::project()?;
    ui.submit("/persistent");
    assert!(!ui.busy() && ui.hint.contains("send a task"));
    assert_eq!(ui.mode(), Mode::Persistent);
    ui.submit("/swarm improve the code");
    assert_eq!(ui.mode(), Mode::PersistentSwarm);
    assert_eq!(ui.queued_mode(), Mode::Chat);
    assert_eq!(ui.default_mode, Mode::Persistent);
    ui.cancel();
    ui.submit("/persistent");
    assert_eq!(ui.mode(), Mode::Chat);
    ui.submit("/swarm");
    ui.submit("/persistent");
    assert_eq!(ui.mode(), Mode::PersistentSwarm);
    ui.submit("/persistent");
    assert_eq!(ui.mode(), Mode::Swarm);
    assert!(!ui.busy());
    Ok(())
}

#[tokio::test]
async fn queued_chat_takes_priority_and_leaves_persistent_mode_selected() {
    let (_root, mut ui, mut model) = testing::project().unwrap();
    ui.submit("/persistent");
    ui.submit("initial");
    let ready = ui.queue.watch();
    ui.edit = editor("first");
    key(&mut ui, K::Tab, Mod::NONE);
    assert!(*ready.borrow());
    key(&mut ui, K::Up, Mod::ALT);
    assert!(!*ready.borrow());
    key(&mut ui, K::Tab, Mod::NONE);
    ui.edit = editor("second");
    key(&mut ui, K::Tab, Mod::NONE);
    model.complete(&mut ui, "answer").await;
    assert_eq!(ui.mode(), Mode::Chat);
    assert_eq!(ui.last_prompt, "first");
    assert!(*ready.borrow());
    model.complete(&mut ui, "first response").await;
    assert_eq!(ui.mode(), Mode::Chat);
    assert_eq!(ui.last_prompt, "second");
    assert!(!*ready.borrow());
    model.complete(&mut ui, "second response").await;
    ui.submit("manual");
    assert_eq!(ui.mode(), Mode::Persistent);
    ui.cancel();
}

#[tokio::test]
async fn stop_pauses_until_explicit_resume_or_recall() {
    let mut ui = testing::ui_with_model();
    ui.default_mode = Mode::Goal;
    ui.start("initial", Mode::Goal);
    for text in ["first", "second"] {
        ui.edit = editor(text);
        key(&mut ui, K::Tab, Mod::NONE);
    }
    key(&mut ui, K::Esc, Mod::NONE);
    assert!(ui.queue.paused && !ui.busy());
    let paused = testing::render(&mut ui, 80, 6);
    assert!(
        paused.contains("2 paused · first") && paused.contains("resume"),
        "{paused}"
    );
    ui.edit = editor("draft");
    key(&mut ui, K::Up, Mod::ALT);
    assert_eq!(ui.edit.lines(), ["draft"]);
    assert_eq!(ui.queue.items.len(), 2);
    ui.edit = editor("");
    key(&mut ui, K::Up, Mod::ALT);
    assert_eq!(ui.edit.lines(), ["second"]);
    key(&mut ui, K::Down, Mod::ALT);
    assert_eq!(ui.last_prompt, "first");
    assert_eq!(ui.mode(), Mode::Goal);
    assert_eq!(ui.edit.lines(), ["second"]);
    assert!(ui.queue.items.is_empty() && ui.busy());
    ui.cancel();
}

#[tokio::test]
async fn automatic_start_preserves_history_navigation_and_its_unsent_draft() {
    let (_root, mut ui, mut model) = testing::project().unwrap();
    ui.start("initial", Mode::Chat);
    ui.edit = editor("next");
    key(&mut ui, K::Tab, Mod::NONE);
    ui.edit = editor("unfinished");
    key(&mut ui, K::Up, Mod::NONE);
    assert_eq!(ui.edit.lines(), ["initial"]);
    model.complete(&mut ui, "done").await;
    assert_eq!(ui.edit.lines(), ["initial"]);
    key(&mut ui, K::Down, Mod::NONE);
    assert_eq!(ui.edit.lines(), ["next"]);
    key(&mut ui, K::Down, Mod::NONE);
    assert_eq!(ui.edit.lines(), ["unfinished"]);
    ui.cancel();
}

#[tokio::test]
async fn tab_only_queues_from_the_editor_while_approval_is_pending() {
    let mut ui = testing::ui_with_model();
    ui.start("initial", Mode::Chat);
    let mut reply = testing::approval(&mut ui, "lead", "Run this?");
    key(&mut ui, K::Tab, Mod::NONE);
    assert_eq!(ui.index, 1);
    key(&mut ui, K::BackTab, Mod::SHIFT);
    assert_eq!(ui.index, 0);
    assert_eq!(ui.settings.access, Access::Ask);
    assert!(reply.try_recv().is_err());
    assert!(ui.queue.items.is_empty());
    key(&mut ui, K::Char('g'), Mod::CONTROL);
    assert!(testing::render(&mut ui, 80, 6).contains("/decide question"));
    ui.edit = editor("after approval");
    key(&mut ui, K::Tab, Mod::NONE);
    assert!(ui.panel == Panel::Question);
    assert_eq!(ui.queue.items[0].draft, "after approval");
    assert!(reply.try_recv().is_err());
    ui.composed = None; // the user paused
    key(&mut ui, K::Char('n'), Mod::NONE);
    assert!(!reply.try_recv().unwrap());
    ui.cancel();
}

#[tokio::test]
async fn error_and_failed_launch_preserve_queue_and_images() -> Result<()> {
    let (_root, mut ui, mut model) = testing::project()?;
    ui.submit("/vision on");
    ui.submit("initial");
    let request = model.next(&mut ui).await;
    ui.images.push(Image::new("image/png", b"example")?);
    key(&mut ui, K::Enter, Mod::NONE);
    assert_eq!(ui.images.len(), 1);
    key(&mut ui, K::Tab, Mod::NONE);
    request.fail("provider failed");
    model.failed(&mut ui, "provider failed").await;
    assert!(ui.queue.paused);
    ui.choice = None;
    key(&mut ui, K::Down, Mod::ALT);
    assert!(ui.queue.paused && !ui.busy());
    key(&mut ui, K::Up, Mod::ALT);
    assert_eq!(ui.images.len(), 1);
    assert!(ui.queue.items.is_empty() && !ui.queue.paused);
    Ok(())
}

#[tokio::test]
async fn tab_keeps_panel_and_command_shortcuts_and_never_replays_commands() {
    let (_root, mut ui, mut model) = testing::project().unwrap();
    ui.start("initial", Mode::Chat);
    ui.open(Panel::Agents);
    key(&mut ui, K::Tab, Mod::NONE);
    assert!(ui.panel == Panel::Jobs);
    ui.open(Panel::None);
    ui.commands.set_live("/sto");
    key(&mut ui, K::Tab, Mod::NONE);
    assert_eq!(ui.commands.live(), "/stop");
    assert!(ui.queue.items.is_empty());
    key(&mut ui, K::Esc, Mod::NONE);
    ui.edit = editor("/yolo");
    key(&mut ui, K::Tab, Mod::NONE);
    model.complete(&mut ui, "done").await;
    assert_eq!(ui.last_prompt, "/yolo");
    assert_eq!(ui.settings.access, Access::Ask);
    ui.cancel();
}

#[tokio::test]
async fn enter_and_tab_run_through_the_agent_and_journal_in_order() -> Result<()> {
    let (_root, mut ui, mut model) = testing::project()?;
    ui.submit("original");
    let first = model.next(&mut ui).await;
    assert_eq!(first.users, ["original"]);
    ui.edit = editor("correction");
    key(&mut ui, K::Enter, Mod::NONE);
    ui.edit = editor("later");
    key(&mut ui, K::Tab, Mod::NONE);
    let frame = testing::render(&mut ui, 80, 6);
    assert!(frame.contains("1 before next step · correction"), "{frame}");
    assert!(frame.contains("1 queued after answer · later"), "{frame}");
    first.answer("initial answer");
    let second = model.next(&mut ui).await;
    assert_eq!(second.users, ["original", "correction"]);
    second.answer("corrected");
    let third = model.next(&mut ui).await;
    assert_eq!(third.users, ["original", "correction", "later"]);
    third.answer("done");
    model.finish(&mut ui, "done").await;
    let saved = ui.journal.as_ref().unwrap().load("latest")?;
    assert_eq!(saved.turns.len(), 2);
    assert_eq!(saved.turns[0].answer.as_deref(), Some("corrected"));
    assert_eq!(saved.turns[1].answer.as_deref(), Some("done"));
    Ok(())
}

#[tokio::test]
async fn recalled_prompts_remain_messages_even_when_they_look_like_commands() -> Result<()> {
    for text in [
        "/yolo",
        "  /quit discard",
        "!echo hello",
        "!!echo hello",
        r"\!literal",
        r"\/literal",
    ] {
        let (_root, mut ui, mut model) = testing::project()?;
        ui.restore_queue(vec![(text.into(), Mode::Chat)]);
        key(&mut ui, K::Up, Mod::ALT);
        for source in ["queue", "unfinished prompt", "history"] {
            assert!(
                ui.shell_draft().is_none(),
                "{source} turned {text} into a shell command"
            );
            let draft = ui
                .key(KeyEvent::new(K::Enter, Mod::NONE))
                .expect("expected editable prompt");
            assert!(!ui.submit(&draft), "{source} dispatched a quit command");
            assert_eq!(ui.settings.access, Access::Ask, "{source} changed access");
            assert!(ui.busy(), "{source} lost {text} · {:?}", ui.pending);
            assert_eq!(ui.last_prompt, text);
            if source == "queue" {
                ui.cancel();
                ui.session_command("/restart", "")?;
            } else {
                model.complete(&mut ui, "ok").await;
                key(&mut ui, K::Up, Mod::NONE);
            }
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_recalled_message_can_be_edited_then_queued_again_without_changing_its_meaning() {
    let (_root, mut ui, mut model) = testing::project().unwrap();
    ui.start("original", Mode::Chat);
    ui.restore_queue(vec![("!example".into(), Mode::Chat)]);
    key(&mut ui, K::Up, Mod::ALT);
    ui.edit.insert_str(" again");
    key(&mut ui, K::Tab, Mod::NONE);
    model.complete(&mut ui, "ok").await;
    assert_eq!(ui.last_prompt, "!example again");
    ui.cancel();
}

#[tokio::test]
async fn an_invalid_resume_cannot_release_any_paused_prompt() {
    let (_root, mut ui, mut model) = testing::project().unwrap();
    ui.restore_queue(vec![
        ("first".into(), Mode::Chat),
        ("second".into(), Mode::Chat),
    ]);
    ui.submit("/queue resume 2");
    assert!(ui.queue.paused && !ui.busy(), "unexpectedly started a turn");
    assert_eq!(ui.queue.items.len(), 2);
    ui.start("manual", Mode::Chat);
    ui.commands.set_live("/queue resume later");
    key(&mut ui, K::Enter, Mod::NONE);
    model.complete(&mut ui, "answer").await;
    assert!(ui.queue.paused && !ui.busy());
    assert_eq!(ui.queue.items.len(), 2);
}

#[tokio::test]
async fn invalid_queue_commands_leave_running_followups_unchanged() {
    let (_root, mut ui, mut model) = testing::project().unwrap();
    ui.start("initial", Mode::Chat);
    ui.edit = editor("waiting");
    key(&mut ui, K::Tab, Mod::NONE);
    for command in [
        "pause now",
        "remove 1 more",
        "edit 0 new",
        "edit 1",
        "save on 1",
        "drop 1",
    ] {
        ui.commands.set_live(&format!("/queue {command}"));
        key(&mut ui, K::Enter, Mod::NONE);
        assert!(!ui.queue.save && !ui.queue.paused, "{command}");
        assert_eq!(ui.queue.items[0].draft, "waiting");
    }
    model.complete(&mut ui, "answer").await;
    assert_eq!(ui.last_prompt, "waiting");
    ui.cancel();
}

#[tokio::test]
async fn a_dispatched_prompt_checkpoints_the_remaining_queue_only_once() -> Result<()> {
    let (root, mut ui, _) = testing::project()?;
    ui.restore_queue(vec![
        ("first".into(), Mode::Chat),
        ("later".into(), Mode::Chat),
    ]);
    ui.resume_queued();
    let log = ui.journal.as_ref().unwrap();
    let db = rusqlite::Connection::open(root.path().join("logs/sessions.sqlite3"))?;
    let size = || db.query_row("SELECT count(*) FROM events", [], |r| r.get::<_, usize>(0));
    let before = size()?;
    assert_eq!(
        log.load("latest")?.waiting,
        Some(vec![("later".into(), Mode::Chat)])
    );
    assert!(ui.sync_queue());
    assert_eq!(
        size()?,
        before,
        "duplicated the queue already committed by the prompt"
    );
    ui.cancel();
    Ok(())
}

#[tokio::test]
async fn remove_and_recall_clear_pause_and_checkpoint_the_empty_queue_the_same_way() -> Result<()> {
    for recall in [true, false] {
        let (_root, mut ui, _) = testing::project()?;
        ui.start("first", Mode::Chat);
        ui.restore_queue(vec![("waiting".into(), Mode::Chat)]);
        if recall {
            key(&mut ui, K::Up, Mod::ALT);
        } else {
            ui.commands.set_live("/queue remove 1");
            key(&mut ui, K::Enter, Mod::NONE);
        }
        assert!(!ui.queue.paused && ui.queue.items.is_empty());
        assert!(!*ui.queue.watch().borrow());
        assert!(ui.sync_queue());
        assert_eq!(
            ui.journal.as_ref().unwrap().load("latest")?.waiting,
            Some(vec![])
        );
        ui.cancel();
    }
    Ok(())
}

#[tokio::test]
async fn enter_during_a_stalled_review_returns_to_the_lead() -> Result<()> {
    let (_root, mut ui, mut model) = testing::project()?;
    ui.submit("/reviewed original");
    model.next(&mut ui).await.answer("draft");
    let mut reviewer = model.next(&mut ui).await;
    assert_eq!(reviewer.agent, "review");
    ui.edit = editor("new requirement");
    key(&mut ui, K::Enter, Mod::NONE);
    reviewer.cancelled().await;
    let lead = model.next(&mut ui).await;
    assert_eq!(lead.agent, "lead");
    assert_eq!(lead.users.last().unwrap(), "new requirement");
    assert_eq!(lead.answers, ["draft"]);
    assert!(ui.members["review"].done());
    assert!(!ui.members["review"].retryable());
    lead.answer("corrected");
    let next = model.next(&mut ui).await;
    assert_eq!(next.agent, "review");
    next.call(
        "stop",
        serde_json::json!({"status":"complete","reason":"checked"}),
    );
    model.finish(&mut ui, "corrected\ncomplete: checked").await;
    Ok(())
}

async fn saved_followup() -> Result<(tempfile::TempDir, Ui, String)> {
    let (root, mut ui, mut model) = testing::project()?;
    ui.submit("first");
    model.complete(&mut ui, "ok").await;
    ui.submit("/queue save on");
    ui.edit = editor("later");
    ui.queue_turn();
    ui.submit("/queue pause");
    ui.tick().await;
    let log = ui.journal.as_ref().unwrap();
    assert_eq!(
        log.load("latest")?.waiting,
        Some(vec![("later".into(), Mode::Chat)])
    );
    let id = log.id().unwrap().to_owned();
    Ok((root, ui, id))
}

#[tokio::test]
async fn a_removed_prompt_cannot_return_when_switching_sessions_in_the_same_key_batch() -> Result<()>
{
    for command in [
        "/restart",
        "/resume latest",
        "/new",
        "/clear",
        "/fork",
        "/quit",
    ] {
        let (_root, mut ui, id) = saved_followup().await?;
        ui.submit("/queue remove 1");
        // Buffered submissions run before the next tick.
        assert_eq!(ui.submit(command), command == "/quit");
        let saved = ui.journal.as_ref().unwrap().load(&id)?;
        assert_eq!(saved.waiting, Some(vec![]), "{command}");
        assert!(ui.queue.items.is_empty(), "{command}");
    }
    Ok(())
}

#[tokio::test]
async fn retrying_discard_after_a_busy_journal_actually_removes_saved_prompts() -> Result<()> {
    let (root, mut ui, id) = saved_followup().await?;
    let other = std::fs::File::open(root.path().join(format!("logs/{id}.lock")))?;
    other.try_lock()?;
    assert!(!ui.submit("/quit discard"));
    assert!(testing::shown(&ui).contains("session busy"));
    assert_eq!(ui.queue.items.len(), 1);
    let before = testing::shown(&ui);
    ui.tick().await;
    assert_eq!(testing::shown(&ui), before, "repeats warning on every tick");
    drop(other);
    assert!(ui.submit("/quit discard"));
    assert_eq!(ui.journal.as_ref().unwrap().load(&id)?.waiting, None);
    Ok(())
}

#[tokio::test]
async fn failed_queue_saves_are_retried_on_exit_without_losing_new_edits() -> Result<()> {
    let (root, mut ui, id) = saved_followup().await?;
    let other = std::fs::File::open(root.path().join(format!("logs/{id}.lock")))?;
    other.try_lock()?;
    ui.submit("/queue edit 1 revised");
    ui.tick().await;
    assert!(!ui.submit("/quit"), "exited without saving the edit");
    drop(other);
    assert!(ui.submit("/quit"));
    assert_eq!(
        ui.journal.as_ref().unwrap().load(&id)?.waiting,
        Some(vec![("revised".into(), Mode::Chat)])
    );
    Ok(())
}

#[tokio::test]
async fn a_permanently_unwritable_queue_still_allows_an_explicit_exit_after_warning() -> Result<()>
{
    let (root, mut ui, id) = saved_followup().await?;
    let other = std::fs::File::open(root.path().join(format!("logs/{id}.lock")))?;
    other.try_lock()?;
    assert!(!ui.submit("/quit discard"));
    let shown = testing::shown(&ui);
    assert!(
        shown.contains("/quit discard") && shown.contains("may return"),
        "{shown}"
    );
    assert!(ui.submit("/quit discard"));
    assert_eq!(
        ui.journal.as_ref().unwrap().load(&id)?.waiting,
        Some(vec![("later".into(), Mode::Chat)])
    );
    Ok(())
}
