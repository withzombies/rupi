use super::*;

#[test]
fn launch_nudges_use_real_free_slots_and_stop_at_capacity() -> Result<()> {
    for mode in [Mode::Swarm, Mode::PersistentSwarm, Mode::Chat] {
        let pool = Pool::new(31);
        let start = |ids: std::ops::Range<usize>| {
            let jobs = ids
                .map(|id| Job {
                    name: format!("module-{id}"),
                    task: format!("check module {id}"),
                    reuse_for: None,
                    flow: Default::default(),
                    shared: None,
                })
                .collect();
            pool.submit(jobs, mode)
        };
        assert!(!pool.status("lead").contains("unowned"));
        let first = start(0..5)?;
        assert_eq!(
            first.contains("while reviews run"),
            mode.is_swarm(),
            "{first}"
        );
        assert!(first.contains("You can start 26 more workers"), "{first}");
        assert_eq!(
            first.contains("as many as possible"),
            mode.is_swarm(),
            "{first}"
        );
        if mode.is_swarm() {
            assert!(first.contains("before waiting") && !first.contains("board(wait=120)"));
            assert!(first.find("You can start").unwrap() > first.find("Idle:").unwrap());
        }
        assert!(
            first.contains("independent") && first.contains("user"),
            "{first}"
        );
        assert!(!pool.status("module-1").contains("You can start"));
        let one = start(5..30)?;
        assert!(one.contains("You can start 1 more worker."), "{one}");
        assert_eq!(one.contains("while reviews run"), mode.is_swarm());
        let full = start(30..31)?;
        assert!(!full.contains("while reviews run"));
        assert!(full.contains("Worker slots available: 0"), "{full}");
        assert!(!full.contains("You can start"), "{full}");
        assert!(!full.contains("as many as possible"));
        assert!(start(31..32).is_err());
        pool.state.lock().unwrap().finish_assignment("module-0");
        pool.state.lock().unwrap().finish_assignment("module-2");
        assert!(start(31..32)?.contains("You can start 1 more worker."));
    }
    Ok(())
}

#[test]
fn board_only_suggests_unowned_work_to_leads_with_free_slots() -> Result<()> {
    let pool = Pool::new(2);
    let start = |name| {
        pool.submit(
            serde_json::from_value(json!([{"name":name,"task":"report"}]))?,
            Mode::Swarm,
        )
    };
    start("api")?;
    assert!(!pool.status("lead").contains("unowned"));
    assert!(pool.board_status("lead").contains("unowned"));
    assert!(!pool.board_status("api").contains("unowned"));
    start("parser")?;
    assert!(!pool.board_status("lead").contains("unowned"));
    pool.state.lock().unwrap().finish_assignment("api");
    let update = pool.board_status("lead");
    assert!(update.contains("Worker slots available: 1") && update.contains("unowned"));
    pool.state.lock().unwrap().finish_assignment("parser");
    assert!(!pool.board_status("lead").contains("unowned"));
    Ok(())
}

fn follow_up(name: &str, path: &str) -> Job {
    Job {
        name: name.into(),
        reuse_for: Some(path.into()),
        flow: Default::default(),
        shared: None,
        task: "continue".into(),
    }
}

#[test]
fn worker_names_recover_spaces_before_batch_dispatch() -> Result<()> {
    for mode in [Mode::Swarm, Mode::PersistentSwarm, Mode::Chat] {
        let pool = Pool::new(31);
        let jobs = [
            "hpack",
            "hpackreview",
            "h2response",
            "h2stream",
            "h2requesttest",
            "h2flow",
            "h2hpackreview",
            "h2response review",
        ]
        .map(|name| Job {
            name: name.into(),
            task: format!("task for {name}"),
            flow: Default::default(),
            shared: Some("shared constraints".into()),
            reuse_for: None,
        });
        let receipt = pool.submit(jobs.into(), mode)?;
        assert!(receipt.contains("h2response-review.") && receipt.contains("23 more workers"));
        let (queued, _) = pool.take_jobs(mode);
        assert_eq!(queued.len(), 8);
        let job = queued.back().unwrap();
        assert_eq!(job.name, "h2response-review");
        assert_eq!(job.task, "task for h2response review");
        assert_eq!(job.shared.as_deref(), Some("shared constraints"));
    }
    Ok(())
}

