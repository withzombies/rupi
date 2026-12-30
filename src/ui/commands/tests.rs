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
async fn retry_targets_one_live_inference_and_ignores_stale_handles() {
    let mut ui = testing::ui();
    ui.job = Some(tokio::spawn(std::future::pending()));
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
    ui.update("lead".into(), Update::Text("Verified ✓\n".into(), false));
    ui.update("lead".into(), Update::Usage(Some(2), 12));
    ui.update("lead".into(), start());
    ui.update("lead".into(), Update::Text("unfinished".into(), false));
    ui.update("lead".into(), start());
    ui.update("lead".into(), Update::Text("done".into(), false));
    assert_eq!(ui.partial_answer, "Verified ✓\ndone");
}

#[tokio::test]
async fn stop_discards_updates_queued_between_a_draw_and_the_stop_key() {
    let mut ui = testing::ui();
    let (tx, rx) = mpsc::unbounded_channel();
    ui.rx = rx;
    ui.job = Some(tokio::spawn(std::future::pending()));
    ui.last_answer = "previous".into();
    // Inference can complete while the terminal is waiting for keyboard
    // input. The journal will have marked this turn interrupted on stop.
    tx.send(("lead".into(), Update::Text("late text".into(), false)))
        .unwrap();
    tx.send((
        "lead".into(),
        Update::Finished(
            Purpose::Prompt(Mode::Chat),
            Session::default(),
            Ok("late answer".into()),
        ),
    ))
    .unwrap();
    ui.live_submit("/stop");
    while let Ok((who, update)) = ui.rx.try_recv() {
        ui.update(who, update);
    }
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
        Update::Post(Post {
            from: "dev".into(),
            to: Some("lead".into()),
            message: "build passed".into(),
        }),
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
        text.contains("·  dev") && text.contains("build passed"),
        "{text}"
    );
    ui.cancel();

    ui.start("new team", Mode::Swarm);
    ui.update("dev".into(), Update::Start("new assignment".into()));
    ui.open(Panel::Board);
    let text = testing::render(&mut ui, 40, 22);
    assert!(
        text.contains("dev  working") && !text.contains("build passed"),
        "{text}"
    );
    ui.cancel();
}

#[tokio::test]
async fn live_model_controls_keep_the_swarm_and_cap_the_request_size() {
    let mut ui = testing::ui_with_model();
    ui.start("work together", Mode::Swarm);
    let job = ui.job.as_ref().unwrap().id();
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
    let active = ui.commands.model.as_ref().unwrap().borrow().clone();
    assert_eq!(active.endpoint.max_tokens, 3072);
    assert_eq!(active.endpoint.effort, Some(Effort::None));
    assert_eq!(job, ui.job.as_ref().unwrap().id());
    ui.live_submit("/effort auto");
    assert!(ui.choice.as_ref().unwrap().endpoint.effort.is_none());
    assert!(ui.list.models[0].endpoint.effort.is_none());
    assert!(
        ui.commands
            .model
            .as_ref()
            .unwrap()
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
            if let Some(Message::Results(results)) = request.messages.last() {
                return Ok(Reply {
                    text: results[0].content.clone(),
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
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut agent = Agent::new(Arc::new(TwoBuilds), ui.settings.workspace.clone());
    agent.access = Access::All;
    agent.observer = Arc::new(Bridge(tx, tmp.path().to_owned(), Default::default()));
    let job = tokio::spawn(async move {
        agent
            .run(&mut Session::default(), "build", Mode::Chat)
            .await
    });
    ui.job = Some(tokio::spawn(std::future::pending()));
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
    assert_eq!(ui.settings.workspace.bash_limits(), (120, 600));
    ui.cancel();
}

#[tokio::test]
async fn kill_before_background_task_first_poll() -> Result<()> {
    let mut ui = testing::ui_with_model();
    let dir = tempfile::tempdir()?;
    ui.settings.workspace = Workspace::new(dir.path())?;
    ui.adjust_bash("/bg", "touch unwanted")?;
    ui.adjust_bash("/kill", "#1")?;
    testing::wait_for_jobs(&ui).await?;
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
