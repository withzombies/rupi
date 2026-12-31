use super::*;

#[tokio::test]
async fn admitted_steering_survives_an_abrupt_close() -> Result<()> {
    let (root, mut ui, mut model) = testing::project()?;
    ui.submit("/queue save on");
    ui.submit("check the plan");
    let first = model.next(&mut ui).await;
    ui.steer_turn("preserve API_ALPHA");
    first.answer("draft");
    let mut second = model.next(&mut ui).await;
    assert!(second.users.iter().any(|s| s.contains("API_ALPHA")));
    ui.tick().await;
    let workspace = ui.settings.workspace.root().to_path_buf();
    let id = ui.journal.as_ref().unwrap().id().unwrap().to_owned();
    drop(ui);
    second.cancelled().await;
    let journal = sessions::Journal::new(root.path().join("logs"), workspace);
    let loaded = journal.load_for_resume(&id)?;
    let turn = loaded.turns.last().unwrap();
    assert!(
        turn.steering.iter().any(|s| s.contains("API_ALPHA")),
        "delivered correction missing, queue = {:?}",
        loaded.waiting
    );
    Ok(())
}

#[tokio::test]
async fn no_log_preserves_completed_work_in_memory_on_error() -> Result<()> {
    let (_root, mut ui, mut model) = testing::project()?;
    ui.journal = None;
    ui.settings.access = Access::Write;
    ui.submit("create marker");
    model.next(&mut ui).await.call(
        "write",
        serde_json::json!({"path":"marker","content":"created"}),
    );
    let next = model.next(&mut ui).await;
    assert!(!next.results[0].error);
    next.fail("provider offline");
    model.failed(&mut ui, "provider offline").await;
    assert!(ui.settings.workspace.root().join("marker").exists());
    ui.submit("continue");
    let retry = model.next(&mut ui).await;
    assert!(
        retry.users.iter().any(|s| s.contains("create marker")),
        "input {:?}, answers {:?}, tools {:?}",
        retry.users,
        retry.answers,
        retry.results
    );
    Ok(())
}

#[test]
fn sent_reasoning_is_counted_by_openai_context_meter() {
    let mut ui = testing::ui_with_model();
    ui.session.messages.push(Message::Assistant(Reply {
        text: "small".into(),
        ..Default::default()
    }));
    ui.recount();
    let before = ui.context.tokens();
    let Message::Assistant(reply) = &mut ui.session.messages[0] else {
        unreachable!()
    };
    reply.reasoning = "x".repeat(64 * 1024);
    ui.recount();
    let after = ui.context.tokens();
    assert!(after > before, "before {before}, after {after}");
}

/// Run manually. Timings are diagnostic, never CI thresholds.
#[tokio::test]
#[ignore = "local history, journal and workspace measurements"]
async fn profile_local_turn_costs() -> Result<()> {
    let (_tmp, mut ui, _model) = testing::project()?;
    let root = ui.settings.workspace.root().to_owned();
    for i in 0..256 {
        std::fs::write(root.join(format!("source-{i}")), "line\n".repeat(8192))?;
    }
    let start = std::time::Instant::now();
    let snapshot = crate::changes::Snapshot::capture(&root);
    let baseline = start.elapsed();
    let _ = snapshot.compare(&root);
    let scan = start.elapsed();
    ui.log_start(sessions::Prompt::plain("profile", Mode::Chat), 0)?;
    let recorder = ui.journal.as_ref().unwrap().recorder();
    let start = std::time::Instant::now();
    for _ in 0..200 {
        recorder.phase("lead", RunPhase::ModelRequest)?;
        ui.session.messages.push(Message::Assistant(Reply {
            text: "x".repeat(48 * 1024),
            ..Default::default()
        }));
    }
    let journal = start.elapsed();
    let start = std::time::Instant::now();
    for _ in 0..20 {
        std::hint::black_box(ui.session.clone());
    }
    let clones = start.elapsed();
    let start = std::time::Instant::now();
    for _ in 0..20 {
        std::hint::black_box(testing::render(&mut ui, 100, 30));
    }
    eprintln!(
        "snapshot {baseline:?} pair {scan:?}, 200 journal phases {journal:?}, 20 history clones {clones:?}, 20 frames {:?}",
        start.elapsed()
    );
    let (tx, mut rx) = mpsc::unbounded_channel();
    for _ in 0..10_000 {
        tx.send(Update::text("delta ".into(), false)).unwrap();
    }
    let start = std::time::Instant::now();
    while let Ok(update) = rx.try_recv() {
        ui.update("lead".into(), update);
    }
    eprintln!("10,000 queued text deltas drained in {:?}", start.elapsed());
    Ok(())
}

