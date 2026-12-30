use super::*;
use serde_json::json;
use testing::{key, render, shown, ui};
use tokio::sync::oneshot;

fn infer(u: &mut Ui, name: &str) -> oneshot::Receiver<()> {
    let (tx, rx) = oneshot::channel();
    u.update(
        name.into(),
        Update::Inference(tokio::time::Instant::now(), tx),
    );
    rx
}

#[tokio::test(start_paused = true)]
async fn worker_reassignment_never_inherits_a_failed_requests_timer_or_retry_handle() {
    let mut u = ui();
    u.update("dev".into(), Update::Start("change".into()));
    let mut retry = infer(&mut u, "dev");
    u.update("dev".into(), Update::preparing("write".into(), 8192, 8192));
    tokio::time::advance(Duration::from_secs(18)).await;
    assert_eq!(
        u.members["dev"].activity(),
        "preparing write · 8.0 KiB · 18s · wait 0s"
    );
    u.update("dev".into(), Update::WorkerFailed("connection lost".into()));
    u.update(
        "dev".into(),
        Update::Post(Post {
            from: "dev".into(),
            to: Some("lead".into()),
            message: "FAILED: connection lost".into(),
        }),
    );
    u.update("dev".into(), Update::Done);
    assert_eq!(
        u.pending
            .iter()
            .filter(|l| l.to_string().contains("connection lost"))
            .count(),
        1
    );
    u.update("dev".into(), Update::Start("new assignment".into()));
    assert_eq!(u.members["dev"].activity(), "working");
    assert!(u.retry_model("dev").is_err());
    assert!(matches!(
        retry.try_recv(),
        Err(oneshot::error::TryRecvError::Closed)
    ));
    assert_eq!(u.meter.tokens, 2048);
    assert!(u.meter.estimated);
    let _next = infer(&mut u, "dev");
    u.update("dev".into(), Update::usage(Some(10), 80));
    assert_eq!(u.meter.tokens, 2058);
}

#[test]
fn only_the_current_attempt_contributes_to_the_copyable_reply() -> Result<()> {
    let mut u = ui();
    let _first = infer(&mut u, "lead");
    u.update("lead".into(), Update::text("first".into(), false));
    u.update("lead".into(), Update::usage(Some(1), 5));
    let _old = infer(&mut u, "lead");
    u.update("lead".into(), Update::text("DROP".into(), false));
    let _retry = infer(&mut u, "lead");
    u.update("lead".into(), Update::text(" second".into(), false));
    u.copy("")?;
    assert_eq!(testing::copied(&mut u), "first second");
    assert_eq!(u.meter.tokens, 2);
    Ok(())
}

#[test]
fn only_background_launches_show_success_details_and_failure_labels_follow_the_mode() {
    let mut u = ui();
    for (name, mode, background, want) in [
        ("lead", Mode::Chat, true, Some("bash-1 started")),
        ("lead", Mode::Chat, false, None),
        (
            "lead",
            Mode::Chat,
            false,
            Some("  ! bash · exit 2 · error: bad"),
        ),
        (
            "lead",
            Mode::Swarm,
            false,
            Some("  ! lead · bash · exit 2 · error: bad"),
        ),
        (
            "docs",
            Mode::Chat,
            false,
            Some("  ! docs · bash · exit 2 · error: bad"),
        ),
    ] {
        u.default_mode = mode;
        let call = Call {
            id: "1".into(),
            name: "bash".into(),
            args: json!({"command":"build", "background":background}),
        };
        u.update(name.into(), Update::Tool(call.clone()));
        u.pending.clear();
        let result = if !background && want.is_some() {
            Err(anyhow::anyhow!("exit status: 2\nerror: bad"))
        } else {
            Ok("bash-1 started".into())
        };
        u.update(
            name.into(),
            Update::Result(ToolResult::from_call(&call, result), None),
        );
        assert_eq!(
            u.pending
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            want.into_iter().collect::<Vec<_>>()
        );
    }
}