#[test]
fn workflow_recovers_a_reserved_reviewer_and_updates_exact_dependencies() -> Result<()> {
    let pool = Pool::new(4);
    let jobs = serde_json::from_value(json!([
        {"name":"hpack","task":"author"},
        {"name":"review","task":"check","after":["hpack"]},
        {"name":"final","task":"integrate","after":["review"]}
    ]))?;
    let ack = pool.submit(jobs, Mode::PersistentSwarm)?;
    assert!(
        ack.contains("review → batch-review") && ack.contains("Waiting: [batch-review, final]"),
        "{ack}"
    );
    assert_eq!(pool.take_jobs(Mode::Swarm).0[0].name, "hpack");
    let s = pool.state.lock().unwrap();
    assert_eq!(s.waiting[0].name, "batch-review");
    assert_eq!(s.waiting[1].flow.after, ["batch-review"]);
    Ok(())
}

#[test]
fn workflow_reviewer_repair_cannot_alias_another_worker_or_an_invalid_edge() -> Result<()> {
    for collision in ["idle", "active", "exhausted", "batch", "edge", "duplicate"] {
        let pool = Pool::new(5);
        let mut jobs = json!([{"name":"review","task":"check"},{"name":"api","task":"code"}]);
        match collision {
            "idle" => {
                pool.state
                    .lock()
                    .unwrap()
                    .idle
                    .insert("batch-review".into(), Default::default());
            }
            "active" => {
                pool.submit(
                    serde_json::from_value(json!([{"name":"batch-review","task":"active"}]))?,
                    Mode::Swarm,
                )?;
                pool.take_jobs(Mode::Swarm);
            }
            "exhausted" => pool.spend("batch-review", 0),
            "batch" => jobs[1]["name"] = json!("batch-review"),
            "edge" => jobs[1]["after"] = json!(["batch-review"]),
            "duplicate" => jobs[1]["name"] = json!("review"),
            _ => unreachable!(),
        }
        assert!(
            pool.submit(serde_json::from_value(jobs)?, Mode::Swarm)
                .is_err(),
            "{collision}"
        );
        assert!(pool.take_jobs(Mode::Swarm).0.is_empty());
    }
    Ok(())
}

#[test]
fn worker_names_reject_ambiguous_repairs_before_starting_any_jobs() {
    for name in [
        "one two",
        " review ",
        "  ",
        "a/b",
        "a\nb",
        "é",
        "idle name",
        "old name",
    ] {
        let pool = Pool::new(3);
        pool.state
            .lock()
            .unwrap()
            .idle
            .insert("idle-name".into(), Default::default());
        pool.spend("old-name", 0);
        let result = pool.submit(
            vec![follow_up("one-two", "a"), follow_up(name, "b")],
            Mode::Swarm,
        );
        assert!(result.is_err(), "{name:?}");
        assert!(!pool.active() && pool.state.lock().unwrap().jobs.is_empty());
    }
}

#[test]
fn assignments_include_existing_peers_and_leave_live_details_on_board() -> Result<()> {
    let pool = Pool::new(3);
    let start = |name: &str| {
        pool.submit(
            vec![Job {
                name: name.into(),
                task: format!("Inspect {name}.rs"),
                reuse_for: None,
                flow: Default::default(),
                shared: None,
            }],
            Mode::PersistentSwarm,
        )
    };
    start("core")?;
    pool.take_jobs(Mode::PersistentSwarm);
    pool.activity("core", Some("read"));
    pool.state
        .lock()
        .unwrap()
        .idle
        .insert("docs".into(), (vec![], 0));
    start("ui")?;
    let (jobs, names) = pool.take_jobs(Mode::PersistentSwarm);
    assert_eq!(jobs.len(), 1);
    assert_eq!(&*names, "Active: [core, ui]. Idle: [docs].");
    let update = pool.status("lead");
    assert!(!update.contains("Inspect core.rs"), "{update}");
    for field in [
        "core (read",
        "ui (queued)",
        "Idle: [docs]",
        "Worker slots available: 1",
    ] {
        assert!(update.contains(field), "{update}");
    }
    let board = pool.status("ui");
    assert!(board.contains("Inspect core.rs") && board.contains("read"));
    start("docs")?;
    let (_, next) = pool.take_jobs(Mode::PersistentSwarm);
    assert_eq!(&*next, "Active: [core, docs, ui]. Idle: [].");
    assert_eq!(&*names, "Active: [core, ui]. Idle: [docs].");
    Ok(())
}

