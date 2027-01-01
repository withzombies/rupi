use super::*;
use tokio::time::{Duration, timeout};

#[tokio::test]
async fn log_retention_is_bounded_and_revocable() -> Result<()> {
    let d = tempfile::tempdir()?;
    let jobs = ShellJobs::default();
    jobs.retain_logs(true);
    let id = jobs.start(
        Workspace::new(d.path())?,
        "printf '%060000d' 1; echo NEEDLE; head -c 4300000 /dev/zero",
        10,
    )?;
    timeout(Duration::from_secs(8), jobs.completion("lead")).await?;
    let hit = jobs.log(&id, "NEEDLE", 0)?;
    assert!(hit.contains("capped") && hit.contains("NEEDLE"));
    assert!(jobs.log(&id, "", 60000)?.contains("NEEDLE"));
    jobs.retain_logs(false);
    assert!(jobs.log(&id, "", 0).is_err());
    Ok(())
}
#[tokio::test]
async fn status_and_both_notifications_agree_even_when_output_looks_like_a_status() -> Result<()> {
    let root = tempfile::tempdir()?;
    let jobs = ShellJobs::default();
    for (cmd, state) in [
        ("echo failed", "completed"),
        ("echo completed; exit 2", "failed"),
    ] {
        let id = jobs.start(Workspace::new(root.path())?, cmd, 5)?;
        let model = jobs.clone();
        let report = timeout(Duration::from_secs(5), model.wait(&id, 4, "lead")).await??;
        let outcomes = jobs.outcomes();
        let latest = outcomes.last().unwrap();
        assert_eq!((&latest.0, latest.1, &latest.2), (&id, state, &report));
        assert_eq!(jobs.status(&id)?, report);
        assert_eq!(jobs.notifications(), std::slice::from_ref(&report));
        assert_eq!(jobs.messages("lead"), [report]);
        assert!(model.messages("lead").is_empty());
        assert!(jobs.notifications().is_empty());
    }
    Ok(())
}

#[tokio::test]
async fn job_status_and_delivery_are_independent_and_bounded() -> Result<()> {
    let d = tempfile::tempdir()?;
    let jobs = ShellJobs::default();
    let ws = Workspace::new(d.path())?;
    let id = jobs.start(
        ws.clone(),
        "printf '%070000d' 3; echo diagnostic >&2; exit 7",
        5,
    )?;
    timeout(Duration::from_secs(4), jobs.completion("lead")).await?;
    let notices = jobs.notifications();
    assert_eq!(notices.len(), 1);
    assert!(notices[0].contains("exit status: 7") && notices[0].contains("diagnostic"));
    assert!(notices[0].len() < 1500);
    assert!(jobs.notifications().is_empty());
    assert_eq!(jobs.messages("lead"), notices);
    assert!(jobs.messages("lead").is_empty());
    let report = jobs.status(&id)?;
    assert!(report.contains("truncated") && report.ends_with("diagnostic\n"));
    assert!(jobs.status("#missing").is_err());
    let id2 = jobs.start(ws, "printf done", 5)?;
    assert!(jobs.wait(&id2, 3, "lead").await?.ends_with("done"));
    assert!(jobs.messages("lead").is_empty());
    assert_eq!(jobs.notifications().len(), 1);
    Ok(())
}

#[tokio::test]
async fn dropping_an_uncommitted_status_read_keeps_the_result() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let jobs = ShellJobs::default();
    let id = jobs.start(Workspace::new(dir.path())?, "echo finished", 5)?;
    let turn = jobs.clone();
    assert!(turn.wait(&id, 5, "lead").await?.ends_with("finished\n"));
    assert!(!turn.pending("lead"));
    assert!(turn.messages("lead").is_empty());
    assert_eq!(turn.notifications().len(), 1);
    drop(turn);
    assert!(jobs.pending("lead"));
    assert_eq!(jobs.messages("lead").len(), 1);
    assert!(jobs.notifications().is_empty());
    assert!(jobs.clone().messages("lead").is_empty());
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_background_job_accepts_deadline_changes_and_cancellation_immediately() -> Result<()> {
    let d = tempfile::tempdir()?;
    let jobs = ShellJobs::default();
    let id = jobs.start(Workspace::new(d.path())?, "touch must-not-run", 120)?;
    // No yield between returning the ID and controlling the command.
    let control = jobs.control(&id)?;
    control.set_remaining(45)?;
    assert!(control.remaining().as_secs() <= 45);
    let running = jobs.status(&id)?;
    assert!(running.contains("45s left"), "{running}");
    jobs.stop(&id)?;
    assert!(jobs.stop(&id).is_err());
    assert!(control.set_remaining(60).is_err());
    assert!(jobs.control(&id).is_err());
    let status = timeout(Duration::from_secs(5), jobs.wait(&id, 3, "lead")).await??;
    assert!(status.contains("stopped by user"), "{status}");
    assert_eq!(jobs.outcomes()[0].1, "failed");
    assert!(!d.path().join("must-not-run").exists());
    Ok(())
}

