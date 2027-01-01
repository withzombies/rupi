use super::*;
use rupi::{Call, Event, Image, Reply, ShellPhase, Status, ToolResult};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;

fn payload(log: &Journal) -> Result<String> {
    Ok(log.database()?.unwrap().query_row(
        "SELECT group_concat(data) FROM events WHERE session_id=?",
        [log.id().unwrap()],
        |r| r.get(0),
    )?)
}
fn legacy(log: &Journal, id: &str) -> Result<File> {
    std::fs::create_dir_all(&log.dir)?;
    let mut file = OpenOptions::new()
        .create_new(true)
        .append(true)
        .read(true)
        .open(log.dir.join(format!("{id}.jsonl")))?;
    writeln!(
        file,
        "{}",
        serde_json::to_string(&Header {
            version: 1,
            workspace: log.workspace.clone(),
            target: target(),
            title: "legacy".into()
        })?
    )?;
    Ok(file)
}

fn store(root: &std::path::Path) -> Journal {
    Journal::new(root.join("logs"), root.to_path_buf())
}
fn target() -> Target {
    Target {
        label: "local/coder".into(),
        origin: "http://127.0.0.1:8000".into(),
    }
}
#[tokio::test(start_paused = true)]
async fn a_shell_start_is_distinct_from_an_observed_result() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut journal = store(root.path());
    journal.begin(&target(), "check", Mode::Chat, 0, &Session::default())?;
    let recorder = journal.recorder();
    let workspace = rupi::tools::Workspace::new(root.path())?;
    for (timer, label) in [(None, "no timeout"), (Some(3600), "3600s left")] {
        workspace.set_bash_timeout(timer)?;
        let (control, _pending) = workspace.prepare_bash("echo PRIVATE")?;
        recorder.observe("final-review", &Event::Shell(control.clone()))?;
        control.set_remaining(45)?;
        let saved = journal.load("latest")?;
        assert!(saved.turns[0].actions.is_empty());
        let message = saved.turns[0].details().last().unwrap();
        assert!(
            message.ends_with(&format!("final-review · shell started · {label} at launch"))
                && !message.contains("PRIVATE"),
            "{message}"
        );
    }
    assert!(journal.interrupt().is_empty());
    Ok(())
}

#[test]
fn worker_lifecycle_records_never_become_actions_or_replayed_instructions() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut journal = store(root.path());
    journal.begin(&target(), "check", Mode::Goal, 0, &Session::default())?;
    let observer = journal.recorder();
    observer.observe("qa", &Event::Start("PRIVATE assignment"))?;
    observer.observe("qa", &Event::WorkerFailed("PRIVATE diagnostic"))?;
    observer.observe("qa", &Event::Done)?;
    observer.observe("qa", &Event::Start("PRIVATE retry"))?;
    observer.observe("qa", &Event::Done)?;
    let contents = payload(&journal)?;
    assert_eq!(contents.matches("qa · worker started").count(), 2);
    assert_eq!(contents.matches("qa · worker failed").count(), 1);
    assert_eq!(contents.matches("qa · worker finished").count(), 1);
    assert!(!contents.contains("PRIVATE"));
    assert!(journal.interrupt().is_empty());
    let saved = journal.load("latest")?;
    assert_eq!(saved.recovery, 0);
    assert!(saved.turns[0].actions.is_empty() && saved.state.messages.is_empty());
    assert_eq!(saved.turns[0].details().count(), 4);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn long_response_activity_is_bounded_content_free_and_never_replayed() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let mut journal = store(temp.path());
    journal.begin(&target(), "inspect", Mode::Goal, 0, &Session::default())?;
    let observer = journal.recorder();
    let start_len = payload(&journal)?.len();
    observer.observe("lead", &Event::Thinking("PRIVATE analysis"))?;
    let first_len = payload(&journal)?.len();
    assert!(first_len > start_len);
    for _ in 0..500 {
        observer.observe("lead", &Event::Delta("PRIVATE partial answer"))?;
    }
    tokio::time::advance(std::time::Duration::from_secs(14)).await;
    observer.observe("lead", &Event::Delta("PRIVATE"))?;
    assert_eq!(payload(&journal)?.len(), first_len);
    tokio::time::advance(std::time::Duration::from_secs(1)).await;
    observer.observe(
        "lead",
        &Event::Preparing(rupi::ToolProgress {
            name: "PRIVATE tool",
            bytes: 18,
            added: 18,
        }),
    )?;
    let text = payload(&journal)?;
    assert_eq!(text.matches("lead · model response activity").count(), 2);
    assert!(!text.contains("PRIVATE"));
    assert!(journal.load("latest")?.turns[0].active);
    assert!(journal.interrupt().is_empty());
    let saved = journal.load("latest")?;
    assert!(saved.turns[0].actions.is_empty() && saved.state.messages.is_empty());
    assert_eq!(saved.recovery, 0);
    assert_eq!(saved.turns[0].details().count(), 1);
    // A late event from a cancelled turn cannot pollute its successor.
    journal.begin(&target(), "second", Mode::Chat, 0, &saved.state)?;
    let len = payload(&journal)?.len();
    tokio::time::advance(std::time::Duration::from_secs(15)).await;
    observer.observe("lead", &Event::Delta("stale"))?;
    assert_eq!(payload(&journal)?.len(), len);
    Ok(())
}

