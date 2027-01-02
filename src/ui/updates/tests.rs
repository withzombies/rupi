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

fn tool(ui: &mut Ui, who: &str, name: &str, args: serde_json::Value) {
    ui.update(
        who.into(),
        Update::Tool(Call {
            id: "call".into(),
            name: name.into(),
            args,
        }),
    );
}

#[test]
fn code_preview_shows_colored_changes_with_context_once_for_each_edit() {
    let mut u = ui();
    tool(
        &mut u,
        "lead",
        "edit",
        json!({"path":"src/add.rs","edits":[
            {"oldText":"fn add() {\n    old()\n}", "newText":"fn add() {\n    new()\n}"},
            {"oldText":"obsolete()\n", "newText":""}
        ]}),
    );
    let text = shown(&u);
    assert!(
        text.contains("edit  src/add.rs") && text.contains("+1 −2"),
        "{text}"
    );
    assert_eq!(text.matches("fn add()").count(), 1, "{text}");
    assert!(
        text.contains("−     old()") && text.contains("+     new()"),
        "{text}"
    );
    assert!(text.contains("− obsolete()"), "{text}");
    for (pattern, added) in [("old()", false), ("new()", true)] {
        let line = u
            .pending
            .iter()
            .find(|line| line.to_string().contains(pattern))
            .unwrap();
        let span = line
            .spans
            .iter()
            .find(|span| span.content.contains(pattern))
            .unwrap();
        let color = line.style.patch(span.style).fg;
        let Some(Color::Rgb(r, g, b)) = color else {
            panic!("{color:?}")
        };
        if added {
            assert!(g > r && g > b);
        } else {
            assert!(r > g && r > b);
        }
        let viewer = u.members["lead"]
            .visible_lines(false)
            .find(|line| line.to_string().contains(pattern))
            .unwrap();
        assert_eq!(viewer.style.patch(viewer.spans[0].style).fg, color);
    }
    assert!(!text.contains("oldText") && u.partial_answer.is_empty());
}

#[test]
fn code_preview_attributes_workers_and_keeps_other_tools_quiet() {
    let mut u = ui();
    tool(
        &mut u,
        "api",
        "write",
        json!({"path":"notes.rs","content":"fn test() {\r\n\tcheck();\n\n}\n"}),
    );
    let text = shown(&u);
    assert!(text.contains("api · write  notes.rs"), "{text}");
    assert!(
        text.contains("1 + fn test() {") && text.contains("2 +     check();"),
        "{text}"
    );
    assert!(text.contains("4 + }"), "{text}");
    assert!(!text.contains(['\r', '\t']));
    let mut viewer = u.members["api"]
        .visible_lines(false)
        .filter(|l| l.to_string().contains("check();"));
    let line = viewer.next().unwrap();
    assert!(matches!(line.style.fg, Some(Color::Rgb(r,g,b)) if g > r && g > b));
    assert!(viewer.next().is_none());
    drop(viewer);
    u.pending.clear();
    tool(&mut u, "api", "bash", json!({"command":"echo private"}));
    tool(&mut u, "api", "read", json!({"path":"other.txt"}));
    assert!(u.pending.is_empty());
    tool(
        &mut u,
        "api",
        "edit",
        json!({"path":"notes.rs","oldText":"ab","newText":"cd"}),
    );
    let text = shown(&u);
    assert!(
        text.contains("api · edit  notes.rs") && text.contains("− ab") && text.contains("+ cd"),
        "{text}"
    );
}

#[tokio::test]
async fn following_an_agent_shows_only_its_live_draft_until_the_request_ends() {
    use rupi::http::{FileField, FilePreview};
    let mut u = testing::ui_with_model();
    testing::mark_busy(&mut u, Mode::Chat);
    let _worker = infer(&mut u, "api");
    let _lead = infer(&mut u, "lead");
    u.update("api".into(), Update::text("earlier\n".repeat(40), false));
    u.open(Panel::Agents);
    testing::key(&mut u, K::Down, Mod::NONE);
    testing::key(&mut u, K::Enter, Mod::NONE);
    for (who, code) in [("api", "fn newest() {}"), ("lead", "fn other() {}")] {
        u.update(
            who.into(),
            Update::Draft(code::Draft::new(FilePreview {
                path: "code.rs",
                field: FileField::NewText,
                text: code,
            })),
        );
    }
    let frame = render(&mut u, 76, 15);
    assert!(
        frame.contains("+ fn newest() {}") && !frame.contains("fn other()"),
        "{frame}"
    );
    assert!(!u.agent_lines().unwrap().join("\n").contains("newest"));
    u.update("api".into(), Update::usage(Some(50), 200));
    assert!(!render(&mut u, 76, 15).contains("newest"));
}