#[test]
fn after_an_edit_only_fresh_assignments_count_and_one_verification_batch_is_quiet() -> Result<()> {
    let pool = Pool::new(8);
    let start = |names: &[&str]| {
        let jobs = names
            .iter()
            .map(|name| Job {
                name: (*name).to_string(),
                task: "verify".into(),
                reuse_for: None,
                flow: Default::default(),
                shared: None,
            })
            .collect();
        pool.submit(jobs, Mode::PersistentSwarm)
    };
    let done = |name| pool.state.lock().unwrap().finish_assignment(name);
    start(&["writer", "busy"])?;
    pool.project_changed();
    done("writer");
    start(&["one", "two", "three"])?;
    for who in ["one", "busy", "two", "three"] {
        done(who);
        assert_eq!(pool.take_progress_check(), None);
    }
    start(&["four"])?;
    done("four");
    assert_eq!(pool.take_progress_check(), Some(4));
    assert_eq!(pool.take_progress_check(), None);
    pool.project_changed();
    for who in ["five", "six", "seven"] {
        start(&[who])?;
        done(who);
    }
    assert_eq!(pool.take_progress_check(), Some(3));
    Ok(())
}

#[test]
fn follow_ups_find_the_entire_wave_without_growing_the_lead_prompt() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let ws = Workspace::new(dir.path())?;
    for tool in ["write", "read"] {
        let pool = Pool::new(31);
        let remember = |owner: &str, file: &str| {
            pool.remember_file(
                owner,
                &ws,
                &Call {
                    name: tool.into(),
                    id: "1".into(),
                    args: json!({"path":file}),
                },
            );
        };
        let mut jobs = Vec::new();
        for i in 0..31 {
            let name = format!("worker-{i}");
            let path = format!("module-{i}");
            pool.state
                .lock()
                .unwrap()
                .idle
                .insert(name.clone(), (vec![], 0));
            remember(&name, &path);
            jobs.push(follow_up(&format!("fallback-{i}"), &path));
        }
        // A prolific last worker must not displace the rest of the wave.
        for i in 0..250 {
            remember("worker-30", &format!("other-{i}"));
        }
        remember("worker-30", "module-30");
        let status = pool.status("lead");
        assert_eq!(status.matches("other-").count(), 5, "{status}");
        pool.submit(jobs, Mode::Swarm)?;
        let state = pool.state.lock().unwrap();
        assert_eq!(state.jobs.len(), 31);
        for (i, job) in state.jobs.iter().enumerate() {
            assert_eq!(job.name, format!("worker-{i}"), "{tool}");
        }
    }
    Ok(())
}