#[test]
fn interrupted_background_launch_does_not_claim_the_command_passed() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut log = store(dir.path());
    log.begin(&target(), "build", Mode::Chat, 0, &Session::default())?;
    let recorder = log.recorder();
    for (background, command, content) in [
        (
            true,
            "make test",
            "Started background shell #3. Completion will be reported.",
        ),
        (false, "pwd", "/tmp"),
    ] {
        let call = Call {
            id: command.into(),
            name: "bash".into(),
            args: serde_json::json!({"command":command,"background":background}),
        };
        recorder.observe("lead", &Event::Tool(&call))?;
        recorder.observe(
            "lead",
            &Event::Result(&ToolResult::from_call(&call, Ok(content.into()))),
        )?;
    }
    let actions = log.interrupt();
    assert_eq!(actions, log.load("latest")?.turns[0].actions);
    assert!(
        actions[0].contains("Started background shell #3"),
        "{actions:?}"
    );
    assert!(!actions[0].contains("exit 0"));
    assert!(actions[1].contains("exit 0"));
    Ok(())
}

#[test]
fn resume_keeps_last_chosen_model_in_one_journal() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let mut log = store(temp.path());
    let state = Session::default();
    let mut next = target();
    next.label = "local/new".into();
    for model in [target(), next.clone()] {
        log.begin(&model, "prompt", Mode::Chat, 0, &state)?;
        log.finish(&state, "ok", AnswerKind::Reply, vec![])?;
    }
    log.save_queue(Some(vec![("later".into(), Mode::Chat)]))?;
    let entries = log.list()?;
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].target.label, next.label);
    let saved = log.load("latest")?;
    assert_eq!(saved.target.label, next.label);
    assert_eq!(saved.turns.len(), 2);
    Ok(())
}
#[test]
fn unfinished_first_record_cannot_hide_a_resumable_session() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let mut log = store(temp.path());
    let state = Session::default();
    log.begin(&target(), "valid", Mode::Chat, 0, &state)?;
    log.finish(&state, "ok", AnswerKind::Reply, vec![])?;
    let id = log.id().unwrap().to_owned();
    log.reset();
    let mut file = legacy(&log, "0000000000001234")?;
    writeln!(
        file,
        r#"{{"type":"prompt","prompt":"partial","mode":"chat","images":0}}"#
    )?;
    let len = file.metadata()?.len();
    file.set_len(len - 1)?;
    let entries = log.list()?;
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].id, id);
    assert_eq!(log.load("latest")?.turns[0].prompt, "valid");
    assert_eq!(file.metadata()?.len(), len - 1);
    Ok(())
}

