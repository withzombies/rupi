use super::*;
use tokio::sync::oneshot;

#[test]
fn fuzzy_and_live() {
    assert_eq!(matches("/persistnt", false)[0].0, "/persistent");
    assert_eq!(matches("/yol", true)[0].0, "/yolo");
    assert!(matches("/persistent", true).is_empty());
    assert!(matches("/tmp/image.png", false).is_empty());
    assert!(matches("/plan do something", false).is_empty());
}

#[tokio::test]
async fn a_live_mode_draft_waits_for_manual_submission_after_the_queue_drains() -> Result<()> {
    let (_root, mut ui, mut model) = testing::project()?;
    ui.submit("initial");
    ui.edit = editor("plain follow-up");
    testing::key(&mut ui, K::Tab, Mod::NONE);
    let text = "/persistent compare designs";
    for c in text.chars() {
        testing::key(&mut ui, K::Char(c), Mod::NONE);
    }
    for code in [K::Tab, K::Enter] {
        testing::key(&mut ui, code, Mod::NONE);
        let frame = testing::render(&mut ui, 64, 6);
        assert!(
            frame.contains("when idle") && frame.contains(text),
            "{frame}"
        );
        assert_eq!(ui.commands.live(), text);
        assert_eq!(ui.queue.items.len(), 1);
        assert!(ui.queue.steering.is_empty());
    }
    model.complete(&mut ui, "first").await;
    assert_eq!(ui.last_prompt, "plain follow-up");
    assert_eq!(ui.commands.live(), text);
    model.complete(&mut ui, "done").await;
    assert!(!ui.busy() && ui.commands.live().is_empty());
    assert_eq!(ui.edit.lines(), [text]);
    let command = ui.key(KeyEvent::new(K::Enter, Mod::NONE)).unwrap();
    ui.submit(&command);
    assert_eq!(ui.mode(), Mode::Persistent);
    assert_eq!(ui.default_mode, Mode::Chat);
    assert_eq!(ui.last_prompt, "compare designs");
    ui.cancel();
    Ok(())
}

#[tokio::test]
async fn a_mode_command_can_finish_typing_after_the_running_answer_ends() -> Result<()> {
    let (_root, mut ui, mut model) = testing::project()?;
    ui.submit("initial");
    ui.paste_text("/per");
    model.complete(&mut ui, "done").await;
    ui.paste_text("sistent check edge cases");
    let command = ui.key(KeyEvent::new(K::Enter, Mod::NONE)).unwrap();
    ui.submit(&command);
    assert_eq!(ui.mode(), Mode::Persistent);
    assert_eq!(ui.last_prompt, "check edge cases");
    ui.cancel();
    Ok(())
}

#[tokio::test]
async fn stopping_a_turn_keeps_a_live_mode_draft_for_manual_submission() {
    let mut ui = testing::ui_with_model();
    testing::mark_busy(&mut ui, Mode::Goal);
    ui.paste_text("/swarm check the result");
    testing::key(&mut ui, K::Char('c'), Mod::CONTROL);
    assert!(!ui.busy() && ui.commands.live().is_empty());
    assert_eq!(ui.edit.lines(), ["/swarm check the result"]);
    assert!(ui.queue.items.is_empty());
}

#[tokio::test]
async fn a_live_mode_draft_cannot_expand_an_earlier_drafts_paste() -> Result<()> {
    let (_root, mut ui, mut model) = testing::project()?;
    let marker = ui.pastes.fold("old content".repeat(140));
    ui.submit("initial");
    ui.paste_text(&format!("/plan {marker}"));
    model.complete(&mut ui, "done").await;
    let command = ui.key(KeyEvent::new(K::Enter, Mod::NONE)).unwrap();
    ui.submit(&command);
    assert_eq!(ui.mode(), Mode::Plan);
    assert_eq!(ui.last_prompt, marker);
    ui.cancel();
    Ok(())
}

