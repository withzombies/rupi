use super::*;

fn follow_up(name: &str, path: &str) -> Job {
    Job {
        name: name.into(),
        reuse_for: Some(path.into()),
        task: "continue".into(),
    }
}

#[test]
fn file_reuse_reserves_each_idle_worker_once_and_rejects_collisions_atomically() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let ws = Workspace::new(dir.path())?;
    let pool = Pool::default();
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
    let rejected = pool.submit(attempts, 2, Mode::Swarm).unwrap_err();
    assert!(rejected.to_string().contains("reuse dev"));
    assert!(!pool.active() && pool.state.lock().unwrap().jobs.is_empty());

    let started = pool.submit(vec![follow_up("one", "./lib.rs")], 2, Mode::Swarm)?;
    assert!(started.starts_with("Started dev.") && !started.contains("dev edited"));
    let fallback = pool.submit(vec![follow_up("two", "lib.rs")], 2, Mode::Swarm)?;
    assert!(fallback.starts_with("Started two."));
    Ok(())
}

#[test]
fn an_idle_reader_can_take_over_if_the_editor_loses_its_history() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let ws = Workspace::new(dir.path())?;
    let pool = Pool::default();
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
    let started = pool.submit(vec![follow_up("fresh", "src/lib.rs")], 1, Mode::Swarm)?;
    assert!(started.starts_with("Started check."), "{started}");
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