#[test]
fn interrupted_swarm_has_the_same_bounded_history_live_and_after_another_turn() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let mut log = store(temp.path());
    let mut state = Session::default();
    log.begin(&target(), "make files", Mode::Swarm, 0, &state)?;
    let recorder = log.recorder();
    for n in 0..=RECENT_ACTIONS {
        let call = Call {
            id: n.to_string(),
            name: "write".into(),
            args: serde_json::json!({"path":format!("file-{n}.txt"),"content":"private"}),
        };
        recorder.observe("worker", &Event::Tool(&call))?;
        recorder.observe(
            "worker",
            &Event::Result(&ToolResult::from_call(&call, Ok("Wrote 7 bytes".into()))),
        )?;
    }
    remember_interruption(&mut state, "make files", &log.interrupt(), &[]);
    let [Message::User(_), Message::Assistant(note)] = &state.messages[..] else {
        panic!()
    };
    assert_eq!(note.text.matches("worker").count(), RECENT_ACTIONS);
    assert!(!note.text.contains("file-0.txt") && !note.text.contains("private"));
    assert_eq!(
        serde_json::to_value(&state.messages)?,
        serde_json::to_value(log.load("latest")?.state.messages)?
    );
    log.begin(&target(), "continue", Mode::Chat, 0, &state)?;
    state.messages.push(Message::User("continue".into()));
    state.messages.push(Message::Assistant(Reply {
        text: "done".into(),
        ..Default::default()
    }));
    log.finish(&state, "done", AnswerKind::Reply, vec![])?;
    let saved = log.load("latest")?;
    assert_eq!(saved.turns[0].actions.len(), RECENT_ACTIONS + 1);
    assert_eq!(
        serde_json::to_value(state.messages)?,
        serde_json::to_value(saved.state.messages)?
    );
    Ok(())
}

#[test]
fn resume_replays_only_complete_exchanges_and_omits_blobs() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let mut log = store(temp.path());
    let mut state = Session::default();
    log.begin(&target(), "review", Mode::Swarm, 1, &state)?;
    state.messages.extend([
        Message::user(
            "review",
            vec![Image::new("image/png", b"secret attachment")?],
        ),
        Message::Assistant(Reply {
            calls: vec![Call {
                id: "1".into(),
                name: "read".into(),
                args: serde_json::json!({"path":"src/lib.rs"}),
            }],
            reasoning: "private thoughts".into(),
            ..Default::default()
        }),
        Message::Results(vec![ToolResult {
            id: "1".into(),
            name: "read".into(),
            content: "code".into(),
            error: false,
        }]),
        Message::Assistant(Reply {
            text: "done".into(),
            ..Default::default()
        }),
    ]);
    state.todos.push(Todo {
        step: "check".into(),
        status: Status::Completed,
    });
    state.posts.push(Post {
        from: "helper".into(),
        to: Some("lead".into()),
        message: "ok".into(),
    });
    log.finish(&state, "done", AnswerKind::Reply, vec![])?;
    let id = log.list()?.remove(0).id;
    let path = temp.path().join("logs/sessions.sqlite3");
    let bytes = payload(&log)?;
    assert!(!bytes.contains("private thoughts") && !bytes.contains("c2VjcmV0"));
    assert_eq!(
        std::fs::metadata(&path)?.permissions().mode() & 0o777,
        0o600
    );
    let mut other = store(temp.path());
    let saved = other.load("latest")?;
    assert_eq!(saved.state.messages.len(), 4);
    assert!(matches!(&saved.state.messages[0], Message::User(s) if s.contains("omitted")));
    assert_eq!(saved.state.todos.len(), 1);
    assert_eq!(saved.state.posts[0].message, "ok");
    assert_eq!(saved.turns[0].answer.as_deref(), Some("done"));
    let mut state = other.resume(saved);
    other.begin(&target(), "again", Mode::Chat, 0, &state)?;
    state.messages.push(Message::User("again".into()));
    state.messages.push(Message::Assistant(Reply {
        text: "yes".into(),
        ..Default::default()
    }));
    other.finish(&state, "yes", AnswerKind::Reply, vec![])?;
    let saved = log.load(&id)?;
    assert_eq!(saved.state.messages.len(), 6);
    assert_eq!(saved.state.posts.len(), 1);
    assert_eq!(saved.turns.len(), 2);
    assert_eq!(
        log.prompts()?,
        [("again".into(), None), ("review".into(), None)]
    );
    assert_eq!(log.list()?.len(), 1);
    assert!(log.load("../forbidden").is_err());
    let other_project = Journal::new(temp.path().join("logs"), temp.path().join("other"));
    assert!(other_project.load(&id).is_err());
    assert!(other_project.list()?.is_empty());
    Ok(())
}
#[test]
fn prompt_recall_budgets_the_prompt_independently_of_waiting_turns() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let mut log = store(temp.path());
    let state = Session::default();
    let long = "λ".repeat(40_000);
    log.begin_with_queue(
        &target(),
        Prompt::plain("short prompt", Mode::Chat),
        0,
        &state,
        Some(vec![(long.clone(), Mode::Chat)]),
    )?;
    log.finish(&state, "ok", AnswerKind::Reply, vec![])?;
    log.begin(&target(), &long, Mode::Chat, 0, &state)?;
    log.finish(&state, "done", AnswerKind::Reply, vec![])?;
    assert_eq!(log.prompts()?, [("short prompt".into(), None)]);
    Ok(())
}