#[tokio::test]
async fn live_mode_drafts_preserve_the_board_shortcut_and_existing_editor() -> Result<()> {
    let (_root, mut ui, mut model) = testing::project()?;
    ui.submit("initial");
    ui.paste_text("/swarm board");
    testing::key(&mut ui, K::Enter, Mod::NONE);
    assert!(ui.panel == Panel::Board);
    ui.edit = editor("keep my own draft");
    ui.paste_text("/goal follow-up");
    testing::key(&mut ui, K::Enter, Mod::NONE);
    model.complete(&mut ui, "done").await;
    assert_eq!(ui.commands.live(), "/goal follow-up");
    assert!(testing::render(&mut ui, 80, 12).contains("draft"));
    testing::key(&mut ui, K::Esc, Mod::NONE);
    assert!(ui.commands.live().is_empty());
    assert_eq!(ui.edit.lines(), ["keep my own draft"]);
    Ok(())
}

#[tokio::test]
async fn retry_targets_one_live_inference_and_ignores_stale_handles() {
    let mut ui = testing::ui();
    testing::mark_busy(&mut ui, Mode::Chat);
    let now = tokio::time::Instant::now();
    let (lead, mut lead_rx) = oneshot::channel();
    let (peer, mut peer_rx) = oneshot::channel();
    ui.update("lead".into(), Update::Inference(now, lead));
    ui.update("peer".into(), Update::Inference(now, peer));
    ui.live_submit("/retry");
    assert!(ui.hint.contains("lead peer"));
    assert!(peer_rx.try_recv().is_err() && lead_rx.try_recv().is_err());
    ui.live_submit("/retry peer");
    assert!(peer_rx.try_recv().is_ok());
    ui.live_submit("/retry peer");
    assert!(ui.hint.contains("No model request"));
    lead_rx.close();
    ui.live_submit("/retry lead");
    assert!(ui.hint.contains("finished"));
    let (fresh, mut fresh_rx) = oneshot::channel();
    ui.update("lead".into(), Update::Inference(now, fresh));
    assert!(fresh_rx.try_recv().is_err());
    ui.live_submit("/retry");
    assert!(fresh_rx.try_recv().is_ok());
    ui.cancel();
}

#[test]
fn copy_buffer_excludes_discarded_text_but_keeps_the_previous_step() {
    let mut ui = testing::ui();
    let start = || Update::Inference(tokio::time::Instant::now(), oneshot::channel().0);
    ui.update("lead".into(), start());
    ui.update("lead".into(), Update::text("Verified ✓\n".into(), false));
    ui.update("lead".into(), Update::usage(Some(2), 12));
    ui.update("lead".into(), start());
    ui.update("lead".into(), Update::text("unfinished".into(), false));
    ui.update("lead".into(), start());
    ui.update("lead".into(), Update::text("done".into(), false));
    assert_eq!(ui.partial_answer, "Verified ✓\ndone");
}

#[tokio::test]
async fn stop_discards_updates_queued_between_a_draw_and_the_stop_key() {
    let mut ui = testing::ui();
    let tx = testing::mark_busy(&mut ui, Mode::Chat);
    ui.last_answer = "previous".into();
    // Inference can complete while the terminal is waiting for keyboard
    // input. The journal will have marked this turn interrupted on stop.
    tx.send(("lead".into(), Update::text("late text".into(), false)))
        .unwrap();
    tx.send((
        "lead".into(),
        Update::Finished(Session::default(), Ok("late answer".into())),
    ))
    .unwrap();
    ui.live_submit("/stop");
    ui.tick().await;
    assert!(tx.is_closed() && !ui.busy());
    assert_eq!(ui.last_answer, "previous");
    assert!(ui.partial_answer.is_empty());
}