#[tokio::test]
async fn search_saved_answers_locally() -> Result<()> {
    let (_root, mut ui, mut model) = testing::project()?;
    ui.submit("which module?");
    model.next(&mut ui).await.answer("look in api_alpha");
    model.finish(&mut ui, "look in api_alpha").await;
    let id = ui.journal.as_ref().unwrap().id().unwrap().to_owned();
    ui.pending.clear();
    ui.submit("/search API_ALPHA");
    assert!(testing::shown(&ui).contains(&id));
    assert!(!ui.busy());
    Ok(())
}

#[tokio::test]
async fn controls_show_scope_and_allow_individual_worker_cancel() -> Result<()> {
    let (_root, mut ui, mut model) = testing::project()?;
    ui.settings.workers = Some(1);
    ui.submit("/access");
    assert!(testing::shown(&ui).contains("Workspace"));
    ui.submit("/swarm inspect");
    model.next(&mut ui).await.call(
        "subagent",
        serde_json::json!({"tasks":[{"name":"dev","task":"inspect"}]}),
    );
    let a = model.next(&mut ui).await;
    let b = model.next(&mut ui).await;
    let (mut worker, lead) = if a.agent == "dev" { (a, b) } else { (b, a) };
    ui.control_command("/cancel", "dev", input::Source::Composer);
    lead.answer("waiting");
    let follow = model.next(&mut ui).await;
    worker.cancelled().await;
    assert!(follow.users.iter().any(|u| u.contains("cancelled")));
    follow.answer("done");
    model.finish(&mut ui, "done").await;
    assert_eq!(ui.members["dev"].state(), "cancelled");
    assert_eq!(
        ui.members["dev"].operation.as_ref().unwrap().status,
        crate::operations::Status::Interrupted
    );
    assert!(!testing::shown(&ui).contains("✓ dev"));
    Ok(())
}

#[tokio::test]
async fn batch_auto_compaction_is_optional_and_reversible() -> Result<()> {
    let (_temp, mut ui, mut model) = testing::project()?;
    ui.choice.as_mut().unwrap().input_limit = Some(4096);
    ui.submit("/compact auto");
    ui.submit("inspect");
    let text = "result".repeat(5000);
    model.next(&mut ui).await.answer(&text);
    model.finish(&mut ui, &text).await;
    assert!(ui.context.tokens() < 7000);
    ui.submit("/compact undo");
    assert!(matches!(ui.session.messages.last(),Some(Message::Assistant(r)) if r.text==text));
    Ok(())
}

#[test]
fn provider_input_calibrates_context_and_resets_on_model_switch() {
    let mut ui = testing::ui_with_model();
    ui.context.overhead = 100;
    ui.context.measured(300);
    assert_eq!(ui.context.tokens(), 300);
    assert!(ui.usage_label().contains("300 reported"));
    ui.use_model(ui.choice.as_ref().unwrap().clone());
    assert_eq!(ui.context.tokens(), 100);
}