#[test]
fn queue_and_prompt_writers_agree_about_torn_tails_and_competing_writers() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let mut writer = store(temp.path());
    let mut other = store(temp.path());
    let state = Session::default();
    writer.begin(&target(), "work", Mode::Chat, 0, &state)?;
    other.resume(other.load("latest")?);
    assert!(other.save_queue(None).is_err());
    writer.finish(&state, "done", AnswerKind::Reply, vec![])?;
    assert!(other.save_queue(None).is_err());
    let id = writer.id().unwrap().to_owned();
    let mut file = legacy(&writer, "0000000000004321")?;
    file.write_all(br#"{"type":"prompt","prompt":"partial"}"#)?;
    assert_eq!(other.prompts()?, [("work".into(), None)]);
    other.resume(other.load(&id)?);
    other.save_queue(Some(vec![("later".into(), Mode::Chat)]))?;
    let saved = writer.load(&id)?;
    assert_eq!(saved.waiting, Some(vec![("later".into(), Mode::Chat)]));
    assert_eq!(saved.turns.len(), 1);
    assert_eq!(saved.cursor.revision, 3);
    assert!(saved.cursor.legacy.is_none());
    Ok(())
}

#[test]
fn closing_a_turn_releases_its_lock_while_a_callback_still_holds_the_log() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut journal = store(root.path());
    let state = Session::default();
    for interrupted in [false, true] {
        journal.begin(&target(), "work", Mode::Chat, 0, &state)?;
        // A capture callback may still be compressing a response outside the mutex.
        let callback = journal.pending.as_ref().unwrap().log.clone();
        assert!(journal.fork(root.path().into(), "busy").is_err());
        if interrupted {
            journal.interrupt();
        } else {
            journal.finish(&state, "done", AnswerKind::Reply, vec![])?;
        }
        journal.fork(root.path().into(), "copy")?;
        assert!(
            callback
                .lock()
                .unwrap()
                .checkpoint(&Record::Correction {
                    text: "late".into(),
                })
                .is_err()
        );
    }
    Ok(())
}

#[test]
fn interruption_and_competing_writer_are_recoverable() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let mut a = store(temp.path());
    let mut b = store(temp.path());
    let state = Session::default();
    a.begin(&target(), "in progress", Mode::Chat, 0, &state)?;
    let entry = b.load("latest")?;
    assert!(entry.turns[0].answer.is_none());
    b.resume(entry);
    assert!(b.begin(&target(), "busy", Mode::Chat, 0, &state).is_err());
    a.finish(&state, "finished", AnswerKind::Reply, vec![])?;
    assert!(b.begin(&target(), "stale", Mode::Chat, 0, &state).is_err());
    a.begin(&target(), "interrupted", Mode::Chat, 0, &state)?;
    drop(a);
    let id = b.list()?.remove(0).id;
    let saved = b.load("latest")?;
    assert_eq!(saved.turns.len(), 2);
    assert_eq!(saved.turns[1].prompt, "interrupted");
    b.resume(saved);
    b.begin(&target(), "recovered", Mode::Chat, 0, &state)?;
    b.finish(&state, "done", AnswerKind::Reply, vec![])?;
    assert_eq!(b.load(&id)?.turns.len(), 3);
    b.reset();
    b.begin(&target(), "new conversation", Mode::Chat, 0, &state)?;
    assert_eq!(b.list()?.len(), 2);
    Ok(())
}