#[tokio::test]
async fn live_reply_shows_the_latest_wrapped_words_while_streaming() {
    let mut u = testing::ui_with_model();
    testing::mark_busy(&mut u, Mode::Chat);
    let _lead = infer(&mut u, "lead");
    u.update("lead".into(), Update::text("begin ".repeat(120), false));
    u.update("lead".into(), Update::text("tail-end".into(), false));
    for width in [90, 56, 35] {
        let frame = render(&mut u, width, 6);
        assert!(frame.contains("tail-end"), "{frame}");
    }
}

#[tokio::test]
async fn code_preview_scrolls_the_active_draft_without_committing_discarded_code() {
    use rupi::http::{FileField, FilePreview};
    let mut u = testing::ui_with_model();
    testing::mark_busy(&mut u, Mode::Chat);
    let _lead = infer(&mut u, "lead");
    let _worker = infer(&mut u, "api");
    let preview = || {
        Update::Draft(code::Draft::new(FilePreview {
            path: "math.rs",
            field: FileField::NewText,
            text: "first\nsecond\nthird\nfourth\n    fifth\x1b[0m",
        }))
    };
    u.update("api".into(), preview());
    let frame = render(&mut u, 90, 11);
    assert!(
        frame.contains("api · edit") && frame.contains("math.rs"),
        "{frame}"
    );
    assert!(
        !frame.contains("first") && frame.contains("+     fifth") && !frame.contains('\x1b'),
        "{frame}"
    );
    assert!(!shown(&u).contains("fifth"));
    let _retry = infer(&mut u, "api");
    assert!(!render(&mut u, 90, 11).contains("fifth"));
    u.update("api".into(), preview());
    u.update("api".into(), Update::usage(Some(43), 120));
    assert!(!render(&mut u, 90, 11).contains("fifth"));
    u.update("lead".into(), preview());
    u.update("lead".into(), Update::Done);
    assert!(!render(&mut u, 90, 11).contains("fifth"));
    assert!(u.partial_answer.is_empty() && !shown(&u).contains("fifth"));
}

#[test]
fn code_preview_counts_code_lines_across_many_edits() {
    let mut u = ui();
    let edits: Vec<_> = (1..=20)
        .map(|i| {
            json!({
                "oldText":format!("old_{i}()"), "newText":format!("new_{i}()")
            })
        })
        .collect();
    tool(
        &mut u,
        "lead",
        "edit",
        json!({"path":"many.rs","edits":edits}),
    );
    let text = shown(&u);
    assert!(
        text.contains("+20 −20") && text.contains("16 lines omitted"),
        "{text}"
    );
    assert!(text.contains("new_6()") && text.contains("old_15()"));
    assert!(!text.contains("old_7()") && !text.contains("new_14()"));
}

#[tokio::test]
async fn code_preview_keeps_the_filename_when_the_parent_path_is_wide() {
    use rupi::http::{FileField, FilePreview};
    let mut u = testing::ui_with_model();
    testing::mark_busy(&mut u, Mode::Chat);
    let _worker = infer(&mut u, "backend-review");
    let path = format!(
        "/private/var/{}/rupi-check/kqueue_lifecycle_test.cpp",
        "長".repeat(100)
    );
    u.update(
        "backend-review".into(),
        Update::Draft(code::Draft::new(FilePreview {
            path: &path,
            field: FileField::Content,
            text: "int main() {",
        })),
    );
    for width in [74, 140] {
        let frame = render(&mut u, width, 11);
        assert!(
            frame.contains("backend-review · write") && frame.contains("kqueue_lifecycle_test.cpp"),
            "{frame}"
        );
        assert!(
            frame.contains('…') && frame.contains("+ int main()"),
            "{frame}"
        );
    }
}

#[tokio::test]
async fn code_preview_keeps_the_newest_text_visible_on_a_long_line() {
    use rupi::http::{FileField, FilePreview};
    let mut u = testing::ui_with_model();
    testing::mark_busy(&mut u, Mode::Chat);
    let _lead = infer(&mut u, "lead");
    let line = format!("{} last_call(🦀)", "前".repeat(500));
    u.update(
        "lead".into(),
        Update::Draft(code::Draft::new(FilePreview {
            path: "example",
            field: FileField::Content,
            text: &line,
        })),
    );
    let narrow = render(&mut u, 35, 8);
    assert!(
        narrow.contains("+ …") && narrow.contains("last_call("),
        "{narrow}"
    );
}