#[tokio::test]
async fn workflow_objective_revisions_are_dormant_on_restart() -> Result<()> {
    let (_root, mut ui, mut model) = testing::project()?;
    ui.submit("/goal build everything");
    let mut req = model.next(&mut ui).await;
    assert!(ui.control_command("/objective", "pause", input::Source::Composer));
    req.cancelled().await;
    ui.submit("/objective revise build docs only");
    ui.submit("/restart");
    assert!(!ui.busy());
    ui.submit("/objective");
    assert!(testing::shown(&ui).contains("build docs only"));
    ui.submit("/objective resume");
    let resumed = model.next(&mut ui).await;
    assert!(resumed.tools.iter().any(|t| t == "finish_goal"));
    assert!(resumed.users.last().unwrap().contains("build docs only"));
    ui.cancel();
    Ok(())
}

#[tokio::test]
async fn workflow_project_skill_is_explicit_and_one_turn_only() -> Result<()> {
    let (_root, mut ui, mut model) = testing::project()?;
    let dir = ui.settings.workspace.root().join(".agents/skills/review");
    std::fs::create_dir_all(&dir)?;
    std::fs::write(dir.join("SKILL.md"), "CHECK_ALPHA")?;
    ui.submit("/skills");
    assert!(testing::shown(&ui).contains("review"));
    ui.submit("/skill ../review forbidden");
    assert!(!ui.busy());
    ui.submit("/skill review inspect");
    let first = model.next(&mut ui).await;
    assert!(first.users.iter().any(|s| s.contains("CHECK_ALPHA")));
    first.answer("done");
    model.finish(&mut ui, "done").await;
    assert!(ui.session.last_documents.contains("SKILL.md"));
    ui.submit("again");
    let second = model.next(&mut ui).await;
    assert!(second.users.iter().all(|s| !s.contains("CHECK_ALPHA")));
    Ok(())
}

#[tokio::test]
async fn workflow_exact_approval_is_scoped_and_revocable() -> Result<()> {
    let (_root, mut ui, mut model) = testing::project()?;
    ui.settings.access = Access::Ask;
    ui.submit("/allow-check printf ok");
    ui.submit("/access");
    assert!(testing::shown(&ui).contains("printf ok"));
    ui.submit("run check");
    model
        .next(&mut ui)
        .await
        .call("bash", serde_json::json!({"command":"printf ok"}));
    let next = model.next(&mut ui).await;
    assert!(!next.results[0].error, "{:?}", next.results);
    next.call(
        "bash",
        serde_json::json!({"command":"printf ok && printf extra"}),
    );
    model.prompt(&mut ui).await;
    ui.cancel();
    ui.submit("/allow-check clear");
    ui.submit("check again");
    model
        .next(&mut ui)
        .await
        .call("bash", serde_json::json!({"command":"printf ok"}));
    model.prompt(&mut ui).await;
    Ok(())
}

#[tokio::test]
async fn workflow_background_keeps_the_same_process_log_and_deadline() -> Result<()> {
    let (_temp, mut ui, mut model) = testing::project()?;
    ui.settings.access = Access::All;
    ui.session.jobs.retain_logs(true);
    ui.submit("build");
    model.next(&mut ui).await.call("bash",serde_json::json!({"command":"printf started; echo x >> launches; while [ ! -f release ]; do sleep 0.02; done; printf done","timeout":12}));
    model
        .pump_until(&mut ui, |ui| ui.shells().next().is_some())
        .await;
    let shell = ui.shells().next().unwrap().1.clone();
    assert!(ui.control_command("/background", "", input::Source::Composer));
    let next = model.next(&mut ui).await;
    assert!(next.results[0].content.contains("background shell #1"));
    let job = ui.session.jobs.control("#1")?;
    assert!(job.same_command(&shell));
    assert!(job.remaining_seconds() <= 12 && job.remaining_seconds() > 0);
    let root = ui.settings.workspace.root();
    std::fs::write(root.join("release"), "")?;
    testing::wait_for_jobs(&ui).await?;
    assert_eq!(std::fs::read_to_string(root.join("launches"))?, "x\n");
    assert!(ui.session.jobs.log("#1", "", 0)?.contains("starteddone"));
    Ok(())
}