#[tokio::test]
async fn shell_paths_follow_the_current_call_even_when_workers_reuse_an_id() -> Result<()> {
    let root = tempfile::tempdir()?;
    let workspace = root.path().join("work");
    fs::create_dir(&workspace)?;
    let mut journal = Journal::new(root.path().join("logs"), workspace.clone());
    journal.begin(&target(), "implement", Mode::Swarm, 0, &Session::default())?;
    let log = journal.recorder();
    let call = Call {
        id: "reused".into(),
        name: "bash".into(),
        args: serde_json::json!({"command":"build"}),
    };
    let complete = ToolResult::from_call(&call, Ok(String::new()));
    for (who, path) in [("dev", "first"), ("test", "second")] {
        log.observe(who, &Event::Tool(&call))?;
        log.shell_boundary(who, &call, ShellPhase::Before).await;
        fs::write(workspace.join(path), "fixture")?;
        log.shell_boundary(who, &call, ShellPhase::After).await;
    }
    let second = log.observe("test", &Event::Result(&complete))?.unwrap();
    assert!(second.contains("Added second") && !second.contains("first"));

    // The first assignment ended before its result was delivered. This
    // assignment gets a fresh tool call but no permission to start a shell.
    log.observe("dev", &Event::Tool(&call))?;
    let denied = ToolResult::from_call(&call, Err(anyhow::anyhow!("denied")));
    assert_eq!(log.observe("dev", &Event::Result(&denied))?, None);
    let summaries = journal.interrupt();
    assert!(summaries[0].contains("Added second"));
    assert!(summaries[1].contains("denied") && !summaries[1].contains("Added"));
    Ok(())
}

#[test]
fn recovery_keeps_test_counts_and_action_time_without_reinterpreting_the_exit_status() -> Result<()>
{
    let root = tempfile::tempdir()?;
    let mut journal = store(root.path());
    journal.begin(&target(), "test", Mode::Chat, 0, &Session::default())?;
    let log = journal.recorder();
    let call = Call {
        id: "build".into(),
        name: "bash".into(),
        args: serde_json::json!({"command":"run-tests | tail"}),
    };
    for (output, expected) in [
        (
            "100% tests passed out of 32",
            "CTest reported 32 total, 0 failed",
        ),
        (
            "private output\n100% tests passed, 0 tests failed out of 32\n",
            "CTest reported 32 total, 0 failed",
        ),
        (
            "75% tests passed, 1 tests failed out of 4\n",
            "CTest reported 4 total, 1 failed",
        ),
        (
            "[  PASSED  ] 11 tests.\n[  SKIPPED ] 1 test, listed below:\n[  SKIPPED ] private.name\n[  FAILED  ] 2 tests, listed below:",
            "GoogleTest reported 11 passed, 2 failed, 1 skipped",
        ),
        (
            "test result: ok. 21 passed; 0 failed; 2 ignored; 0 measured; 0 filtered out; finished in 0.01s",
            "Rust tests reported 21 passed, 0 failed, 2 ignored",
        ),
        ("No tests were found!!!", "CTest reported no tests"),
    ] {
        log.observe("lead", &Event::Tool(&call))?;
        let result = ToolResult::from_call(&call, Ok(output.into()));
        let recap = log
            .observe("lead", &Event::Result(&result))?
            .unwrap_or_default();
        assert!(recap.contains(expected), "{output:?} => {recap:?}");
        assert_eq!(result.content, output);
        let saved = journal.load("latest")?;
        let action = saved.turns[0].actions.last().unwrap();
        assert!(
            action.contains("exit 0") && action.contains(expected) && action.contains(" UTC"),
            "{action}"
        );
        assert!(!action.contains("private"));
    }
    let live = journal.interrupt();
    let saved = journal.load("latest")?;
    assert_eq!(live, saved.turns[0].actions);
    let Some(Message::Assistant(recovery)) = saved.state.messages.last() else {
        panic!()
    };
    assert!(
        recovery.text.contains("32 total, 0 failed")
            && recovery.text.contains("Check the current files")
    );
    Ok(())
}

#[test]
fn legacy_and_explicit_mode_recall_agree_in_workspace_history_and_replay() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let log = store(temp.path());
    let mut file = legacy(&log, "0000000000001234")?;
    writeln!(
        file,
        r#"{{"type":"prompt","mode":"goal","images":0,"prompt":"implicit","explicit":false}}"#
    )?;
    for row in [
        r#"{"type":"prompt","mode":"goal","images":0,"prompt":"legacy"}"#,
        r#"{"type":"prompt","mode":"chat","images":0,"prompt":"/goal literal"}"#,
        r#"{"type":"prompt","mode":"chat","images":0,"prompt":"once","explicit":true}"#,
    ] {
        writeln!(file, "{row}")?;
    }
    let expected = [
        ("once".to_owned(), Some(Mode::Chat)),
        ("/goal literal".to_owned(), None),
        ("legacy".to_owned(), Some(Mode::Goal)),
        ("implicit".to_owned(), None),
    ];
    assert_eq!(log.prompts()?, expected);
    let turns = log.load("latest")?.turns;
    assert_eq!(
        turns
            .into_iter()
            .rev()
            .map(|t| (t.prompt, t.command))
            .collect::<Vec<_>>(),
        expected
    );
    Ok(())
}

