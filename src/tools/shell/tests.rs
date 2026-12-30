use super::*;

#[tokio::test(start_paused = true)]
async fn expired_deadlines_do_not_start_a_process() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let ws = Workspace::new(dir.path())?;
    let supervisor = Supervision::new(30, "test")?;
    supervisor.control.set_remaining(2)?;
    tokio::time::advance(Duration::from_secs(2)).await;
    let error = supervisor
        .run(&ws, "touch unwanted", |_| {
            panic!("launched expired command")
        })
        .await
        .unwrap_err();
    assert!(error.to_string().contains("timed out before launch"));
    assert!(!dir.path().join("unwanted").exists());
    Ok(())
}

#[tokio::test]
async fn launcher_errors_are_returned_to_the_agent_and_close_progress_handles() {
    let dir = tempfile::tempdir().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let workspace = Workspace::new(dir.path()).unwrap();
    let mut launcher =
        crate::sandbox::shell(&workspace, &scratch.path().canonicalize().unwrap()).unwrap();
    // Emulate diagnostics printed before the usual script redirects stderr.
    launcher.arg("printf 'launcher diagnostic' >&2; exit 5");
    let mut handle = None;
    let message = Supervision::new(5, "test")
        .unwrap()
        .supervise(launcher, |control| handle = Some(control))
        .await
        .unwrap_err()
        .to_string();
    assert!(message.contains("launcher diagnostic"), "{message}");
    let handle = handle.unwrap();
    assert!(!handle.active());
    assert_eq!(handle.remaining(), Duration::ZERO);
    tokio::time::timeout(Duration::from_secs(1), handle.finished())
        .await
        .unwrap();
}

#[tokio::test(start_paused = true)]
async fn changing_a_deadline_counts_from_now_and_cancel_is_final() {
    let Supervision {
        control,
        changes: _changes,
    } = Supervision::new(60, "test").unwrap();
    tokio::time::advance(Duration::from_secs(45)).await;
    assert_eq!(control.elapsed(), Duration::from_secs(45));
    assert_eq!(control.remaining(), Duration::from_secs(15));
    control.set_remaining(120).unwrap();
    tokio::time::advance(Duration::from_secs(100)).await;
    assert_eq!(control.remaining(), Duration::from_secs(20));
    tokio::time::advance(Duration::from_millis(500)).await;
    assert_eq!(control.remaining_seconds(), 20);
    assert!(control.cancel());
    assert_eq!(control.remaining_seconds(), 0);
    assert!(!control.cancel());
    assert_eq!(control.remaining(), Duration::ZERO);
    assert!(control.set_remaining(10).is_err());
}

#[tokio::test]
async fn only_the_previewed_command_can_run_with_the_approved_deadline() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut ws = Workspace::new(dir.path())?;
    ws.set_shell_sandbox(false);
    ws.set_bash_timeout(Some(50))?;
    let args = serde_json::json!({"command": "printf approved"});
    let preview = ws.preview("bash", &args)?;
    ws.set_bash_timeout(Some(2))?;
    let result = ws
        .execute_checked("bash", &args, Some(preview), |control| {
            assert!(control.remaining_seconds() > 40);
        })
        .await?;
    assert_eq!(result, "approved");
    let preview = ws.preview("bash", &args)?;
    let result = ws
        .execute_checked(
            "bash",
            &serde_json::json!({"command": "touch changed"}),
            Some(preview),
            |_| {},
        )
        .await;
    assert!(result.is_err());
    assert!(!dir.path().join("changed").exists());
    let preview = ws.preview("bash", &args)?;
    ws.set_shell_sandbox(true);
    assert!(
        ws.execute_checked("bash", &args, Some(preview), |_| {})
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn command_exit_collects_buffered_output_without_waiting_for_other_writers() -> Result<()> {
    use std::os::unix::process::ExitStatusExt;
    use tokio::{io::AsyncWriteExt, net::UnixStream};
    let (mut writer, stdout) = UnixStream::pair()?;
    let (mut errors, stderr) = UnixStream::pair()?;
    writer.write_all(b"last line").await?;
    errors.write_all(b"diagnostic").await?;
    let output = Mutex::new(Output::default());
    let wait = std::future::ready(Ok(std::process::ExitStatus::from_raw(7 << 8)));
    let status = tokio::time::timeout(
        Duration::from_secs(1),
        collect(wait, stdout, stderr, &output),
    )
    .await??;
    assert_eq!(status.code(), Some(7));
    let text = output.into_inner().unwrap().finish();
    assert!(
        text.contains("last line") && text.contains("diagnostic"),
        "{text:?}"
    );
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn an_unlimited_shell_can_outlive_a_day_and_still_accept_a_live_deadline() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut ws = Workspace::new(root.path())?;
    ws.set_shell_sandbox(false);
    let (control, run) = ws.prepare_bash("sleep 30")?;
    tokio::pin!(run);
    for _ in 0..2 {
        tokio::select! {
            biased;
            result = &mut run => panic!("long test ended with {result:?}"),
            _ = tokio::task::yield_now() => {}
        }
        tokio::time::advance(Duration::from_secs(86_401)).await;
    }
    assert!(control.active());
    assert_eq!(
        control.remaining(),
        Duration::MAX,
        "a default deadline expired"
    );
    control.set_remaining(7)?;
    assert_eq!(control.remaining_seconds(), 7);
    tokio::time::advance(Duration::from_secs(8)).await;
    let result = run.await.unwrap_err();
    assert!(result.to_string().contains("timed out"), "{result}");
    assert!(!control.active());
    Ok(())
}

#[tokio::test]
async fn a_silent_test_can_complete_successfully_after_the_old_ceiling() -> Result<()> {
    use tokio::time::{sleep, timeout};
    let root = tempfile::tempdir()?;
    let mut ws = Workspace::new(root.path())?;
    ws.set_shell_sandbox(false);
    let (handle, run) =
        ws.prepare_bash("printf ready; while [ ! -e release ]; do sleep 0.01; done; printf done")?;
    let task = tokio::spawn(run);
    timeout(Duration::from_secs(4), async {
        while handle.recent() != "ready" {
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await?;
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(3600)).await;
    tokio::task::yield_now().await;
    tokio::time::resume();
    std::fs::write(root.path().join("release"), "")?;
    let output = timeout(Duration::from_secs(4), task).await???;
    assert_eq!(output, "readydone");
    assert_eq!(handle.remaining(), Duration::ZERO);
    Ok(())
}

#[tokio::test]
async fn file_approval_cannot_authorize_a_shell_command() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let ws = Workspace::new(dir.path())?;
    let preview = ws.preview(
        "write",
        &serde_json::json!({"path":"notes", "content":"ok"}),
    )?;
    let error = ws
        .execute_checked(
            "bash",
            &serde_json::json!({"command":"touch unexpected"}),
            Some(preview),
            |_| panic!("wrong approval launched Bash"),
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("expected a shell approval"));
    assert!(!dir.path().join("unexpected").exists());
    Ok(())
}