#[test]
fn file_reuse_reserves_each_idle_worker_once_and_rejects_collisions_atomically() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let ws = Workspace::new(dir.path())?;
    let pool = Pool::new(2);
    let file = |path: &str| Call {
        name: "edit".into(),
        id: "1".into(),
        args: json!({"path":path}),
    };
    for path in ["lib.rs", "tests/lib.rs", "/elsewhere/other.rs"] {
        pool.remember_file("dev", &ws, &file(path));
    }
    pool.state
        .lock()
        .unwrap()
        .idle
        .insert("dev".into(), (vec![Message::User("first".into())], 0));
    let status = pool.status("lead");
    assert!(status.contains("dev edited \"lib.rs\""), "{status}");
    assert!(!status.contains("other.rs"));
    assert!(!pool.status("peer").contains("lib.rs"));
    let attempts = vec![follow_up("one", "lib.rs"), follow_up("two", "tests/lib.rs")];
    let rejected = pool.submit(attempts, Mode::Swarm).unwrap_err();
    assert!(rejected.to_string().contains("reuse dev"));
    assert!(!pool.active() && pool.state.lock().unwrap().jobs.is_empty());

    let started = pool.submit(vec![follow_up("one", "./lib.rs")], Mode::Swarm)?;
    assert!(started.starts_with("Started dev.") && !started.contains("dev edited"));
    assert!(
        started.contains("reuse_for") && started.contains("one → dev"),
        "{started}"
    );
    assert!(!pool.status("lead").contains("one → dev"));
    let fallback = pool.submit(vec![follow_up("two", "lib.rs")], Mode::Swarm)?;
    assert!(fallback.starts_with("Started two."));
    assert!(!fallback.contains("reuse_for"));
    Ok(())
}

#[test]
fn lead_sees_only_names_that_changed_when_reusing_file_context() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let ws = Workspace::new(dir.path())?;
    let pool = Pool::new(6);
    for (worker, path) in [
        ("api", "src/api"),
        ("test", "tests/unit"),
        ("docs", "README"),
    ] {
        pool.remember_file(
            worker,
            &ws,
            &Call {
                name: "read".into(),
                id: "1".into(),
                args: json!({"path":path}),
            },
        );
        pool.state
            .lock()
            .unwrap()
            .idle
            .insert(worker.into(), (vec![], 0));
    }
    let receipt = pool.submit(
        vec![
            follow_up("build", "src/api"),
            follow_up("test", "tests/unit"),
            follow_up("notes", "README"),
            follow_up("fresh", "other"),
        ],
        Mode::PersistentSwarm,
    )?;
    assert!(
        receipt.starts_with("Started api, test, docs, fresh."),
        "{receipt}"
    );
    assert!(receipt.contains("build → api") && receipt.contains("notes → docs"));
    assert!(!receipt.contains("test →") && !receipt.contains("fresh →"));
    assert!(receipt.contains("running") && receipt.contains("2 more workers"));
    assert!(!pool.status("api").contains("build → api"));
    Ok(())
}

#[test]
fn an_idle_reader_can_take_over_if_the_editor_loses_its_history() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let ws = Workspace::new(dir.path())?;
    let pool = Pool::new(1);
    for (name, tool) in [("dev", "write"), ("check", "read")] {
        pool.remember_file(
            name,
            &ws,
            &Call {
                id: "1".into(),
                name: tool.into(),
                args: json!({"path":"src/lib.rs"}),
            },
        );
        pool.state
            .lock()
            .unwrap()
            .idle
            .insert(name.into(), (vec![Message::User("first".into())], 0));
    }
    assert!(pool.status("lead").contains("dev edited"));
    pool.state.lock().unwrap().files.forget("dev");
    let started = pool.submit(vec![follow_up("fresh", "src/lib.rs")], Mode::Swarm)?;
    assert!(started.starts_with("Started check."), "{started}");
    Ok(())
}

#[test]
fn unavailable_readers_do_not_erase_other_workers_context() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let ws = Workspace::new(dir.path())?;
    let pool = Pool::new(2);
    for name in ["first", "second"] {
        pool.remember_file(
            name,
            &ws,
            &Call {
                id: "1".into(),
                name: "read".into(),
                args: json!({"path":"shared"}),
            },
        );
        pool.state
            .lock()
            .unwrap()
            .idle
            .insert(name.into(), (vec![], 0));
    }
    let route = || pool.submit(vec![follow_up("fresh", "shared")], Mode::Swarm);
    assert!(route()?.starts_with("Started second."));
    assert!(route()?.starts_with("Started first."));
    Ok(())
}