#[test]
fn a_legacy_action_without_a_clock_or_test_summary_stays_faithful() -> Result<()> {
    let mut replay = replay::Replay::default();
    replay.apply(serde_json::from_str(
        r#"{"type":"prompt","mode":"chat","images":0,"prompt":"test"}"#,
    )?)?;
    replay.apply(serde_json::from_str(
        r#"{"type":"action","summary":"lead · bash · exit 0"}"#,
    )?)?;
    assert_eq!(
        replay.unfinished().unwrap().actions,
        ["lead · bash · exit 0"]
    );
    Ok(())
}

#[test]
fn canceling_a_pending_shell_scan_keeps_the_skipped_action() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut journal = store(dir.path());
    journal.begin(&target(), "run", Mode::Chat, 0, &Session::default())?;
    let log = journal.recorder();
    let call = Call {
        id: "id".into(),
        name: "bash".into(),
        args: serde_json::json!({"command":"build"}),
    };
    log.observe("lead", &Event::Tool(&call))?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .max_blocking_threads(1)
        .build()?;
    runtime.block_on(async {
        // Hold the blocking lane so steering cancels a scan already in flight.
        let (release, held) = tokio::sync::oneshot::channel::<()>();
        let occupied = tokio::task::spawn_blocking(move || held.blocking_recv());
        tokio::select! {
            biased;
            _ = log.shell_boundary("lead", &call, ShellPhase::Before) => panic!("scan should be pending"),
            _ = std::future::ready(()) => (),
        }
        release.send(()).unwrap();
        occupied.await.unwrap().unwrap();
    });
    let skipped = ToolResult::from_call(
        &call,
        Err(anyhow::anyhow!(
            "Skipped before execution due to user steering"
        )),
    );
    log.observe("lead", &Event::Result(&skipped))?;
    let actions = journal.interrupt();
    assert!(
        actions.len() == 1 && actions[0].contains("Skipped before execution"),
        "{actions:?}"
    );
    Ok(())
}

#[test]
fn sqlite_migrates_only_complete_legacy_records_without_modifying_the_original() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let mut log = store(temp.path());
    let id = "0000000000004567";
    let mut file = legacy(&log, id)?;
    writeln!(
        file,
        r#"{{"type":"prompt","mode":"goal","images":0,"prompt":"legacy"}}"#
    )?;
    file.write_all(b"{\"type\":")?;
    let path = log.dir.join(format!("{id}.jsonl"));
    let bytes = std::fs::read(&path)?;
    let state = log.resume(log.load_for_resume(id)?);
    log.begin(&target(), "second", Mode::Chat, 0, &state)?;
    log.finish(&state, "done", AnswerKind::Reply, vec![])?;
    assert_eq!(std::fs::read(&path)?, bytes);
    assert_eq!(log.list()?.len(), 1);
    assert_eq!(log.load(id)?.turns.len(), 2);
    assert_eq!(log.prompts()?.len(), 2);
    Ok(())
}

#[test]
fn sqlite_parallel_conversations_are_independent_and_preserve_worker_reasoning_on_fork()
-> Result<()> {
    let temp = tempfile::tempdir()?;
    let mut a = store(temp.path());
    let mut b = store(temp.path());
    let session = Session::default();
    a.begin(&target(), "first", Mode::Swarm, 0, &session)?;
    b.begin(&target(), "second", Mode::Goal, 0, &session)?;
    a.recorder().inferred(
        "tester",
        &Reply {
            reasoning: "testing plan".into(),
            reasoning_tokens: Some(14),
            ..Default::default()
        },
    )?;
    b.finish(&session, "ok", AnswerKind::Reply, vec![])?;
    assert!(b.load_for_resume(a.id().unwrap()).is_err());
    a.interrupt();
    let child = a.fork(temp.path().into(), "fork")?;
    let saved = child.load(child.id().unwrap())?;
    assert!(child.reasoning(&saved)?[&1][0].contains("testing plan"));
    assert!(child.reasoning(&saved)?[&1][0].contains("14 tokens"));
    assert!(b.reasoning(&b.load(b.id().unwrap())?)?.is_empty());
    assert_eq!(a.list()?.len(), 3);
    Ok(())
}