#[tokio::test]
async fn running_job_has_live_output_and_cancels_on_last_drop() -> Result<()> {
    let d = tempfile::tempdir()?;
    let jobs = ShellJobs::default();
    let id = jobs.start(Workspace::new(d.path())?, "printf marker; sleep 30", 30)?;
    let control = timeout(Duration::from_secs(4), async {
        loop {
            if let Ok(c) = jobs.control(&id)
                && c.recent() == "marker"
            {
                break c;
            }
            tokio::task::yield_now().await;
        }
    })
    .await?;
    let another = jobs.clone();
    drop(jobs);
    assert!(another.status(&id)?.ends_with("\nmarker"));
    assert!(another.status("")?.contains("running"));
    drop(another);
    timeout(Duration::from_secs(2), control.finished()).await?;
    Ok(())
}

#[tokio::test]
async fn foreground_and_background_logs_share_ids_but_not_a_retention_queue() -> Result<()> {
    let root = tempfile::tempdir()?;
    let ws = Workspace::new(root.path())?;
    let jobs = ShellJobs::default();
    let (control, command) = ws.prepare_bash("printf one")?;
    assert!(jobs.capture(&control).is_none());
    assert_eq!(jobs.status("")?, "No background shells");
    jobs.retain_logs(true);
    assert_eq!(jobs.capture(&control).as_deref(), Some("#1"));
    command.await?;
    let id = jobs.start(ws.clone(), "printf two", 5)?;
    assert_eq!(id, "#2");
    assert!(jobs.wait(&id, 5, "lead").await?.ends_with("two"));
    assert!(jobs.log("#1", "", 0)?.ends_with("one"));
    assert!(jobs.log("#2", "", 0)?.ends_with("two"));
    assert!(jobs.status("#1").is_err());
    for n in 3..=10 {
        let (control, _command) = ws.prepare_bash("never executed")?;
        assert_eq!(jobs.capture(&control), Some(format!("#{n}")));
    }
    assert_eq!(
        jobs.log("", "", 0)?,
        "Retained logs · #3 #4 #5 #6 #7 #8 #9 #10"
    );
    assert!(jobs.log("#2", "", 0).is_err());
    assert!(jobs.status("#2")?.ends_with("two"));
    jobs.retain_logs(false);
    jobs.retain_logs(true);
    assert_eq!(jobs.log("", "", 0)?, "No retained logs yet");
    assert_eq!(jobs.start(ws, "printf more", 5)?, "#11");
    assert!(jobs.wait("#11", 5, "lead").await?.ends_with("more"));
    Ok(())
}