#[tokio::test]
async fn review_activity_and_user_notifications_have_independent_lifetimes() {
    let mut u = ui();
    testing::mark_busy(&mut u, Mode::Persistent);
    u.update("lead".into(), Update::Review);
    assert!(render(&mut u, 98, 6).contains("reviewing"));
    let _review = infer(&mut u, "review");
    u.update("review".into(), Update::usage(Some(9), 50));
    assert_eq!(u.members["review"].activity(), "reviewed");
    u.update("lead".into(), Update::Note("next fix".into()));
    assert_eq!(u.members["lead"].activity(), "working");
    u.update("you".into(), Update::Note("worker ended".into()));
    assert!(!u.members.contains_key("you"));
    assert!(render(&mut u, 98, 6).contains("worker ended"));
    key(&mut u, K::Esc, Mod::NONE);
}

#[tokio::test(start_paused = true)]
async fn usage_keeps_first_output_separate_from_stream_time_even_after_the_ui_stalls() {
    let mut u = testing::ui_with_model();
    let tx = testing::mark_busy(&mut u, Mode::Chat);
    let bridge = Bridge(
        tx,
        sessions::Recorder::new(u.settings.workspace.root(), None),
    );
    let _lead = infer(&mut u, "lead");
    tokio::time::advance(Duration::from_secs(50)).await;
    bridge.event("lead", Event::Thinking(""));
    u.commands.set_live("/usage");
    key(&mut u, K::Enter, Mod::NONE);
    assert!(shown(&u).contains("lead · waiting 50.0s"), "{}", shown(&u));
    tokio::time::advance(Duration::from_secs(5)).await;
    bridge.event("lead", Event::Thinking("hidden text"));
    tokio::time::advance(Duration::from_secs(1)).await;
    bridge.event("lead", Event::Delta("reply"));
    tokio::time::advance(Duration::from_secs(2)).await;
    bridge.event(
        "lead",
        Event::Usage {
            tokens: Some(48),
            bytes: 17,
        },
    );
    tokio::time::advance(Duration::from_secs(11)).await;
    u.tick().await;
    u.cancel();
    u.pending.clear();
    u.submit("/usage");
    let report = shown(&u);
    assert!(
        report.contains("lead · wait 55.0s · stream 3.0s") && report.contains("48 tokens"),
        "{report}"
    );
    assert!(!report.contains("hidden text"));
}

#[tokio::test(start_paused = true)]
async fn usage_bounds_completed_requests_and_resets_on_a_new_turn() {
    let mut u = testing::ui_with_model();
    for i in 0..13 {
        let who = format!("dev-{i}");
        let _retry = infer(&mut u, &who);
        tokio::time::advance(Duration::from_secs(2)).await;
        if i != 12 {
            u.update(who.clone(), Update::preparing("edit".into(), 5, 5));
            tokio::time::advance(Duration::from_secs(1)).await;
            u.update(who, Update::usage(None, 5));
        } else {
            u.update(who, Update::usage(Some(0), 0));
        }
    }
    let _retry = infer(&mut u, "lead");
    u.update("lead".into(), Update::text("partial!".into(), false));
    tokio::time::advance(Duration::from_secs(20)).await;
    let _replacement = infer(&mut u, "lead");
    u.pending.clear();
    u.submit("/usage");
    let report = shown(&u);
    assert!(report.contains("~26 output tokens"), "{report}");
    assert!(report.contains("lead · waiting 0.0s · active"), "{report}");
    assert!(!report.contains("dev-0 ") && !report.contains("partial!"));
    assert_eq!(
        report
            .matches("wait 2.0s · stream 1.0s · ~2 tokens")
            .count(),
        11
    );
    assert!(report.contains("dev-12 · 2.0s · no streamed output · 0 tokens"));
    u.submit("next");
    u.pending.clear();
    u.commands.set_live("/usage");
    key(&mut u, K::Enter, Mod::NONE);
    let report = shown(&u);
    assert!(
        report.contains("Turn · 0 output tokens") && !report.contains("dev-"),
        "{report}"
    );
    u.cancel();
}