#[test]
fn sqlite_first_writers_can_start_concurrently() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let gate = std::sync::Barrier::new(6);
    std::thread::scope(|scope| {
        let mut joins = vec![];
        for _ in 0..6 {
            joins.push(scope.spawn(|| -> Result<()> {
                let mut log = store(temp.path());
                gate.wait();
                log.begin(&target(), "task", Mode::Chat, 0, &Session::default())?;
                let trace = log.trace().unwrap();
                let body = serde_json::json!({
                    "messages": [{"role":"user","content":"identical".repeat(2048)}]
                });
                for _ in 0..8 {
                    let (_, finish) = trace.begin("lead", "http://localhost", "messages", &body)?;
                    finish(rupi::http::Exchange {
                        state: "completed",
                        status: Some(200),
                        ..Default::default()
                    });
                }
                log.finish(&Session::default(), "done", AnswerKind::Reply, vec![])?;
                Ok(())
            }));
        }
        for join in joins {
            join.join().unwrap()?;
        }
        Ok::<_, anyhow::Error>(())
    })?;
    assert_eq!(store(temp.path()).list()?.len(), 6);
    let db = store(temp.path()).database()?.unwrap();
    let count: usize = db.query_row(
        "SELECT count(*) FROM requests WHERE state='completed'",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(count, 48);
    Ok(())
}

#[test]
fn recorded_requests_intern_repeated_text_and_copy_to_forks() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut log = store(root.path());
    log.begin(&target(), "profile", Mode::Chat, 0, &Session::default())?;
    let trace = log.trace().unwrap();
    let body = serde_json::json!({"system":"stable","tools":[{"name":"read"}],"messages":[{"role":"user","content":"x".repeat(40*1024)}]});
    for _ in 0..100 {
        let (_, finish) = trace.begin("lead", "http://localhost", "messages", &body)?;
        finish(rupi::http::Exchange {
            state: "completed",
            status: Some(200),
            bytes: b"{}".to_vec(),
            ..Default::default()
        });
    }
    log.interrupt();
    let child = log.fork(root.path().to_owned(), "copy")?;
    let db = log.database()?.unwrap();
    assert_eq!(
        db.query_row("SELECT count(*) FROM fragments", [], |r| r
            .get::<_, usize>(0))?,
        3
    );
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM requests WHERE session_id=?",
            [child.id().unwrap()],
            |r| r.get::<_, usize>(0)
        )?,
        100
    );
    let stored: usize = db.query_row(
        "SELECT sum(length(data))+(SELECT sum(length(body)) FROM requests) FROM fragments",
        [],
        |r| r.get(0),
    )?;
    assert!(stored < 64 * 1024);
    let copied: usize = db.query_row(
        "SELECT count(*) FROM request_metrics WHERE session_id=?",
        [child.id().unwrap()],
        |r| r.get(0),
    )?;
    assert_eq!(copied, 100);
    let data: String = db.query_row(
        "SELECT body FROM requests WHERE session_id=? LIMIT 1",
        [child.id().unwrap()],
        |r| r.get(0),
    )?;
    assert_eq!(capture::expand(&db, &data)?, body);
    Ok(())
}

#[test]
fn older_sqlite_usage_survives_upgrade_without_guessing_a_request_number() -> Result<()> {
    for version in [1, 2] {
        let root = tempfile::tempdir()?;
        let mut journal = store(root.path());
        fs::create_dir_all(&journal.dir)?;
        let db = rusqlite::Connection::open(journal.dir.join("sessions.sqlite3"))?;
        db.execute_batch(
            "CREATE TABLE inferences (
                 id INTEGER PRIMARY KEY, session_id TEXT, turn INTEGER, agent TEXT,
                 input_tokens INTEGER, output_tokens INTEGER, reasoning_tokens INTEGER, reasoning TEXT
             );
             INSERT INTO inferences VALUES(1,'old',1,'lead',5,3,2,'old reasoning');"
        )?;
        db.pragma_update(None, "user_version", version)?;
        drop(db);
        journal.begin(&target(), "new", Mode::Chat, 0, &Session::default())?;
        let db = journal.database()?.unwrap();
        let row: (String, Option<i64>) = db.query_row(
            "SELECT reasoning,request_seq FROM inferences WHERE session_id='old'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        assert_eq!(row, ("old reasoning".into(), None));
    }
    Ok(())
}