#[test]
fn partial_report_distinguishes_background_launch_from_success() -> Result<()> {
    let mut progress = Progress::default();
    let dir = tempfile::tempdir()?;
    let ws = Workspace::new(dir.path())?;
    let call = Call {
        name: "bash".into(),
        id: "1".into(),
        args: json!({"command":"make test","background":true}),
    };
    let result = ToolResult::from_call(&call, Ok("Started background shell #3.".into()));
    progress.record(&ws, &call, &result);
    let report = progress.summary("interrupted".into());
    assert!(
        report.contains("make test") && report.contains("started"),
        "{report}"
    );
    assert!(!report.contains("succeeded"));
    Ok(())
}

#[test]
#[ignore = "measure retained history for idle workers"]
fn profile_idle_workers() {
    let pool = Pool::default();
    let mut state = pool.state.lock().unwrap();
    for i in 0..8 {
        let messages = (0..48)
            .map(|_| {
                Message::Assistant(Reply {
                    text: "x".repeat(48 * 1024),
                    ..Default::default()
                })
            })
            .collect();
        state.idle.insert(format!("worker-{i}"), (messages, 0));
    }
    let bytes: usize = state
        .idle
        .values()
        .flat_map(|(v, _)| v)
        .map(|m| match m {
            Message::Assistant(r) => r.text.capacity(),
            _ => 0,
        })
        .sum();
    drop(state);
    let start = std::time::Instant::now();
    for _ in 0..200 {
        std::hint::black_box(pool.status("lead"));
    }
    eprintln!(
        "8 idle workers with 48 replies of 48 KiB each retained {bytes} bytes of text. 200 roster updates took {:?}",
        start.elapsed()
    );
}

#[test]
fn large_rosters_preserve_active_names_before_truncating_details() -> Result<()> {
    let pool = Pool::new(31);
    let jobs = (0..31)
        .map(|i| Job {
            name: format!("module-{i:02}"),
            task: format!("Review module {i:02} for {}", "東京".repeat(20)),
            reuse_for: None,
            flow: Default::default(),
            shared: None,
        })
        .collect();
    pool.submit(jobs, Mode::Swarm)?;
    for i in 0..31 {
        pool.activity(&format!("module-{i:02}"), Some("read"));
    }
    pool.activity("module-30", None);
    for who in ["lead", "module-00"] {
        let roster = pool.status(who);
        assert!(roster.contains("generating") && roster.contains("after read"));
        assert!(roster.len() <= ROSTER_BYTES);
        for i in 0..31 {
            assert!(roster.contains(&format!("module-{i:02}")), "{roster}");
        }
    }
    Ok(())
}

#[test]
fn workflow_pool_dispatches_inputs_before_completion_and_preserves_final_join() -> Result<()> {
    let pool = Pool::new(3);
    let m = Mode::PersistentSwarm;
    let jobs = serde_json::from_value(json!([
        {"name":"api","task":"provide","outputs":["src/api.rs"]},
        {"name":"tests","task":"cover","inputs":["src/api.rs"]},
        {"name":"integration","task":"verify","after":["api","tests"]}
    ]))?;
    let receipt = pool.submit(jobs, m)?;
    assert!(
        receipt.contains("Waiting") && receipt.contains("2 more"),
        "{receipt}"
    );
    let (jobs, _) = pool.take_jobs(m);
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].name, "api");
    Ok(())
}

#[test]
fn workflow_reports_missing_outputs_together_without_claiming_or_starting_jobs() -> Result<()> {
    let pool = Pool::new(4);
    let jobs = serde_json::from_value(json!([
        {"name":"owner","task":"write","outputs":["known.rs"]},
        {"name":"a","task":"cover","after":["owner"],"inputs":["./api.rs","known.rs"]},
        {"name":"b","task":"review","inputs":["api.rs","other.rs","nested/file.rs"]}
    ]))?;
    let error = pool.submit(jobs, Mode::Swarm).unwrap_err().to_string();
    assert!(
        error.contains("outputs") && error.contains("after"),
        "{error}"
    );
    assert_eq!(error.matches("api.rs").count(), 1, "{error}");
    assert!(
        error.contains("other.rs") && error.contains("nested/file.rs"),
        "{error}"
    );
    assert!(!error.contains("known.rs"), "{error}");
    assert!(!pool.active() && pool.state.lock().unwrap().claims.is_empty());

    let jobs = serde_json::from_value(json!([
        {"name":"a","task":"cover","inputs":["a\nb.rs","庭".repeat(1024)]}
    ]))?;
    let error = pool.submit(jobs, Mode::Swarm).unwrap_err().to_string();
    assert!(
        error.contains(r"a\nb.rs") && error.contains("truncated") && error.len() < 1024,
        "{error}"
    );
    Ok(())
}

