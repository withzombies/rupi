use super::*;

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
    let mut ui = testing::ui_with_model();
    let d = tempfile::tempdir()?;
    ui.journal = Some(sessions::Journal::new(
        d.path().into(),
        ui.settings.workspace.root().into(),
    ));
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
    ui.restore(saved);
    assert!(ui.queue.paused && !ui.busy() && ui.queue.items.len() == 2);
    ui.submit("/queue resume");
    assert_eq!(ui.last_prompt, "!echo literal");
    assert!(ui.user_shell.is_none());
    finish(&mut ui, "ok");
    assert_eq!(ui.last_prompt, "/yolo");
    assert_eq!(ui.settings.access, Access::Ask);
    finish(&mut ui, "ok");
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
fn key(ui: &mut Ui, code: K, modifiers: Mod) {
    assert!(ui.key(KeyEvent::new(code, modifiers)).is_none());
}

fn finish(ui: &mut Ui, answer: &str) {
    // A synchronous fake completion keeps these tests off the network.
    ui.job.take().unwrap().abort();
    let mut session = ui.session.clone();
    session.messages.push(Message::User(ui.last_prompt.clone()));
    session.messages.push(Message::Assistant(Reply {
        text: answer.into(),
        ..Default::default()
    }));
    ui.update("lead".into(), Update::Finished(session, Ok(answer.into())));
}