#[test]
fn code_preview_limits_bulk_output_and_cleans_terminal_controls() {
    let mut u = ui();
    let content = format!(
        "first\x1b[0m\x07\n{}\n{}last 🦀\n",
        "🦀".repeat(5000),
        "middle\n".repeat(1000)
    );
    tool(
        &mut u,
        "lead",
        "write",
        json!({"path":"big.rs","content":content}),
    );
    let text = shown(&u);
    assert!(text.contains("first") && text.contains("1003 + last 🦀"));
    assert!(text.contains("lines omitted") && u.pending.len() < 50);
    assert!(!text.contains(['\x1b', '\x07']) && text.len() < 4096);
}

#[tokio::test(start_paused = true)]
async fn rolling_rate_combines_agents_expires_idle_seconds_and_freezes_at_turn_end() {
    let mut u = testing::ui_with_model();
    testing::mark_busy(&mut u, Mode::Goal);
    u.meter.started = Some(Instant::now());
    let _lead = infer(&mut u, "lead");
    u.update("lead".into(), Update::usage(Some(600), 0));
    tokio::time::advance(Duration::from_secs(10)).await;
    let early = render(&mut u, 120, 6);
    assert!(early.contains("turn 60.0 · 1m 60.0 tok/s"), "{early}");

    tokio::time::advance(Duration::from_secs(40)).await;
    let _worker = infer(&mut u, "dev");
    u.update("dev".into(), Update::usage(Some(300), 0));
    u.update("dev".into(), Update::Done);
    tokio::time::advance(Duration::from_secs(10)).await;
    let frame = render(&mut u, 120, 6);
    assert!(frame.contains("turn 15.0 · 1m 5.0 tok/s"), "{frame}");
    let compact = render(&mut u, 52, 6);
    assert!(
        compact.contains("1m 5") && compact.contains("0/1w"),
        "{compact}"
    );

    tokio::time::advance(Duration::from_secs(60)).await;
    u.cancel();
    tokio::time::advance(Duration::from_secs(100)).await;
    u.submit("/usage");
    let report = shown(&u);
    assert!(report.contains("turn 7.5 · 1m 0.0 tok/s"), "{report}");
    u.submit("next");
    u.pending.clear();
    u.show_usage();
    assert!(!shown(&u).contains("tok/s"));
    u.cancel();
}