#[tokio::test]
async fn budget_counts_manual_restarts() -> Result<()> {
    let (_root, mut ui, mut model) = testing::project()?;
    ui.settings.max_requests = Some(1);
    ui.submit("inspect");
    let mut first = model.next(&mut ui).await;
    ui.tick().await;
    ui.retry_model("lead")?;
    first.cancelled().await;
    model.failed(&mut ui, "request limit").await;
    Ok(())
}

#[tokio::test]
async fn shared_events_pair_pending_approval_on_cancel_and_keep_turn_ids_distinct() -> Result<()> {
    let (root, mut ui, mut model) = testing::project()?;
    ui.submit("write marker");
    model.next(&mut ui).await.call(
        "write",
        serde_json::json!({"path":"marker","content":"unapproved"}),
    );
    model.prompt(&mut ui).await;
    ui.cancel();
    let db = rusqlite::Connection::open(root.path().join("logs/sessions.sqlite3"))?;
    let operations = || -> Result<Vec<serde_json::Value>> {
        let mut q = db.prepare("SELECT data FROM events WHERE kind='operation' ORDER BY seq")?;
        let rows = q.query_map([], |r| r.get::<_, String>(0))?;
        rows.map(|s| Ok(serde_json::from_str(&s?)?)).collect()
    };
    let first = operations()?;
    assert_eq!(first.len(), 2);
    assert_eq!(first[0]["operation_id"], first[1]["operation_id"]);
    assert_eq!(first[0]["status"], "started");
    assert_eq!(first[1]["status"], "interrupted");
    assert_eq!(first[1]["effect"], "unknown");
    let ui_event = serde_json::to_value(ui.members["lead"].operation.as_ref().unwrap())?;
    for field in [
        "turn_id",
        "assignment_id",
        "operation_id",
        "status",
        "effect",
    ] {
        assert_eq!(first[1][field], ui_event[field]);
    }
    assert!(!ui.settings.workspace.root().join("marker").exists());
    ui.settings.access = Access::Write;
    ui.submit("try again");
    model.next(&mut ui).await.call(
        "write",
        serde_json::json!({"path":"marker","content":"approved"}),
    );
    model.complete(&mut ui, "written").await;
    let all = operations()?;
    assert_eq!(all.len(), 4);
    assert_ne!(first[0]["turn_id"], all[2]["turn_id"]);
    assert_eq!(all[3]["effect"], "file_changed");
    assert!(!all[3].to_string().contains("approved"));
    assert!(ui.journal.as_ref().unwrap().load("latest")?.turns.len() >= 2);
    Ok(())
}

#[tokio::test]
async fn a_busy_stream_yields_to_keyboard_between_frames() -> Result<()> {
    let mut ui = testing::ui();
    let tx = testing::mark_busy(&mut ui, Mode::Chat);
    for _ in 0..4096 {
        tx.send(("lead".into(), Update::text("α".into(), false)))
            .unwrap();
        tx.send(("dev".into(), Update::text("β".into(), false)))
            .unwrap();
    }
    assert_eq!(ui.tick().await, Some(Duration::ZERO));
    assert!(!ui.partial_answer.is_empty() && ui.partial_answer.len() < 8192);
    ui.input(event::Event::Paste("my draft".into()));
    assert_eq!(ui.edit.lines(), ["my draft"]);
    while !ui.run.as_ref().unwrap().updates.is_empty() {
        ui.tick().await;
    }
    assert_eq!(ui.partial_answer, "α".repeat(4096));
    ui.cancel();
    Ok(())
}