#[tokio::test]
async fn saved_board_ignores_reused_names_in_later_turns() {
    let mut ui = testing::ui_with_model();
    ui.start("first team", Mode::Swarm);
    ui.update("dev".into(), Update::Start("implement".into()));
    ui.update(
        "dev".into(),
        Update::Post(
            Post {
                from: "dev".into(),
                to: Some("lead".into()),
                message: "build passed".into(),
            },
            PostKind::Update,
        ),
    );
    ui.open(Panel::Board);
    ui.board_key(K::Char('o'));
    assert!(ui.panel == Panel::Agents);
    assert_eq!(ui.members.keys().nth(ui.index).unwrap(), "dev");
    ui.cancel();

    ui.start("unrelated task", Mode::Chat);
    ui.update("dev".into(), Update::Start("different assignment".into()));
    ui.open(Panel::Board);
    let text = testing::render(&mut ui, 40, 22);
    assert!(
        text.contains("build passed") && !text.contains("dev  working"),
        "{text}"
    );
    ui.board_key(K::Char('o'));
    assert!(ui.panel == Panel::Board);
    assert!(testing::render(&mut ui, 40, 22).contains("build passed"));
    for key in [K::Char('1'), K::Down, K::Enter] {
        ui.board_key(key);
    }
    assert!(ui.panel == Panel::Board);
    let text = testing::render(&mut ui, 40, 22);
    assert!(
        text.contains("dev → lead") && text.contains("build passed"),
        "{text}"
    );
    ui.cancel();

    ui.start("new team", Mode::Swarm);
    ui.update("dev".into(), Update::Start("new assignment".into()));
    ui.open(Panel::Board);
    let text = testing::render(&mut ui, 40, 22);
    assert!(
        text.contains("Waiting for posts") && !text.contains("build passed"),
        "{text}"
    );
    ui.cancel();
}

#[tokio::test]
async fn live_model_controls_keep_the_swarm_and_cap_the_request_size() {
    let mut ui = testing::ui_with_model();
    ui.start("work together", Mode::Swarm);
    let job = ui.run.as_ref().unwrap().task.id();
    for command in ["/effort", "/tokens", "/limits"] {
        ui.commands.set_live(command);
        assert!(
            ui.entries().iter().any(|(name, _)| *name == command),
            "missing {command}"
        );
    }
    ui.commands.set_live("");
    ui.live_submit("/effort none");
    ui.live_submit("/tokens 8192");
    ui.live_submit("/limits");
    assert!(ui.hint.contains("3072"), "{}", ui.hint);
    assert_eq!(
        ui.choice.as_ref().unwrap().endpoint.effort,
        Some(Effort::None)
    );
    ui.live_submit("/effort bad");
    ui.live_submit("/tokens 0");
    let endpoint = &ui.list.models[0].endpoint;
    assert_eq!(endpoint.max_tokens, 3072);
    assert_eq!(endpoint.effort, Some(Effort::None));
    assert_eq!(endpoint.max_concurrency(), Some(2));
    let active = ui.run.as_ref().unwrap().model.borrow().clone();
    assert_eq!(active.endpoint.max_tokens, 3072);
    assert_eq!(active.endpoint.effort, Some(Effort::None));
    assert_eq!(job, ui.run.as_ref().unwrap().task.id());
    ui.live_submit("/effort auto");
    assert!(ui.choice.as_ref().unwrap().endpoint.effort.is_none());
    assert!(ui.list.models[0].endpoint.effort.is_none());
    assert!(
        ui.run
            .as_ref()
            .unwrap()
            .model
            .borrow()
            .endpoint
            .effort
            .is_none()
    );
    assert!(ui.hint.contains("auto"));
    ui.cancel();
    ui.submit("/effort default");
    assert_eq!(ui.list.models[0].endpoint.effort, Some(Effort::Default));
}

