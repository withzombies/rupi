use super::*;

#[tokio::test(start_paused = true)]
async fn verbose_ticks_keep_one_request_and_forward_its_stream() -> Result<()> {
    use std::sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    };
    use tokio::time::{Duration, sleep};
    struct Slow(AtomicBool);
    #[async_trait::async_trait]
    impl Model for Slow {
        async fn complete(&self, r: Request<'_>) -> Result<Reply> {
            assert!(!self.0.swap(true, Ordering::Relaxed), "replayed request");
            (r.thinking)("thinking");
            sleep(Duration::from_secs(35)).await;
            (r.progress)(ToolProgress {
                name: "write",
                bytes: 24,
                added: 24,
            });
            sleep(Duration::from_secs(30)).await;
            (r.delta)("done");
            Ok(Reply {
                text: "done".into(),
                ..Default::default()
            })
        }
    }
    let events = Mutex::new(Vec::new());
    let reply = VerboseModel(Arc::new(Slow(AtomicBool::new(false))))
        .complete(Request {
            agent: "tests",
            retry: &|| Ok(()),
            system: "",
            messages: &[],
            tools: &[],
            options: Default::default(),
            thinking: &|s| events.lock().unwrap().push(s.to_owned()),
            progress: &|p| {
                events
                    .lock()
                    .unwrap()
                    .push(format!("{} {}", p.name, p.added))
            },
            delta: &|s| events.lock().unwrap().push(s.to_owned()),
        })
        .await?;
    assert_eq!(reply.text, "done");
    assert_eq!(
        events.into_inner().unwrap(),
        ["thinking", "write 24", "done"]
    );
    Ok(())
}

fn progress(verbose: bool, thinking: bool) -> Progress {
    Progress {
        recorder: sessions::Recorder::new(std::path::Path::new("/project"), None),
        verbose,
        thinking,
    }
}

#[test]
fn thinking_and_verbose_output_are_independent() {
    for verbose in [false, true] {
        for thinking in [false, true] {
            let p = progress(verbose, thinking);
            let show = |event| p.render("lead", &event);
            assert_eq!(
                show(Event::Thinking("x\x07y")).as_deref(),
                thinking.then_some("xy")
            );
            assert_eq!(
                show(Event::Usage {
                    tokens: Some(2),
                    bytes: 42
                })
                .as_deref(),
                thinking.then_some("\n")
            );
            assert_eq!(
                show(Event::Review).as_deref(),
                verbose.then_some("  · reviewing the result\n")
            );
            assert_eq!(show(Event::Delta("answer")), None);
        }
    }
}

#[test]
fn verbose_progress_summarizes_payloads_and_reports_decisions_and_failures() {
    let p = progress(true, false);
    let write = Call {
        id: "1".into(),
        name: "write".into(),
        args: serde_json::json!({"path":"/project/config", "content":"private"}),
    };
    let post = Post {
        from: "worker".into(),
        to: None,
        message: "hi\x07".into(),
    };
    for (event, expected) in [
        (Event::Tool(&write), "· worker write  config"),
        (Event::Start("task"), "· worker started"),
        (Event::Post(&post), "· worker → *  hi"),
        (
            Event::WorkerFailed("failed\x07"),
            "! worker failed · failed",
        ),
        (Event::Done, "· worker idle"),
        (Event::Next("keep going"), "· worker next  keep going"),
        (Event::Stop("all done"), "· worker stopped · all done"),
        (Event::Error("oops"), "· worker oops"),
    ] {
        assert_eq!(
            p.render("work\x07er", &event),
            Some(format!("  {expected}\n"))
        );
    }
}

#[test]
fn verbose_tool_delta_progress_is_throttled_by_bytes() {
    let p = progress(true, false);
    let report = |bytes, added| {
        p.render(
            "lead",
            &Event::Preparing(ToolProgress {
                name: "edit",
                bytes,
                added,
            }),
        )
    };
    assert_eq!(
        report(1, 1).as_deref(),
        Some("  · lead preparing edit · 1 byte\n")
    );
    assert_eq!(
        report(10, 10).as_deref(),
        Some("  · lead preparing edit · 10 bytes\n")
    );
    assert!(report(8191, 8181).is_none());
    assert!(report(8193, 2).is_some());
    assert!(report(8194, 1).is_none());
}

#[tokio::test(start_paused = true)]
async fn shell_progress_follows_live_deadline_changes_and_stops_on_drop() -> Result<()> {
    let d = tempfile::tempdir()?;
    let (shell, command) = Workspace::new(d.path())?.prepare_bash("never run")?;
    let mut pending = Some(command);
    let mut lines = vec![];
    let watch = watch_shell("lead".into(), shell.clone(), |line| {
        lines.push(line);
        if lines.len() == 1 {
            shell.set_remaining(23).unwrap()
        } else {
            drop(pending.take())
        }
    });
    tokio::time::timeout(std::time::Duration::from_secs(25), watch).await?;
    assert_eq!(
        lines,
        [
            "  · lead bash 10s · no timeout  ",
            "  · lead bash 20s · 13s left  "
        ]
    );
    Ok(())
}