#[tokio::test]
async fn tab_waits_for_the_whole_turn_and_keeps_later_drafts_separate() -> Result<()> {
    let mut ui = testing::ui_with_model();
    let dir = tempfile::tempdir()?;
    ui.journal = Some(sessions::Journal::new(
        dir.path().into(),
        ui.settings.workspace.root().into(),
    ));
    ui.submit("/vision on");
    ui.start("initial", Mode::Swarm);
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
    assert!(view::tests::render(&mut ui, 40, 6).contains("2 queued"));
    ui.edit = editor("still typing");
    ui.images.push(Image::new("image/jpeg", b"unsent")?);
    finish(&mut ui, "integrated");
    assert_eq!(ui.active, Mode::Chat);
    assert_eq!(ui.last_prompt, long);
    assert!(ui.commands.task.is_none());
    finish(&mut ui, "tested");
    assert_eq!(ui.last_prompt, "then document it");
    assert!(ui.commands.task.is_none());
    ui.commands.suggest = false;
    finish(&mut ui, "documented");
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
async fn queued_chat_takes_priority_and_leaves_persistent_mode_selected() {
    let mut ui = testing::ui_with_model();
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
    finish(&mut ui, "answer");
    assert_eq!(ui.active, Mode::Chat);
    assert_eq!(ui.last_prompt, "first");
    assert!(*ready.borrow());
    finish(&mut ui, "first response");
    assert_eq!(ui.active, Mode::Chat);
    assert_eq!(ui.last_prompt, "second");
    assert!(!*ready.borrow());
    finish(&mut ui, "second response");
    ui.submit("manual");
    assert_eq!(ui.active, Mode::Persistent);
    ui.cancel();
}

#[tokio::test]
async fn stop_pauses_until_explicit_resume_or_recall() {
    let mut ui = testing::ui_with_model();
    ui.mode = Mode::Goal;
    ui.start("initial", Mode::Goal);
    for text in ["first", "second"] {
        ui.edit = editor(text);
        key(&mut ui, K::Tab, Mod::NONE);
    }
    key(&mut ui, K::Esc, Mod::NONE);
    assert!(ui.queue.paused && !ui.busy());
    ui.edit = editor("draft");
    key(&mut ui, K::Up, Mod::ALT);
    assert_eq!(ui.edit.lines(), ["draft"]);
    assert_eq!(ui.queue.items.len(), 2);
    ui.edit = editor("");
    key(&mut ui, K::Up, Mod::ALT);
    assert_eq!(ui.edit.lines(), ["second"]);
    key(&mut ui, K::Down, Mod::ALT);
    assert_eq!(ui.last_prompt, "first");
    assert_eq!(ui.active, Mode::Goal);
    assert_eq!(ui.edit.lines(), ["second"]);
    assert!(ui.queue.items.is_empty() && ui.busy());
    ui.cancel();
}

#[tokio::test]
async fn automatic_start_preserves_history_navigation_and_its_unsent_draft() {
    let mut ui = testing::ui_with_model();
    ui.start("initial", Mode::Chat);
    ui.edit = editor("next");
    key(&mut ui, K::Tab, Mod::NONE);
    ui.edit = editor("unfinished");
    key(&mut ui, K::Up, Mod::NONE);
    assert_eq!(ui.edit.lines(), ["initial"]);
    finish(&mut ui, "done");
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
    let (answer, mut reply) = tokio::sync::oneshot::channel();
    ui.update(
        "lead".into(),
        Update::Input(Prompt {
            title: "Run this?".into(),
            options: vec!["Deny".into(), "Allow once".into()],
            permission: true,
            answer,
        }),
    );
    key(&mut ui, K::Tab, Mod::NONE);
    assert_eq!(ui.index, 1);
    key(&mut ui, K::BackTab, Mod::SHIFT);
    assert_eq!(ui.index, 0);
    assert_eq!(ui.settings.access, Access::Ask);
    assert!(reply.try_recv().is_err());
    assert!(ui.queue.items.is_empty());
    key(&mut ui, K::F(2), Mod::NONE);
    ui.edit = editor("after approval");
    key(&mut ui, K::Tab, Mod::NONE);
    assert!(ui.panel == Panel::Question);
    assert_eq!(ui.queue.items[0].draft, "after approval");
    assert!(reply.try_recv().is_err());
    key(&mut ui, K::Char('n'), Mod::NONE);
    assert_eq!(reply.try_recv().unwrap(), None);
    ui.cancel();
}

#[tokio::test]
async fn error_and_failed_launch_preserve_queue_and_images() -> Result<()> {
    let mut ui = testing::ui();
    ui.job = Some(tokio::spawn(std::future::pending()));
    ui.images.push(Image::new("image/png", b"example")?);
    key(&mut ui, K::Enter, Mod::NONE);
    assert_eq!(ui.images.len(), 1);
    key(&mut ui, K::Tab, Mod::NONE);
    ui.job.take().unwrap().abort();
    ui.update(
        "lead".into(),
        Update::Finished(Session::default(), Err(anyhow::anyhow!("failed"))),
    );
    assert!(ui.queue.paused);
    key(&mut ui, K::Down, Mod::ALT);
    assert!(ui.queue.paused && !ui.busy());
    key(&mut ui, K::Up, Mod::ALT);
    assert_eq!(ui.images.len(), 1);
    assert!(ui.queue.items.is_empty() && !ui.queue.paused);
    Ok(())
}

#[tokio::test]
async fn tab_keeps_panel_and_command_shortcuts_and_never_replays_commands() {
    let mut ui = testing::ui_with_model();
    ui.start("initial", Mode::Chat);
    ui.open(Panel::Agents);
    key(&mut ui, K::Tab, Mod::NONE);
    assert!(ui.panel == Panel::Board);
    ui.open(Panel::None);
    ui.commands.set_live("/sto");
    key(&mut ui, K::Tab, Mod::NONE);
    assert_eq!(ui.commands.live(), "/stop");
    assert!(ui.queue.items.is_empty());
    key(&mut ui, K::Esc, Mod::NONE);
    ui.edit = editor("/yolo");
    key(&mut ui, K::Tab, Mod::NONE);
    finish(&mut ui, "done");
    assert_eq!(ui.last_prompt, "/yolo");
    assert_eq!(ui.settings.access, Access::Ask);
    ui.cancel();
}

#[tokio::test]
async fn enter_and_tab_run_through_the_agent_and_journal_in_order() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut ui = testing::ui_with_model();
    ui.settings.workspace = Workspace::new(dir.path())?;
    let logs = tempfile::tempdir()?;
    ui.journal = Some(sessions::Journal::new(
        logs.path().into(),
        ui.settings.workspace.root().into(),
    ));
    let mut model = testing::script(&mut ui);
    tokio::time::timeout(Duration::from_secs(5), async {
        ui.submit("original");
        let first = model.next(&mut ui).await;
        assert_eq!(first.users, ["original"]);
        ui.edit = editor("correction");
        key(&mut ui, K::Enter, Mod::NONE);
        ui.edit = editor("later");
        key(&mut ui, K::Tab, Mod::NONE);
        first.answer("initial answer");
        let second = model.next(&mut ui).await;
        assert_eq!(second.users, ["original", "correction"]);
        second.answer("corrected");
        let third = model.next(&mut ui).await;
        assert_eq!(third.users, ["original", "correction", "later"]);
        third.answer("done");
        model.finish(&mut ui, "done").await;
    })
    .await?;
    let saved = ui.journal.as_ref().unwrap().load("latest")?;
    assert_eq!(saved.turns.len(), 2);
    assert_eq!(saved.turns[0].answer.as_deref(), Some("corrected"));
    assert_eq!(saved.turns[1].answer.as_deref(), Some("done"));
    Ok(())
}