#[test]
fn workflow_combined_input_and_report_wait_for_both_events() -> Result<()> {
    let pool = Pool::new(3);
    pool.submit(
        serde_json::from_value(json!([
            {"name":"owner","task":"write","outputs":["api.rs"]},
            {"name":"early","task":"cover","inputs":["api.rs"]},
            {"name":"join","task":"verify","inputs":["api.rs"],"after":["owner"]}
        ]))?,
        Mode::Swarm,
    )?;
    pool.take_jobs(Mode::Swarm);
    pool.published("owner", std::path::Path::new("api.rs"));
    let (jobs, _) = pool.take_jobs(Mode::Swarm);
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].name, "early");
    let mut state = pool.state.lock().unwrap();
    state.finish_assignment("owner");
    state.resolve("owner", true, &mut "api ready".into(), 3);
    assert_eq!(state.jobs[0].name, "join");
    assert!(state.jobs[0].task.contains("api ready"));
    Ok(())
}

#[test]
fn workflow_pool_rejects_conflicting_outputs_cycles_and_missing_owners_atomically() {
    let pool = Pool::new(4);
    for deps in [
        json!({"outputs":["./api.rs"]}),
        json!({"after":["a"]}),
        json!({"inputs":["absent"]}),
        json!({"after":["unknown"]}),
        json!({"outputs":["../bad"]}),
        json!({"inputs":["api.rs"]}),
    ] {
        let mut tasks = json!([{"name":"a","task":"test","after":["b"]},{"name":"b","task":"code","outputs":["api.rs"]}]);
        tasks[0]
            .as_object_mut()
            .unwrap()
            .extend(deps.as_object().unwrap().clone());
        if tasks[0]["inputs"] == json!(["api.rs"]) {
            tasks[1]["after"] = json!(["a"]);
        }
        assert!(
            pool.submit(serde_json::from_value(tasks).unwrap(), Mode::Swarm)
                .is_err()
        );
        assert!(!pool.active());
    }
}

#[test]
fn workflow_cancellation_prunes_blocked_descendants_and_refills_available_slots() -> Result<()> {
    let pool = Pool::new(3);
    let jobs = serde_json::from_value(json!([
        {"name":"api","task":"draft","outputs":["api.rs"]},
        {"name":"test","task":"verify","inputs":["api.rs"]},
        {"name":"other","task":"other","after":["test"]}
    ]))?;
    pool.submit(jobs, Mode::Swarm)?;
    let _ = pool.take_jobs(Mode::Swarm);
    assert!(
        pool.submit(
            serde_json::from_value(json!([{"name":"peer","task":"clash","outputs":["api.rs"]}]))?,
            Mode::Swarm
        )
        .is_err()
    );
    pool.published("unrelated", std::path::Path::new("api.rs"));
    assert!(pool.take_jobs(Mode::Swarm).0.is_empty());
    let mut state = pool.state.lock().unwrap();
    let mut report = "CANCELLED".to_string();
    state.finish_assignment("api");
    state.resolve("api", false, &mut report, 3);
    assert!(state.active.is_empty() && state.waiting.is_empty() && state.claims.is_empty());
    assert!(report.contains("Skipped test, other"));
    Ok(())
}