#[tokio::test]
async fn live_bash_controls_target_one_worker_and_keep_the_others_running() {
    use serde_json::json;
    struct TwoBuilds;
    #[async_trait::async_trait]
    impl Model for TwoBuilds {
        async fn complete(&self, request: Request<'_>) -> Result<Reply> {
            let reports: Vec<_> = request
                .messages
                .iter()
                .filter_map(|message| match message {
                    Message::Results(results) => Some(results[0].content.as_str()),
                    Message::User(text) => text.strip_prefix("[Worker reports]"),
                    _ => None,
                })
                .collect();
            if !reports.is_empty() {
                return Ok(Reply {
                    text: reports.join("\n"),
                    ..Default::default()
                });
            }
            let (name, args) = if request.agent == "lead" {
                (
                    "subagent",
                    json!({"tasks":[{"name":"a","task":"first"},{"name":"b","task":"second"}]}),
                )
            } else {
                (
                    "bash",
                    json!({"command":"echo linking; sleep 30", "timeout": 20}),
                )
            };
            Ok(Reply {
                calls: vec![Call {
                    name: name.into(),
                    id: "call".into(),
                    args,
                }],
                ..Default::default()
            })
        }
    }

    let mut ui = testing::ui();
    let tmp = tempfile::tempdir().unwrap();
    ui.settings.workspace = Workspace::new(tmp.path()).unwrap();
    let (tx, mut rx) = bridge::channel();
    let mut agent = Agent::new(Arc::new(TwoBuilds), ui.settings.workspace.clone());
    agent.access = Access::All;
    agent.observer = Arc::new(Bridge(tx, sessions::Recorder::new(tmp.path(), None)));
    let job = tokio::spawn(async move {
        agent
            .run(&mut Session::default(), "build", Mode::Chat)
            .await
    });
    testing::mark_busy(&mut ui, Mode::Chat);
    tokio::time::timeout(Duration::from_secs(6), async {
        while ui.shells().count() < 2 {
            let (who, update) = rx.recv().await.unwrap();
            ui.update(who, update);
        }
        while !ui.shells().all(|(_, c)| c.recent().contains("linking")) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let screen = testing::render(&mut ui, 40, 5);
    assert!(
        screen.contains("linking") && screen.contains("left"),
        "{screen}"
    );
    ui.open(Panel::Agents);
    testing::key(&mut ui, K::Down, Mod::NONE);
    testing::key(&mut ui, K::Char('x'), Mod::CONTROL);
    let copied = testing::copied(&mut ui);
    assert!(copied.lines().any(|line| line == "linking"), "{copied}");
    assert!(!copied.contains("/timeout"));
    testing::key(&mut ui, K::Esc, Mod::NONE);
    ui.live_submit("/kill");
    assert!(ui.hint.contains("name"));
    assert_eq!(ui.shells().count(), 2);
    ui.live_submit("/timeout 50");
    assert_eq!(ui.settings.workspace.bash_limits(), (50, 50));
    ui.live_submit("/timeout b 200");
    assert!(
        ui.members["b"]
            .shell
            .as_ref()
            .unwrap()
            .remaining()
            .as_secs()
            > 190
    );
    let a = ui.members["a"].shell.clone().unwrap();
    assert!(a.remaining().as_secs() < 21);
    ui.live_submit("/kill a");
    assert!(!a.active());
    assert!(a.set_remaining(60).is_err());
    assert_eq!(ui.shells().count(), 1);
    ui.live_submit("/timeout b 1");
    let report = tokio::time::timeout(Duration::from_secs(5), job)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(
        report.contains("stopped by user") && report.contains("timed out"),
        "{report}"
    );
    assert_eq!(ui.shells().count(), 0);
    ui.live_submit("/timeout default");
    assert_eq!(ui.settings.workspace.bash_limits(), (0, 86_400));
    ui.cancel();
}

#[tokio::test]
async fn kill_before_background_task_first_poll() -> Result<()> {
    let mut ui = testing::ui_with_model();
    let dir = tempfile::tempdir()?;
    ui.settings.workspace = Workspace::new(dir.path())?;
    ui.adjust_bash("/bg", "touch unwanted")?;
    assert!(testing::render(&mut ui, 80, 6).contains("1 bg · /jobs"));
    ui.adjust_bash("/kill", "#1")?;
    testing::wait_for_jobs(&ui).await?;
    assert!(!testing::render(&mut ui, 80, 6).contains("1 bg"));
    assert!(!dir.path().join("unwanted").exists());
    assert!(ui.session.jobs.status("#1")?.contains("stopped"));
    assert_eq!(ui.session.jobs.notifications().len(), 1);
    Ok(())
}

#[test]
fn queue_edits_from_the_main_editor_keep_folded_pastes() {
    let mut ui = testing::ui_with_model();
    ui.restore_queue(vec![("old".into(), Mode::Chat)]);
    ui.edit = editor("/queue edit 1 ");
    let text = "long new prompt".repeat(200);
    ui.paste_text(&text);
    let command = ui.key(KeyEvent::new(K::Enter, Mod::NONE)).unwrap();
    ui.submit(&command);
    assert!(ui.queue.paused);
    assert_eq!(ui.saved_queue().unwrap(), [(text, Mode::Chat)]);
}

#[tokio::test]
async fn live_commands_cannot_expand_markers_owned_by_the_main_draft() -> Result<()> {
    let mut ui = testing::ui_with_model();
    let root = tempfile::tempdir()?;
    ui.settings.workspace = Workspace::new(root.path())?;
    ui.start("initial", Mode::Chat);
    ui.edit = editor("later");
    ui.queue_turn();
    let draft = "draft-only".repeat(120);
    ui.paste_text(&draft);
    let marker = ui.edit.lines()[0].clone();
    ui.live_submit(&format!("/queue edit 1 {marker}"));
    assert_eq!(ui.pastes.expand(&ui.queue.items[0].draft), marker);
    ui.live_submit(&format!("/bg printf '%s' '{marker}'"));
    testing::wait_for_jobs(&ui).await?;
    assert!(ui.session.jobs.status("#1")?.contains(&marker));
    assert_eq!(ui.pastes.expand(&ui.edit.lines().join("\n")), draft);
    ui.cancel();
    Ok(())
}

#[tokio::test]
async fn permissions_and_thinking_use_the_same_syntax_idle_and_during_work() {
    for live in [false, true] {
        let mut ui = testing::ui();
        if live {
            testing::mark_busy(&mut ui, Mode::Chat);
        }
        let enter = |u: &mut Ui, text: &str| {
            if live {
                u.commands.set_live(text);
                testing::key(u, K::Enter, Mod::NONE);
            } else {
                assert!(!u.submit(text));
            }
        };
        for bad in [
            "/yolo typo",
            "/auto nope",
            "/read extra",
            "/access all typo",
        ] {
            enter(&mut ui, bad);
            assert_eq!(ui.settings.access, Access::Ask, "{bad}, live={live}");
        }
        for (text, expected) in [
            ("/access   auto ", Access::Write),
            ("/read", Access::Read),
            ("/access ASK", Access::Ask),
            ("/yolo", Access::All),
            ("/access write", Access::Write),
        ] {
            enter(&mut ui, text);
            assert_eq!(ui.settings.access, expected, "{text}, live={live}");
        }
        for (command, expected) in [
            ("/thinking on", true),
            ("/thinking on", true),
            ("/thinking off", false),
            ("/thinking", true),
            ("/thinking typo", true),
        ] {
            enter(&mut ui, command);
            assert_eq!(ui.thinking, expected, "{command}, live={live}");
        }
        assert_eq!(ui.busy(), live);
    }
}

#[test]
fn malformed_settings_and_session_commands_cannot_discard_state_or_enable_features() {
    let mut ui = testing::ui();
    ui.last_answer = "important".into();
    for command in [
        "/clear no",
        "/new session",
        "/quit later",
        "/exit now",
        "/suggest yes",
    ] {
        assert!(!ui.submit(command), "{command}");
        assert_eq!(ui.last_answer, "important", "{command}");
        assert!(!ui.commands.suggest, "{command}");
    }
}

#[tokio::test]
async fn shift_tab_respects_the_running_mode_and_never_unlocks_a_plan() {
    let mut ui = testing::ui();
    let cycle = |u: &mut Ui| testing::key(u, K::BackTab, Mod::SHIFT);
    for (mode, access) in [
        (Mode::Chat, Access::Write),
        (Mode::Chat, Access::All),
        (Mode::Plan, Access::Ask),
        (Mode::Chat, Access::Ask),
    ] {
        cycle(&mut ui);
        assert_eq!((ui.mode(), ui.settings.access), (mode, access));
    }
    testing::mark_busy(&mut ui, Mode::Swarm);
    let rx = ui.run.as_ref().unwrap().access.subscribe();
    for access in [Access::Write, Access::All, Access::Read, Access::Ask] {
        cycle(&mut ui);
        assert_eq!((ui.mode(), *rx.borrow()), (Mode::Swarm, access));
    }
    ui.cancel();
    testing::mark_busy(&mut ui, Mode::Plan);
    cycle(&mut ui);
    ui.live_submit("/access yolo");
    assert_eq!((ui.mode(), ui.settings.access), (Mode::Plan, Access::Ask));
}

#[tokio::test]
async fn shell_commands_list_control_and_search_the_same_job_in_idle_and_live_editors() -> Result<()>
{
    let (_root, mut u, _provider) = testing::project()?;
    u.submit("/jobs");
    assert!(u.panel == Panel::Jobs);
    u.open(Panel::None);
    u.submit("/logs on");
    u.submit("/logs");
    assert_eq!(u.hint, "No retained logs yet");
    u.submit("/bg printf '0123456789'");
    assert!(u.hint.contains("#1"));
    u.submit("/timeout #1 30");
    assert_eq!(u.hint, "#1 · 30s left");
    testing::wait_for_jobs(&u).await?;
    testing::mark_busy(&mut u, Mode::Chat);
    u.live_submit("/jobs #1");
    assert!(u.hint.contains("exit 0"));
    u.live_submit("/logs #1   567");
    assert!(u.hint.contains("0123456789"), "{}", u.hint);
    u.live_submit("/logs #1 offset 5");
    assert!(u.hint.ends_with("56789") && !u.hint.contains("01234"));
    u.live_submit("/logs #1 offset nope");
    assert!(u.hint.contains("offset"), "{}", u.hint);
    u.live_submit("/timeout #1 50 extra");
    assert!(u.hint.contains("/timeout"));
    u.live_submit("/logs off");
    assert!(!u.session.jobs.logging());
    u.live_submit("/logs #1");
    assert!(u.hint.contains("retention off"));
    u.cancel();
    Ok(())
}

#[tokio::test]
async fn idle_command_errors_explain_the_problem_without_starting_a_turn() -> Result<()> {
    let (_root, mut ui, _model) = testing::project()?;
    for (cmd, expected) in [
        ("/changes", "No completed turn"),
        ("/review important changes", "No completed turn"),
        ("/fork invalid", "Use /fork"),
        ("/suggest invalid", "Use /suggest"),
        ("/unknown", "Unknown command"),
    ] {
        ui.pending.clear();
        assert!(!ui.submit(cmd));
        assert!(!ui.busy() && ui.session.messages.is_empty());
        assert!(
            ui.pending
                .iter()
                .any(|line| line.to_string().contains(expected)),
            "{cmd}"
        );
    }
    ui.changes = "added one file".into();
    ui.submit("/changes");
    assert!(
        ui.pending
            .iter()
            .any(|line| line.to_string() == "added one file")
    );
    ui.pending.clear();
    assert!(!ui.submit("    "));
    assert!(ui.pending.is_empty() && !ui.busy());
    Ok(())
}

#[tokio::test]
async fn failed_command_arguments_remain_editable_without_replacing_another_draft() -> Result<()> {
    let (_root, mut ui, _model) = testing::project()?;
    let key = KeyEvent::new(K::Enter, Mod::NONE);
    for command in ["/fork invalid", "/resume absent", "/sandbox add ../missing"] {
        ui.edit = editor(command);
        let submitted = ui.key(key).expect("command");
        assert!(!ui.submit(&submitted));
        assert_eq!(ui.edit.lines(), [command]);
        assert!(!ui.busy() && ui.session.messages.is_empty());
    }
    ui.edit = editor("unfinished work");
    assert!(!ui.submit("/resume missing"));
    assert_eq!(ui.edit.lines(), ["unfinished work"]);
    Ok(())
}

#[tokio::test]
async fn the_worker_timer_is_optional_visible_and_removable_without_cancelling() -> Result<()> {
    let (_root, mut ui, _script) = testing::project()?;
    testing::mark_busy(&mut ui, Mode::Goal);
    let (control, _run) = ui.settings.workspace.prepare_bash("never launched")?;
    ui.update("final-review".into(), Update::Shell(control.clone()));
    let frame = testing::render(&mut ui, 84, 6);
    assert!(
        frame.contains("no timeout") && frame.contains("final-review"),
        "{frame}"
    );
    ui.live_submit("/timeout");
    assert!(ui.hint.contains("New commands · no timeout"), "{}", ui.hint);
    assert!(ui.hint.contains("final-review no timeout"));
    ui.live_submit("/timeout final-review 3600");
    assert!(control.remaining_seconds() > 3500);
    ui.open(Panel::Agents);
    let timed = testing::render(&mut ui, 120, 20);
    assert!(
        timed.contains("s left") && timed.contains("/kill final-review"),
        "{timed}"
    );
    ui.live_submit("/timeout final-review off");
    let unbounded = testing::render(&mut ui, 120, 20);
    assert!(
        unbounded.contains("no timeout") && !unbounded.contains("s left"),
        "{unbounded}"
    );
    assert!(control.active());
    ui.live_submit("/kill final-review");
    assert!(!control.active());
    ui.cancel();
    Ok(())
}

#[tokio::test]
async fn background_timer_changes_are_independent_of_the_default_for_future_shells() -> Result<()> {
    let (_root, mut ui, _) = testing::project()?;
    ui.submit("/bg echo queued");
    assert!(ui.session.jobs.status("#1")?.contains("no timeout"));
    ui.submit("/timeout 15");
    assert!(ui.session.jobs.status("#1")?.contains("no timeout"));
    ui.submit("/bg echo next");
    assert!(ui.session.jobs.status("#2")?.contains("15s left"));
    ui.submit("/timeout #1 7200");
    assert!(ui.session.jobs.status("#1")?.contains("7200s left"));
    ui.submit("/timeout #1 off");
    assert!(ui.session.jobs.status("#1")?.contains("no timeout"));
    ui.submit("/timeout default");
    assert!(ui.hint.contains("no timeout"));
    assert!(ui.session.jobs.status("#2")?.contains("15s left"));
    for id in ["#1", "#2"] {
        ui.session.jobs.stop(id)?;
    }
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_bad_timer_argument_changes_neither_the_default_nor_a_running_command() -> Result<()> {
    let (_root, mut ui, _) = testing::project()?;
    ui.submit("/timeout 3600");
    ui.submit("/bg touch unexpected");
    let control = ui.session.jobs.control("#1")?;
    for (command, reason) in [
        ("/timeout on", "Use /timeout"),
        ("/timeout 0", "expected"),
        ("/timeout 86401", "expected"),
        ("/timeout #1 forever", "Use /timeout"),
        ("/timeout #1 0", "expected"),
        ("/timeout #1 86401", "expected"),
        ("/timeout other off", "No running"),
    ] {
        ui.submit(command);
        assert!(ui.hint.contains(reason), "{command} · {}", ui.hint);
        assert_eq!(ui.settings.workspace.bash_limits(), (3600, 3600));
        assert_eq!(control.remaining_seconds(), 3600);
    }
    ui.submit("/timeout off");
    assert!(ui.hint.contains("no timeout"));
    assert_eq!(control.remaining_seconds(), 3600);
    ui.submit("/kill #1");
    assert!(!control.active());
    Ok(())
}

#[tokio::test]
async fn a_message_typed_during_a_run_is_never_lost_to_the_command_line() -> Result<()> {
    let (_root, mut ui, mut model) = testing::project()?;
    ui.submit("work");
    let request = model.next(&mut ui).await;
    let enter = |ui: &mut Ui, text: &str| {
        for c in text.chars() {
            testing::key(ui, K::Char(c), Mod::NONE);
        }
        testing::key(ui, K::Enter, Mod::NONE);
    };
    enter(&mut ui, "/nope keep this");
    assert_eq!(ui.commands.live(), "/nope keep this");
    let frame = testing::render(&mut ui, 80, 6);
    assert!(
        frame.contains("/nope keep this") && frame.contains("Unknown"),
        "{frame}"
    );
    testing::key(&mut ui, K::Esc, Mod::NONE);
    let message = "/Users/me/x.rs still fails";
    enter(&mut ui, message);
    assert!(ui.commands.live().is_empty());
    request.answer("partial");
    let next = model.next(&mut ui).await;
    assert!(next.users.iter().any(|s| s == message), "{:?}", next.users);
    ui.cancel();
    Ok(())
}