/// Use a standalone test process so RSS does not include other fixtures.
#[tokio::test]
#[ignore = "measure sustained interactive agent turns and slow terminal backlog"]
async fn profile_sustained_turns() -> Result<()> {
    use std::time::Instant;
    fn rss_kib() -> Result<u64> {
        let out = std::process::Command::new("ps")
            .args(["-o", "rss=", "-p", &std::process::id().to_string()])
            .output()?;
        Ok(String::from_utf8(out.stdout)?.trim().parse()?)
    }
    fn report(label: &str, mut times: Vec<u128>) {
        times.sort_unstable();
        eprintln!(
            "{label} us n={} median={} p95={} max={}",
            times.len(),
            times[times.len() / 2],
            times[times.len() * 95 / 100],
            times.last().unwrap()
        );
    }
    let (_tmp, mut ui, mut model) = testing::project()?;
    for i in 0..32 {
        std::fs::write(
            ui.settings.workspace.root().join(format!("source-{i}")),
            "line\n".repeat(2048),
        )?;
    }
    let mut first = vec![];
    let mut draw = vec![];
    let mut journal = vec![];
    let mut rss = vec![rss_kib()?];
    let text = "verified ".repeat(512);
    for i in 1..=128 {
        let start = Instant::now();
        ui.submit(&format!("inspect files {i}"));
        let request = model.next(&mut ui).await;
        first.push(start.elapsed().as_micros());
        let recorder = ui.run.as_ref().unwrap().recorder.clone();
        let start = Instant::now();
        recorder.phase("lead", RunPhase::WaitingForWorkers)?;
        journal.push(start.elapsed().as_micros());
        request.call("ls", serde_json::json!({}));
        let second = model.next(&mut ui).await;
        assert!(!second.results[0].error);
        second.answer(&text);
        model.finish(&mut ui, &text).await;
        let start = Instant::now();
        std::hint::black_box(testing::render(&mut ui, 100, 30));
        draw.push(start.elapsed().as_micros());
        ui.pending.clear();
        if i % 16 == 0 {
            rss.push(rss_kib()?);
        }
    }
    assert_eq!(
        ui.journal.as_ref().unwrap().load("latest")?.turns.len(),
        128
    );
    report("submission to first inference", first);
    report("frame", draw);
    report("checkpoint", journal);
    eprintln!("RSS KiB at start and every 16 turns: {rss:?}");
    let tx = testing::mark_busy(&mut ui, Mode::Chat);
    let before = rss_kib()?;
    for _ in 0..100_000 {
        tx.send(("lead".into(), Update::text("delta ".into(), false)))
            .unwrap();
    }
    let mut ticks = vec![];
    eprintln!("100k queued RSS KiB before={before} after={}", rss_kib()?);
    while !ui.run.as_ref().unwrap().updates.is_empty() {
        let start = Instant::now();
        ui.tick().await;
        ticks.push(start.elapsed().as_micros());
    }
    report("tick", ticks);
    ui.cancel();
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn queued_text_batches_preserve_agent_timing_visibility_and_order() {
    let mut ui = testing::ui();
    let tx = testing::mark_busy(&mut ui, Mode::Chat);
    let (retry, _) = tokio::sync::oneshot::channel();
    tx.send(("lead".into(), Update::Inference(Instant::now(), retry)))
        .unwrap();
    for _ in 0..2048 {
        tx.send(("lead".into(), Update::text("a".into(), false)))
            .unwrap();
    }
    tx.send(("lead".into(), Update::text("hidden".into(), true)))
        .unwrap();
    tx.send(("dev".into(), Update::text("other".into(), false)))
        .unwrap();
    tokio::time::advance(Duration::from_secs(3)).await;
    tx.send(("lead".into(), Update::text("z".into(), false)))
        .unwrap();
    tx.send(("lead".into(), Update::usage(Some(7), 2055)))
        .unwrap();
    assert!(ui.run.as_ref().unwrap().updates.len() <= 6);
    ui.tick().await;
    assert_eq!(ui.partial_answer, format!("{}z", "a".repeat(2048)));
    assert_eq!(ui.meter.tokens, 7);
    assert!(ui.meter.recent.back().unwrap().contains("stream 3.0s"));
    assert_eq!(
        ui.members["dev"]
            .visible_lines(false)
            .next()
            .unwrap()
            .to_string(),
        "other"
    );
    assert!(!testing::shown(&ui).contains("hidden"));
    ui.cancel();
}

#[tokio::test]
async fn interrupted_followup_only_returns_on_explicit_same_mode_continuation() -> Result<()> {
    for (restart, next, include) in [
        (false, "continue", true),
        (true, "continue", true),
        (true, "new topic", false),
        (true, "/goal continue", false),
    ] {
        let (_tmp, mut ui, mut model) = testing::project()?;
        ui.submit("name green and limit 7");
        model.next(&mut ui).await.answer("READY");
        model.finish(&mut ui, "READY").await;
        ui.submit("Correction: limit 9");
        let _pending = model.next(&mut ui).await;
        ui.cancel();
        if restart {
            ui.submit("/restart");
            ui.edit = editor("");
        }
        ui.submit(next);
        let req = model.next(&mut ui).await;
        assert_eq!(
            req.users
                .iter()
                .filter(|s| *s == "Correction: limit 9")
                .count(),
            usize::from(include),
            "{restart} {next} {:?}",
            req.users
        );
        ui.cancel();
    }
    Ok(())
}

#[tokio::test]
async fn interrupted_followup_with_saved_tool_pairs_is_not_added_again() -> Result<()> {
    let (_tmp, mut ui, mut model) = testing::project()?;
    ui.journal = None;
    ui.submit("first request");
    model.next(&mut ui).await.answer("first answer");
    model.finish(&mut ui, "first answer").await;
    ui.submit("inspect again");
    model.next(&mut ui).await.call("ls", serde_json::json!({}));
    model.next(&mut ui).await.fail("offline");
    model.failed(&mut ui, "offline").await;
    ui.submit("continue");
    let req = model.next(&mut ui).await;
    assert_eq!(req.users, ["first request", "inspect again", "continue"]);
    Ok(())
}

#[tokio::test]
async fn twice_interrupted_followup_keeps_correction_and_edit_in_order() -> Result<()> {
    let (_tmp, mut ui, mut model) = testing::project()?;
    ui.settings.access = Access::Write;
    ui.submit("set limit to 7 later");
    model.next(&mut ui).await.answer("READY");
    model.finish(&mut ui, "READY").await;
    ui.submit("use 9 instead");
    let _hold = model.next(&mut ui).await;
    ui.cancel();
    ui.submit("continue");
    model
        .next(&mut ui)
        .await
        .call("write", serde_json::json!({"path":"number","content":"9"}));
    let _hold = model.next(&mut ui).await;
    ui.cancel();
    let stored = ui.journal.as_ref().unwrap().load_for_resume("latest")?;
    assert_eq!(
        serde_json::to_value(&stored.state.messages)?,
        serde_json::to_value(&ui.session.messages)?
    );
    ui.restore(stored, "");
    ui.edit = editor("");
    ui.submit("continue");
    let retry = model.next(&mut ui).await;
    assert_eq!(
        retry.users,
        [
            "set limit to 7 later",
            "use 9 instead",
            "continue",
            "continue"
        ]
    );
    assert!(retry.answers.iter().any(|s| s.contains("number")));
    Ok(())
}

#[tokio::test]
async fn an_interrupted_checklist_survives_resume_but_not_a_new_objective() -> Result<()> {
    let (_root, mut ui, mut model) = testing::project()?;
    ui.submit("/goal run the service");
    model.next(&mut ui).await.call(
        "update_plan",
        serde_json::json!({"plan":[{"step":"verify HTTP","status":"pending"}]}),
    );
    let _pending = model.next(&mut ui).await;
    ui.cancel();
    assert_eq!(ui.session.todos.len(), 1);
    ui.submit("/restart");
    assert_eq!(ui.session.todos.len(), 1);
    ui.edit = editor("");
    ui.submit("/goal continue");
    let _pending = model.next(&mut ui).await;
    assert_eq!(ui.session.todos.len(), 1);
    ui.cancel();
    ui.submit("/objective revise check docs");
    ui.submit("/restart");
    assert!(ui.session.todos.is_empty());
    assert_eq!(
        ui.session.objective,
        Some((Mode::Goal, "check docs".into()))
    );
    Ok(())
}