#[test]
fn workflow_output_follow_up_accepts_only_the_exact_idle_editor() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let ws = Workspace::new(dir.path())?;
    let pool = Pool::new(4);
    for (name, tool) in [("editor", "edit"), ("reader", "read")] {
        pool.remember_file(
            name,
            &ws,
            &Call {
                id: "1".into(),
                name: tool.into(),
                args: json!({"path":"src/config.rs"}),
            },
        );
        pool.state
            .lock()
            .unwrap()
            .idle
            .insert(name.into(), (vec![], 0));
    }
    pool.remember_file(
        "reader",
        &ws,
        &Call {
            id: "2".into(),
            name: "read".into(),
            args: json!({"path":"notes"}),
        },
    );
    let follow = json!({"name":"editor","task":"test","after":[],
        "reuse_for":"./src/config.rs","outputs":["tests/config.rs"]});
    let submit = |tasks| pool.submit(serde_json::from_value(tasks)?, Mode::Swarm);
    let mut wrong = follow.clone();
    wrong["name"] = json!("reader");
    let mut read_only = wrong.clone();
    read_only["reuse_for"] = json!("notes");
    let mut unknown = follow.clone();
    unknown["reuse_for"] = json!("unknown.rs");
    for tasks in [
        json!([wrong]),
        json!([read_only]),
        json!([unknown]),
        json!([follow, {"name":"next","task":"test","after":["editor"]}]),
        json!([follow, {"name":"next","task":"test","inputs":["tests/config.rs"]}]),
        json!([follow, {"name":"next","task":"test","outputs":["tests/config.rs"]}]),
    ] {
        assert!(submit(tasks).is_err());
        assert!(!pool.active() && pool.state.lock().unwrap().claims.is_empty());
    }
    pool.spend("editor", 0);
    assert!(submit(json!([follow])).is_err());
    pool.spend("editor", 2);
    let receipt = submit(json!([follow]))?;
    assert!(receipt.starts_with("Started editor.") && !receipt.contains("reuse_for"));
    assert_eq!(pool.remaining("editor", 48), 2);
    assert!(submit(json!([follow])).is_err());
    let path = std::path::Path::new("tests/config.rs");
    pool.check_output("editor", path)?;
    assert!(pool.check_output("reader", path).is_err());
    assert!(pool.check_output("lead", path).is_err());
    Ok(())
}

#[test]
fn workflow_follow_up_counts_only_jobs_that_can_start_now() -> Result<()> {
    let pool = Pool::new(2);
    pool.submit(
        serde_json::from_value(json!([
            {"name":"slow","task":"keep running"}
        ]))?,
        Mode::Swarm,
    )?;
    pool.take_jobs(Mode::Swarm);
    let ack = pool.submit(
        serde_json::from_value(json!([
            {"name":"api","task":"write","outputs":["api.rs"]},
            {"name":"tests","task":"cover","inputs":["api.rs"]}
        ]))?,
        Mode::Swarm,
    )?;
    assert!(
        ack.contains("Started api.") && ack.contains("Waiting: [tests]"),
        "{ack}"
    );
    assert_eq!(pool.take_jobs(Mode::Swarm).0.len(), 1);
    assert!(
        pool.submit(
            serde_json::from_value(json!([
                {"name":"extra","task":"overflow"}
            ]))?,
            Mode::Swarm
        )
        .is_err()
    );
    Ok(())
}

#[test]
fn workflow_queued_jobs_obey_capacity_even_when_an_input_is_ready() -> Result<()> {
    let pool = Pool::new(2);
    pool.submit(
        serde_json::from_value(json!([
            {"name":"api","task":"draft","outputs":["api.rs"]},
            {"name":"test","task":"verify","inputs":["api.rs"]}
        ]))?,
        Mode::Swarm,
    )?;
    pool.submit(
        serde_json::from_value(json!([{"name":"peer","task":"other"}]))?,
        Mode::Swarm,
    )?;
    assert_eq!(pool.take_jobs(Mode::Swarm).0.len(), 2);
    pool.published("api", std::path::Path::new("api.rs"));
    assert!(pool.take_jobs(Mode::Swarm).0.is_empty());
    {
        let mut state = pool.state.lock().unwrap();
        state.finish_assignment("peer");
        state.resolve("peer", true, &mut String::new(), 2);
    }
    assert_eq!(pool.take_jobs(Mode::Swarm).0[0].name, "test");
    Ok(())
}