#[tokio::test(start_paused = true)]
async fn rolling_rate_fits_a_busy_eighty_column_terminal() -> Result<()> {
    let mut u = testing::ui_with_model();
    testing::mark_busy(&mut u, Mode::Goal);
    u.meter.started = Some(Instant::now());
    u.settings.access = Access::All;
    u.settings.workspace.set_shell_sandbox(false);
    u.settings.search = Some(Arc::new(search::Exa::new(
        "test".into(),
        "http://127.0.0.1:1",
    )?));
    u.context.overhead = 4200;
    u.session.todos = vec![Todo {
        step: "check".into(),
        status: Status::InProgress,
    }];
    for name in ["first", "second"] {
        u.update(name.into(), Update::Start("test".into()));
    }
    let _lead = infer(&mut u, "lead");
    u.update("lead".into(), Update::usage(Some(6000), 0));
    tokio::time::advance(Duration::from_secs(30)).await;
    let frame = render(&mut u, 80, 6);
    for label in ["/compact", "2/2", "0/1", "200 t/s", "1m 200"] {
        assert!(frame.contains(label), "{label} missing in {frame}");
    }
    u.cancel();
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn rolling_rate_reconciles_long_streams_at_their_original_output_times() {
    let mut u = ui();
    testing::mark_busy(&mut u, Mode::Chat);
    u.meter.started = Some(Instant::now());
    let _worker = infer(&mut u, "worker");
    let old = Update::text("x".repeat(800), true);
    tokio::time::advance(Duration::from_secs(70)).await;
    // Simulate an old event being processed late, followed by tool arguments.
    u.update("worker".into(), old);
    u.update("worker".into(), Update::preparing("edit".into(), 400, 400));
    tokio::time::advance(Duration::from_secs(10)).await;
    let partial = render(&mut u, 120, 6);
    assert!(partial.contains("turn ~3.8 · 1m ~1.7 tok/s"), "{partial}");
    u.update("worker".into(), Update::usage(Some(1200), 1200));
    let done = render(&mut u, 120, 6);
    assert!(done.contains("turn 15.0 · 1m ~6.7 tok/s"), "{done}");
    // The last bytes were at 70s, not when the provider reported usage at 80s.
    tokio::time::advance(Duration::from_secs(50)).await;
    u.show_usage();
    assert!(shown(&u).contains("1m 0.0 tok/s"), "{}", shown(&u));
    u.cancel();
}

#[tokio::test(start_paused = true)]
async fn rolling_rate_uses_exact_totals_until_a_completed_stream_straddles_the_cutoff() {
    let mut u = ui();
    testing::mark_busy(&mut u, Mode::Swarm);
    u.meter.started = Some(Instant::now());
    let _lead = infer(&mut u, "lead");
    let _worker = infer(&mut u, "dev");
    tokio::time::advance(Duration::from_secs(70)).await;
    u.update("dev".into(), Update::text("a".repeat(120), false));
    tokio::time::advance(Duration::from_secs(10)).await;
    u.update("lead".into(), Update::usage(Some(60), 0));
    u.update("dev".into(), Update::text("b".repeat(360), false));
    u.update("dev".into(), Update::usage(Some(240), 480));
    u.show_usage();
    assert!(shown(&u).contains("1m 5.0 tok/s"), "{}", shown(&u));
    tokio::time::advance(Duration::from_secs(50)).await;
    u.pending.clear();
    u.show_usage();
    assert!(shown(&u).contains("1m ~4.0 tok/s"), "{}", shown(&u));
    u.cancel();
}

#[tokio::test(start_paused = true)]
async fn rolling_rate_keeps_failed_attempts_once_and_ages_them_out_on_retry() {
    let mut u = ui();
    testing::mark_busy(&mut u, Mode::Chat);
    u.meter.started = Some(Instant::now());
    let _first = infer(&mut u, "lead");
    u.update("lead".into(), Update::text("x".repeat(2400), false));
    tokio::time::advance(Duration::from_secs(50)).await;
    let _retry = infer(&mut u, "lead");
    u.update("lead".into(), Update::usage(Some(120), 480));
    let before = render(&mut u, 120, 6);
    assert!(before.contains("turn ~14.4 · 1m ~14.4 tok/s"), "{before}");
    tokio::time::advance(Duration::from_secs(10)).await;
    let after = render(&mut u, 120, 6);
    assert!(after.contains("turn ~12.0 · 1m 2.0 tok/s"), "{after}");
    u.cancel();
}

#[tokio::test(start_paused = true)]
async fn worker_reassignment_never_inherits_a_failed_requests_timer_or_retry_handle() {
    let mut u = ui();
    u.update("dev".into(), Update::Start("change".into()));
    let mut retry = infer(&mut u, "dev");
    u.update("dev".into(), Update::preparing("write".into(), 1, 1));
    assert!(
        u.members["dev"]
            .activity()
            .contains("preparing write · 1 B")
    );
    u.update("dev".into(), Update::preparing("write".into(), 8192, 8191));
    tokio::time::advance(Duration::from_secs(18)).await;
    assert_eq!(
        u.members["dev"].activity(),
        "preparing write · 8.0 KiB · 18s · wait 0s"
    );
    u.update("dev".into(), Update::WorkerFailed("connection lost".into()));
    u.update(
        "dev".into(),
        Update::Post(
            Post {
                from: "dev".into(),
                to: Some("lead".into()),
                message: "FAILED: connection lost".into(),
            },
            PostKind::Update,
        ),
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
    testing::mark_busy(&mut u, Mode::Reviewed);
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

#[test]
fn worker_messages_reach_the_main_view_in_full() {
    let mut u = ui();
    let text = |name: &str| format!("{name} {}\n\n- last line of {name}", "detail ".repeat(60));
    u.update("dev".into(), Update::Start(text("task")));
    u.update(
        "dev".into(),
        Update::Post(
            Post {
                from: "dev".into(),
                to: Some("lead".into()),
                message: text("report"),
            },
            PostKind::Report,
        ),
    );
    u.update("dev".into(), Update::WorkerFailed(text("failure")));
    let shown = shown(&u);
    for name in ["task", "report", "failure"] {
        assert!(shown.contains(&text(name)), "{name}: {shown}");
    }
    assert!(!shown.contains('…'), "{shown}");
}