#[tokio::test]
async fn a_full_table_rejects_launches_before_claiming_an_id_or_starting_a_process() -> Result<()> {
    let root = tempfile::tempdir()?;
    let ws = Workspace::new(root.path())?;
    let jobs = ShellJobs::default();
    for n in 1..=16 {
        let id = jobs.start(ws.clone(), "touch unexpected", 10)?;
        assert_eq!(id, format!("#{n}"));
    }
    assert!(jobs.start(ws.clone(), "touch unexpected", 10).is_err());
    assert_eq!(jobs.running(), 16);
    assert!(
        jobs.outcomes()
            .iter()
            .all(|(_, state, _)| *state == "unfinished")
    );
    for n in 1..=16 {
        jobs.stop(&format!("#{n}"))?;
    }
    assert!(jobs.status("")?.contains("stopping"));
    for n in 1..=16 {
        let status = jobs.wait(&format!("#{n}"), 5, "lead").await?;
        assert!(status.contains("failed"), "{status}");
    }
    assert!(!root.path().join("unexpected").exists());
    assert!(jobs.messages("lead").is_empty());
    for n in 17..=RETAINED_JOBS + 3 {
        let id = jobs.start(ws.clone(), "touch unexpected", 10)?;
        assert_eq!(id, format!("#{n}"));
        jobs.stop(&id)?;
        assert!(jobs.wait(&id, 5, "lead").await?.contains("failed"));
    }
    assert!(jobs.status("#3").is_err());
    assert!(jobs.status("#4").is_ok());
    assert_eq!(jobs.outcomes().len(), RETAINED_JOBS);
    assert!(jobs.messages("lead").is_empty());
    assert!(jobs.delivered.lock().unwrap().len() <= RETAINED_JOBS);
    assert!(!root.path().join("unexpected").exists());
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn background_deadlines_follow_the_workspace_once_at_launch() -> Result<()> {
    let root = tempfile::tempdir()?;
    let ws = Workspace::new(root.path())?;
    let jobs = ShellJobs::default();
    let launch = |seconds| jobs.start(ws.clone(), "touch unexpected", seconds);
    let unlimited = launch(0)?;
    ws.set_bash_timeout(Some(1200))?;
    let default = launch(0)?;
    let capped = launch(3600)?;
    let shorter = launch(60)?;
    ws.set_bash_timeout(None)?;
    for (id, seconds) in [
        (unlimited, None),
        (default, Some(1200)),
        (capped, Some(1200)),
        (shorter, Some(60)),
    ] {
        let control = jobs.control(&id)?;
        assert_eq!(
            control.time_left(),
            seconds.map(Duration::from_secs),
            "{id}"
        );
        jobs.stop(&id)?;
        assert!(control.clear_timeout().is_err());
    }
    for n in 1..=4 {
        assert!(
            jobs.wait(&format!("#{n}"), 1, "lead")
                .await?
                .contains("stopped by user")
        );
    }
    assert!(!root.path().join("unexpected").exists());
    Ok(())
}

#[tokio::test]
async fn activity_snapshots_preserve_owner_identity_and_both_delivery_cursors() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let jobs = ShellJobs::default();
    let id = jobs.start_resolved(Workspace::new(dir.path())?, "echo test", 5, "review")?;
    let running = jobs.snapshots().pop().unwrap();
    assert_eq!(running.owner, "review");
    assert_eq!(running.control.command(), "echo test");
    timeout(Duration::from_secs(5), jobs.completion("review")).await?;
    let done = jobs.snapshots().pop().unwrap();
    assert_eq!(done.id, id);
    assert_eq!(done.success, Some(true));
    assert!(done.control.same_command(&running.control));
    assert!(jobs.messages("lead").is_empty());
    assert_eq!(jobs.messages("review").len(), 1);
    assert_eq!(jobs.notifications().len(), 1);
    Ok(())
}

#[tokio::test]
async fn a_slow_check_stays_unverified_until_it_passes_but_a_stopped_server_does_not() -> Result<()>
{
    let dir = tempfile::tempdir()?;
    let ws = Workspace::new(dir.path())?;
    let jobs = ShellJobs::default();
    jobs.track_failures();
    for command in ["sleep 0.2; exit 3", "sleep 30"] {
        let moved = jobs
            .foreground(
                ws.clone(),
                command.into(),
                0,
                |_| (),
                "tests",
                Duration::ZERO,
            )
            .await?;
        assert!(matches!(moved, Foreground::Moved(_, true)));
    }
    jobs.start_resolved(ws, "sleep 31", 0, "tests")?;
    assert!(jobs.stop_from_agent("#2", "other").is_err());
    jobs.stop_from_agent("#2", "tests")?;
    jobs.stop_from_agent("#3", "lead")?;
    for id in ["#1", "#2", "#3"] {
        timeout(Duration::from_secs(5), jobs.wait(id, 4, "lead")).await??;
    }
    let states = || jobs.outcomes().iter().map(|o| o.1).collect::<Vec<_>>();
    assert_eq!(states(), ["failed", "failed", "stopped"]);
    for command in ["sleep 0.2; exit 3", "sleep 30"] {
        jobs.resolve_failures(&crate::Call {
            id: "retry".into(),
            name: "bash".into(),
            args: serde_json::json!({"command":command}),
        });
    }
    assert_eq!(states(), ["resolved", "resolved", "stopped"]);
    Ok(())
}