#[tokio::test]
async fn recalled_prompts_remain_messages_even_when_they_look_like_commands() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let logs = tempfile::tempdir()?;
    for text in [
        "/yolo",
        "  /quit discard",
        "!echo hello",
        "!!echo hello",
        r"\!literal",
        r"\/literal",
    ] {
        let mut ui = testing::ui_with_model();
        ui.settings.workspace = Workspace::new(dir.path())?;
        ui.journal = Some(sessions::Journal::new(
            logs.path().into(),
            ui.settings.workspace.root().into(),
        ));
        ui.restore_queue(vec![(text.into(), Mode::Chat)]);
        key(&mut ui, K::Up, Mod::ALT);
        for source in ["queue", "unfinished prompt", "history"] {
            assert!(
                !ui.shell_draft(),
                "{source} turned {text} into a shell command"
            );
            let draft = ui
                .key(KeyEvent::new(K::Enter, Mod::NONE))
                .expect("expected editable prompt");
            assert!(!ui.submit(&draft), "{source} dispatched a quit command");
            assert_eq!(ui.settings.access, Access::Ask, "{source} changed access");
            assert!(ui.busy(), "{source} lost {text}");
            assert_eq!(ui.last_prompt, text);
            if source == "queue" {
                ui.cancel();
                ui.session_command("/restart", "")?;
            } else {
                finish(&mut ui, "ok");
                key(&mut ui, K::Up, Mod::NONE);
            }
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_recalled_message_can_be_edited_then_queued_again_without_changing_its_meaning() {
    let mut ui = testing::ui_with_model();
    ui.start("original", Mode::Chat);
    ui.restore_queue(vec![("!example".into(), Mode::Chat)]);
    key(&mut ui, K::Up, Mod::ALT);
    ui.edit.insert_str(" again");
    key(&mut ui, K::Tab, Mod::NONE);
    finish(&mut ui, "ok");
    assert_eq!(ui.last_prompt, "!example again");
    ui.cancel();
}

#[tokio::test]
async fn an_invalid_resume_cannot_release_any_paused_prompt() {
    let mut ui = testing::ui_with_model();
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
    finish(&mut ui, "answer");
    assert!(ui.queue.paused && !ui.busy());
    assert_eq!(ui.queue.items.len(), 2);
}

#[tokio::test]
async fn invalid_queue_commands_leave_running_followups_unchanged() {
    let mut ui = testing::ui_with_model();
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
    finish(&mut ui, "answer");
    assert_eq!(ui.last_prompt, "waiting");
    ui.cancel();
}

#[tokio::test]
async fn a_dispatched_prompt_checkpoints_the_remaining_queue_only_once() -> Result<()> {
    let logs = tempfile::tempdir()?;
    let mut ui = testing::ui_with_model();
    ui.journal = Some(sessions::Journal::new(
        logs.path().into(),
        ui.settings.workspace.root().into(),
    ));
    ui.restore_queue(vec![
        ("first".into(), Mode::Chat),
        ("later".into(), Mode::Chat),
    ]);
    ui.resume_queued();
    let log = ui.journal.as_ref().unwrap();
    let path = logs.path().join(format!("{}.jsonl", log.id().unwrap()));
    let size = std::fs::metadata(&path)?.len();
    assert_eq!(
        log.load("latest")?.waiting,
        Some(vec![("later".into(), Mode::Chat)])
    );
    assert!(ui.sync_queue());
    assert_eq!(
        std::fs::metadata(&path)?.len(),
        size,
        "duplicated the queue already committed by the prompt"
    );
    ui.cancel();
    Ok(())
}

#[tokio::test]
async fn remove_and_recall_clear_pause_and_checkpoint_the_empty_queue_the_same_way() -> Result<()> {
    for recall in [true, false] {
        let logs = tempfile::tempdir()?;
        let mut ui = testing::ui_with_model();
        ui.journal = Some(sessions::Journal::new(
            logs.path().into(),
            ui.settings.workspace.root().into(),
        ));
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
