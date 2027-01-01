use super::*;
use crate::ui::testing::{render, ui};

#[tokio::test]
async fn compact_warning_matches_usage_even_on_a_narrow_busy_terminal() {
    let mut u = testing::ui_with_model();
    u.choice.as_mut().unwrap().input_limit = Some(1000);
    testing::mark_busy(&mut u, Mode::Chat);
    for (used, percent, warn) in [(799, 79, false), (800, 80, true), (1230, 123, true)] {
        u.context.overhead = used;
        let usage = u.usage_label();
        assert!(usage.contains(&format!("({percent}%)")), "{usage}");
        assert_eq!(usage.contains("/compact"), warn);
        for width in [102, 40, 32] {
            let frame = render(&mut u, width, 6);
            assert_eq!(frame.contains("/compact"), warn, "{frame}");
            if width > 64 {
                assert!(frame.contains(&format!("~{percent}% ctx")), "{frame}");
            }
        }
    }
    u.cancel();
}

#[test]
fn checklist_and_effort_show_progress_without_switching_into_plan_mode() -> Result<()> {
    let mut u = testing::ui_with_model();
    u.choice.as_mut().unwrap().endpoint.effort = Some(Effort::High);
    u.settings.search = Some(Arc::new(search::Exa::new(
        "test".into(),
        "http://127.0.0.1:1",
    )?));
    u.session.todos = vec![
        Todo {
            step: "inspect".into(),
            status: Status::Completed,
        },
        Todo {
            step: "change".into(),
            status: Status::InProgress,
        },
        Todo {
            step: "verify".into(),
            status: Status::Pending,
        },
    ];
    let frame = render(&mut u, 100, 6);
    for label in ["Chat", "1/3 checklist", "web", "high effort"] {
        assert!(frame.contains(label), "{frame}");
    }
    assert!(!frame.contains("Plan ready"));
    u.submit("/todo");
    let frame = render(&mut u, 80, 14);
    for item in ["✓  inspect", "◉  change", "○  verify"] {
        assert!(frame.contains(item), "{frame}");
    }
    Ok(())
}

#[test]
fn a_failed_worker_has_a_distinct_status_until_its_next_assignment() {
    let mut u = ui();
    u.default_mode = Mode::Swarm;
    u.update("dev".into(), Update::Start("test".into()));
    u.update(
        "dev".into(),
        Update::WorkerFailed("inference unavailable".into()),
    );
    u.update("dev".into(), Update::Done);
    let text = testing::shown(&u);
    assert!(text.contains("inference unavailable") && !text.contains("✓ dev"));
    assert_eq!(u.last_error, "inference unavailable");
    assert!(u.members["dev"].done());
    u.open(Panel::Agents);
    let frame = render(&mut u, 100, 20);
    assert!(frame.contains("! dev") && frame.contains("failed"));
    u.update("dev".into(), Update::Start("try again".into()));
    let frame = render(&mut u, 100, 20);
    assert!(frame.contains("● dev") && frame.contains("working"));
}
#[tokio::test(start_paused = true)]
async fn persistent_swarm_keeps_the_live_worker_count_and_failures_visible() {
    let mut u = ui();
    testing::mark_busy(&mut u, Mode::PersistentSwarm);
    u.settings.access = Access::All;
    u.settings.workspace.set_shell_sandbox(true);
    for name in ["implementation", "checks"] {
        u.update(name.into(), Update::Start("inspect".into()));
    }
    u.update(
        "checks".into(),
        Update::WorkerFailed("connection lost".into()),
    );
    for width in [40, 64, 96] {
        let screen = render(&mut u, width, 6);
        for label in ["Persistent swarm", "yolo", "sandbox", "1/2"] {
            assert!(
                screen.contains(label),
                "{width}: missing {label} in {screen}"
            );
        }
        assert!(
            screen.contains("!1") || screen.contains("1 failed"),
            "{screen}"
        );
    }
    u.update("checks".into(), Update::Start("new assignment".into()));
    let renewed = render(&mut u, 40, 6);
    assert!(
        renewed.contains("2/2w") && !renewed.contains("!1"),
        "{renewed}"
    );
    u.cancel();
}

#[tokio::test(start_paused = true)]
async fn swarm_status_shows_active_workers_and_failures_on_a_phone() {
    let mut u = ui();
    testing::mark_busy(&mut u, Mode::Swarm);
    u.meter.started = Some(Instant::now());
    u.meter.tokens = 500;
    u.update(
        "lead".into(),
        Update::Tool(Call {
            id: "wait".into(),
            name: "board".into(),
            args: serde_json::json!({"wait":120}),
        }),
    );
    for name in ["backend", "client", "tests"] {
        u.update(name.into(), Update::Start("implement".into()));
    }
    u.update("client".into(), Update::Done);
    u.update(
        "tests".into(),
        Update::WorkerFailed("lost connection".into()),
    );
    u.update("tests".into(), Update::Done);
    let screen = render(&mut u, 40, 5);
    assert!(screen.contains("1/3w") && screen.contains("!1"), "{screen}");
    assert!(screen.contains("lead coordinating"), "{screen}");
    let wide = render(&mut u, 100, 6);
    assert!(
        wide.contains("1/3 workers active") && wide.contains("1 failed"),
        "{wide}"
    );
    u.update("tests".into(), Update::Start("retry".into()));
    let retry = render(&mut u, 40, 5);
    assert!(retry.contains("2/3w") && !retry.contains("!1"), "{retry}");
    u.update("backend".into(), Update::Done);
    u.update("tests".into(), Update::Done);
    let integrating = render(&mut u, 40, 5);
    assert!(
        integrating.contains("0/3w") && integrating.contains("lead integrating"),
        "{integrating}"
    );
    u.cancel();
}
#[tokio::test(start_paused = true)]
async fn assignment_status_survives_slow_requests_and_streaming_for_one_step() {
    let mut u = ui();
    testing::mark_busy(&mut u, Mode::PersistentSwarm);
    u.update("dev".into(), Update::Start("inspect".into()));
    u.update("dev".into(), Update::Done);
    u.update("lead".into(), Update::Phase(Phase::Assigning));
    u.update(
        "lead".into(),
        Update::Inference(Instant::now(), tokio::sync::oneshot::channel().0),
    );
    tokio::time::advance(Duration::from_secs(17)).await;
    let slow = render(&mut u, 40, 6);
    assert!(
        slow.contains("lead assigning") && slow.contains("17s"),
        "{slow}"
    );
    u.update("lead".into(), Update::text("internal".into(), true));
    let streaming = render(&mut u, 40, 6);
    assert!(
        streaming.contains("lead assigning") && !streaming.contains("internal"),
        "{streaming}"
    );
    u.update("lead".into(), Update::usage(Some(40), 0));
    assert!(!render(&mut u, 40, 6).contains("lead assigning"));
    u.cancel();
}

#[tokio::test(start_paused = true)]
async fn slow_requests_are_distinct_from_elapsed_turn_time_and_never_reveal_reasoning() {
    let mut u = ui();
    testing::mark_busy(&mut u, Mode::Swarm);
    u.update("docs".into(), Update::Start("review docs".into()));
    u.update(
        "docs".into(),
        Update::Inference(
            tokio::time::Instant::now(),
            tokio::sync::oneshot::channel().0,
        ),
    );
    assert!(!render(&mut u, 40, 5).contains("waiting"));
    tokio::time::advance(Duration::from_secs(74)).await;
    assert!(render(&mut u, 40, 5).contains("docs model 74s"));
    u.open(Panel::Agents);
    let pending = render(&mut u, 40, 12);
    assert!(
        pending.contains("model 74s") && pending.contains("waiting"),
        "{pending}"
    );
    testing::key(&mut u, K::Enter, Mod::NONE);
    assert!(render(&mut u, 40, 20).contains("model 74s"));
    u.update("docs".into(), Update::text("secret".repeat(512), true));
    tokio::time::advance(Duration::from_secs(3)).await;
    u.open(Panel::Agents);
    let generating = render(&mut u, 40, 12);
    assert!(
        generating.contains("thinking 3s")
            && generating.contains("wait 74s")
            && generating.contains("3.0 KiB"),
        "{generating}"
    );
    assert!(!generating.contains("secret"));
    u.update("docs".into(), Update::usage(Some(120), 3072));
    assert!(!render(&mut u, 40, 12).contains("74s"));
    u.cancel();
}
#[test]
fn panels_render_and_switch_at_small_sizes() {
    let mut ui = ui();
    ui.update("worker".into(), Update::Start("Review docs".into()));
    ui.update(
        "worker".into(),
        Update::text("thinking detail".into(), true),
    );
    ui.update("worker".into(), Update::usage(Some(15), 0));
    ui.open(Panel::Agents);
    let text = render(&mut ui, 90, 22);
    assert!(text.contains("Review docs"));
    assert!(!text.contains("thinking detail"));
    ui.key(KeyEvent::new(K::Char('t'), Mod::CONTROL));
    assert!(render(&mut ui, 90, 22).contains("thinking detail"));
    ui.key(KeyEvent::new(K::Tab, Mod::NONE));
    assert!(ui.panel == Panel::Jobs);
    testing::key(&mut ui, K::Tab, Mod::NONE);
    assert!(render(&mut ui, 90, 22).contains("Swarm board"));
    for p in [
        Panel::None,
        Panel::Help,
        Panel::Board,
        Panel::Jobs,
        Panel::Agents,
        Panel::Models,
        Panel::Sandbox,
        Panel::Todos,
        Panel::History,
        Panel::Sessions,
    ] {
        ui.open(p);
        for (w, h) in [(16, 5), (40, 10), (90, 25)] {
            render(&mut ui, w, h);
        }
    }
}
#[test]
fn approvals_and_user_questions_queue_separately() {
    let mut u = ui();
    let (prompt, mut one) = Prompt::question(
        "Question".into(),
        vec!["Deny".into(), "Allow once".into()],
        None,
    );
    u.update("worker".into(), Update::Input(prompt));
    let mut two = testing::approval(&mut u, "worker", "Continue?");
    u.key(KeyEvent::new(K::Char('y'), Mod::NONE));
    u.key(KeyEvent::new(K::Enter, Mod::NONE));
    assert_eq!(one.try_recv().unwrap().as_deref(), Some("y"));
    assert!(render(&mut u, 80, 24).contains("allow once"));
    u.key(KeyEvent::new(K::Enter, Mod::NONE));
    assert!(!two.try_recv().unwrap());
    assert!(u.panel == Panel::None)
}

#[test]
fn joining_workers_preserve_the_selected_transcript_even_during_approval() {
    let mut u = ui();
    u.update("tests".into(), Update::Start("regression cases".into()));
    u.open(Panel::Agents);
    u.scroll.offset = 3;
    u.update("api".into(), Update::Start("implementation".into()));
    assert_eq!(u.members.keys().nth(u.index).unwrap(), "tests");

    let mut rx = testing::approval(&mut u, "api", "Compile?");
    u.update("docs".into(), Update::Start("guide".into()));
    u.answer(false);
    assert!(!rx.try_recv().unwrap());
    assert!(u.panel == Panel::Agents);
    assert_eq!(u.members.keys().nth(u.index).unwrap(), "tests");
    assert_eq!(u.scroll.offset, 3);
}

#[test]
fn opening_a_user_post_shows_the_message_without_selecting_another_author() {
    let mut u = ui();
    u.default_mode = Mode::Swarm;
    u.update("dev".into(), Update::Start("implementation".into()));
    u.update(
        "you".into(),
        Update::Post(
            Post {
                from: "you".into(),
                to: Some("dev".into()),
                message: "preserve the API".into(),
            },
            PostKind::Update,
        ),
    );
    u.open(Panel::Board);
    u.key(KeyEvent::new(K::Char('o'), Mod::NONE));
    assert!(u.panel == Panel::Board);
    let text = render(&mut u, 40, 22);
    assert!(
        text.contains("preserve the API") && !text.contains("Roster"),
        "{text}"
    );
}

#[test]
fn board_roster_filter_follow_and_zoom() {
    let mut u = ui();
    u.update("alpha".into(), Update::Start("Test".into()));
    u.update("beta".into(), Update::Start("Docs".into()));
    for name in ["alpha", "beta"] {
        u.update(
            name.into(),
            Update::Post(
                Post {
                    from: name.into(),
                    to: Some("lead".into()),
                    message: format!("{name} status"),
                },
                PostKind::Update,
            ),
        );
    }
    u.open(Panel::Board);
    for w in [40, 110] {
        let text = render(&mut u, w, 24);
        for s in ["Agents", "Jobs", "Board", "beta status"] {
            assert!(text.contains(s), "{s} absent")
        }
    }
    u.key(KeyEvent::new(K::Char('p'), Mod::NONE));
    let text = render(&mut u, 90, 24);
    assert!(text.contains("alpha status") && !text.contains("beta status"));
    u.key(KeyEvent::new(K::Char('z'), Mod::NONE));
    assert!(!render(&mut u, 40, 24).contains("Roster"));
}
#[tokio::test]
async fn permissions_cannot_unlock_a_running_plan_and_preserve_other_modes() {
    let mut u = ui();
    u.submit("/plan");
    assert_eq!(u.mode(), Mode::Plan);
    testing::mark_busy(&mut u, Mode::Plan);
    let rx = u.run.as_ref().unwrap().access.subscribe();
    for c in "/yolo".chars() {
        u.key(KeyEvent::new(K::Char(c), Mod::NONE));
    }
    u.key(KeyEvent::new(K::Enter, Mod::NONE));
    assert_eq!(*rx.borrow(), Access::Ask);
    assert_eq!(u.settings.access, Access::Ask);
    assert!(render(&mut u, 40, 18).contains("plan"));
    u.cancel();

    u.submit("/auto");
    assert_eq!(
        (u.default_mode, u.settings.access),
        (Mode::Chat, Access::Write)
    );
    for (command, mode) in [
        ("/persistent", Mode::Persistent),
        ("/goal", Mode::Goal),
        ("/swarm", Mode::Swarm),
    ] {
        u.submit(command);
        for (permission, access) in [("/yolo", Access::All), ("/auto", Access::Write)] {
            u.submit(permission);
            assert_eq!((u.default_mode, u.settings.access), (mode, access));
            let line = render(&mut u, 40, 18);
            assert!(
                line.to_lowercase().contains(&command[1..]) && line.contains(&permission[1..]),
                "{line}"
            );
        }
    }
}

#[tokio::test]
async fn live_commands_even_during_approval() {
    let mut u = ui();
    testing::mark_busy(&mut u, Mode::Chat);
    let rx = u.run.as_ref().unwrap().access.subscribe();
    let _wait = testing::approval(&mut u, "alpha", "Review");
    for (cmd, mode) in [
        ("/auto", Access::Write),
        ("/yolo", Access::All),
        ("/read", Access::Read),
    ] {
        for c in cmd.chars() {
            u.key(KeyEvent::new(K::Char(c), Mod::NONE));
        }
        assert!(render(&mut u, 40, 18).contains(cmd));
        u.key(KeyEvent::new(K::Enter, Mod::NONE));
        assert_eq!(*rx.borrow(), mode);
    }
    u.cancel()
}
#[tokio::test]
async fn approval_preserves_board_and_pastes_require_enter() {
    let mut u = ui();
    testing::mark_busy(&mut u, Mode::Swarm);
    u.open(Panel::Board);
    let mut wait = testing::approval(&mut u, "alpha", "Edit file?");
    u.key(KeyEvent::new(K::Char('y'), Mod::CONTROL));
    assert!(wait.try_recv().is_err());
    u.paste_text("y");
    assert!(wait.try_recv().is_err());
    u.paste_text("/auto");
    assert_eq!(u.settings.access, Access::Ask);
    assert!(render(&mut u, 40, 18).contains("/auto"));
    u.key(KeyEvent::new(K::Enter, Mod::NONE));
    assert_eq!(u.settings.access, Access::Write);
    drop(wait);
    u.prune_prompts();
    assert!(u.panel == Panel::Board);
    u.meter.started = Some(Instant::now());
    u.meter.tokens = 500;
    u.update(
        "alpha".into(),
        Update::Plan(vec![Todo {
            step: "test".into(),
            status: Status::Completed,
        }]),
    );
    for w in [28, 32, 40, 60] {
        assert!(status(&u, w).width() <= usize::from(w));
    }
    u.cancel();
}
#[tokio::test]
async fn typing_through_an_approval_cannot_accept_it() {
    let mut u = ui();
    testing::mark_busy(&mut u, Mode::Chat);
    u.edit = editor("onl");
    let mut wait = testing::approval(&mut u, "lead", "Edit?");
    u.key(KeyEvent::new(K::Char('y'), Mod::NONE));
    assert_eq!(u.edit.lines(), ["only"]);
    assert!(wait.try_recv().is_err());
    u.key(KeyEvent::new(K::Char('g'), Mod::CONTROL));
    assert!(u.panel == Panel::Question);
    u.key(KeyEvent::new(K::Char('n'), Mod::NONE));
    assert!(!wait.try_recv().unwrap());
    assert_eq!(u.edit.lines(), ["only"]);
    u.cancel();
}

#[tokio::test]
async fn busy_editor_keeps_shortcut_letters_paths_and_unsent_text() {
    let mut u = ui();
    testing::mark_busy(&mut u, Mode::Swarm);
    let message = "also test a/b?";
    for c in message.chars() {
        assert!(u.key(KeyEvent::new(K::Char(c), Mod::NONE)).is_none());
    }
    assert!(render(&mut u, 40, 6).contains(message));
    assert!(u.key(KeyEvent::new(K::Enter, Mod::NONE)).is_none());
    assert_eq!(u.edit.lines(), [message]);
    u.key(KeyEvent::new(K::Char('b'), Mod::ALT));
    assert!(u.panel == Panel::Board);
    u.cancel();
}

#[tokio::test]
async fn control_commands_are_not_prompts_and_busy_paste_stays_a_draft() {
    let mut u = ui();
    u.history.push("last coding prompt");
    for cmd in ["/auto", "/thinking", "/yolo", "/clear", "/quit"] {
        u.submit(cmd);
    }
    u.key(KeyEvent::new(K::Up, Mod::NONE));
    assert_eq!(u.edit.lines(), ["last coding prompt"]);
    u.edit = editor("");
    testing::mark_busy(&mut u, Mode::Chat);
    u.paste_text("please review\nthis code");
    u.cancel();
    assert_eq!(u.edit.lines(), ["please review", "this code"]);
}

#[test]
fn help_explains_every_idle_command_and_the_plan_decision() {
    let mut ui = ui();
    ui.edit = editor("/");
    let available = ui.entries();
    assert!(available.len() > 30);
    ui.edit = editor("");
    ui.submit("/help");
    let help = render(&mut ui, 140, 150);
    let missing = available
        .iter()
        .map(|entry| entry.0)
        .filter(|name| !help.contains(name))
        .collect::<Vec<_>>();
    assert!(
        missing.is_empty(),
        "picker entries absent from help: {missing:?}"
    );
    for label in [
        "Ctrl-G",
        "/decide",
        "/draft",
        "Implement",
        "Esc",
        "/queue",
        "/post",
        "/retry",
        "/kill",
        "/stop",
    ] {
        assert!(help.contains(label), "missing {label}");
    }
}

#[tokio::test]
async fn repeated_keys_cannot_grant_permission_or_repeat_a_decision() -> Result<()> {
    let (_root, mut ui, mut model) = testing::project()?;
    ui.submit("write files");
    model.next(&mut ui).await.call(
        "write",
        serde_json::json!({"path":"new.txt","content":"hi"}),
    );
    model.prompt(&mut ui).await;
    for code in [K::Char('y'), K::Enter, K::Esc] {
        ui.input(event::Event::Key(KeyEvent {
            kind: event::KeyEventKind::Repeat,
            ..KeyEvent::new(code, Mod::NONE)
        }));
        assert!(
            ui.panel == Panel::Question && !ui.inputs.is_empty(),
            "repeat {code:?} submitted"
        );
    }
    testing::key(&mut ui, K::Esc, Mod::NONE);
    model.complete(&mut ui, "denied").await;
    assert!(!ui.settings.workspace.root().join("new.txt").exists());
    Ok(())
}

#[tokio::test]
async fn navigating_a_live_board_never_changes_permissions() {
    let mut ui = ui();
    testing::mark_busy(&mut ui, Mode::Swarm);
    ui.open(Panel::Board);
    testing::key(&mut ui, K::BackTab, Mod::SHIFT);
    assert_eq!(ui.settings.access, Access::Ask);
    assert!(ui.panel == Panel::Jobs);
}

#[test]
fn leaving_copy_mode_after_an_approval_restores_the_original_worker() {
    let mut ui = ui();
    ui.update("worker".into(), Update::Start("keep reading".into()));
    ui.open(Panel::Agents);
    testing::key(&mut ui, K::Char('c'), Mod::NONE);
    assert!(ui.panel == Panel::Select);
    ui.update(
        "alice".into(),
        Update::Start("arrived while copying".into()),
    );
    let mut permission = testing::approval(&mut ui, "alice", "Run?");
    ui.update(
        "bob".into(),
        Update::Start("arrived during approval".into()),
    );
    testing::key(&mut ui, K::Esc, Mod::NONE);
    assert!(!permission.try_recv().unwrap());
    assert!(ui.panel == Panel::Select);
    testing::key(&mut ui, K::Esc, Mod::NONE);
    assert!(ui.panel == Panel::Agents);
    assert_eq!(ui.members.keys().nth(ui.index).unwrap(), "worker");
}

#[test]
fn following_a_long_agent_transcript_can_reach_past_the_terminal_scroll_limit() {
    let mut ui = ui();
    let member = ui.members.entry("lead".into()).or_default();
    member
        .transcript
        .extend((0..=u16::MAX).map(|_| Line::from("x")));
    member.transcript.extend((0..40).map(|_| Line::from("y")));
    member.transcript.push(Line::from("last output"));
    ui.open(Panel::Agents);
    testing::key(&mut ui, K::End, Mod::NONE);
    let tail = render(&mut ui, 80, 16);
    assert!(tail.contains("last output"), "{tail}");
    testing::key(&mut ui, K::Home, Mod::NONE);
    assert!(!render(&mut ui, 80, 16).contains("last output"));
}

#[test]
fn page_up_immediately_leaves_follow_mode_and_keeps_the_position_as_output_arrives() {
    let mut ui = ui();
    ui.update("lead".into(), Update::Start("work".into()));
    for i in 0..70 {
        ui.update(
            "lead".into(),
            Update::text(format!("output-{i:02}\n"), false),
        );
    }
    ui.open(Panel::Agents);
    testing::key(&mut ui, K::End, Mod::NONE);
    assert!(render(&mut ui, 100, 17).contains("output-69"));
    testing::key(&mut ui, K::PageUp, Mod::NONE);
    let scrolled = render(&mut ui, 100, 17);
    assert!(
        !scrolled.contains("output-69") && scrolled.contains("output-61"),
        "{scrolled}"
    );
    ui.update("lead".into(), Update::text("output-70\n".into(), false));
    let frozen = render(&mut ui, 100, 17);
    assert!(frozen.contains("output-61") && !frozen.contains("output-70"));
    testing::key(&mut ui, K::PageDown, Mod::NONE);
    assert!(render(&mut ui, 100, 17).contains("output-69"));
    testing::key(&mut ui, K::Home, Mod::NONE);
    assert!(render(&mut ui, 100, 17).contains("output-00"));
}

#[tokio::test]
async fn sandbox_commands_and_launch_flags_grant_the_same_files_and_show_the_actual_scope()
-> Result<()> {
    use clap::Parser;
    let (root, mut ui, _model) = testing::project()?;
    let create = |relative: &str| root.path().join(relative);
    std::fs::create_dir(create("writable files"))?;
    std::fs::create_dir(create("read only"))?;
    std::fs::create_dir_all(create("sdk/bin"))?;
    std::fs::write(create("rules.txt"), "one file")?;
    let dir = root.path().canonicalize()?;
    let args = [
        ("--add-dir", "add", "writable files"),
        ("--read-dir", "read", "read only"),
        ("--read-file", "read", "rules.txt"),
        ("--toolchain", "toolchain", "sdk"),
    ];
    let mut flags = vec![
        "rupi".to_owned(),
        "--sandbox".into(),
        "--allow-loopback".into(),
    ];
    ui.submit("/sandbox on");
    ui.submit("/sandbox loopback on");
    for (flag, command, name) in args {
        flags.push(flag.into());
        flags.push(dir.join(name).display().to_string());
        ui.open(Panel::None);
        ui.submit(&format!("/sandbox {command}\t../{name}"));
        assert!(ui.panel == Panel::Sandbox, "{command} {name}");
    }
    let launched = crate::Cli::try_parse_from(flags)?.workspace()?;
    let frame = render(&mut ui, 140, 26);
    for label in [
        "Sandbox on",
        "writable files",
        "read only",
        "rules.txt",
        "toolchain (read only)",
    ] {
        assert!(frame.contains(label), "{label}: {frame}");
    }
    let ws = &ui.settings.workspace;
    assert!(ws.shell_sandbox() && ws.loopback());
    assert_eq!(launched.network_scope(), ws.network_scope());
    assert_eq!(&launched.roots()[1..], &ws.roots()[1..]);
    assert!(launched.read_files().eq(ws.read_files()));
    assert_eq!(launched.toolchains(), ws.toolchains());
    assert!(ws.is_read_only(&dir.join("read only")));
    assert!(!ws.is_read_only(&dir.join("writable files")));
    ui.submit("/sandbox loopback off");
    assert!(!ui.settings.workspace.loopback());
    ui.submit("/sandbox reset");
    let ws = &ui.settings.workspace;
    assert!(ws.shell_sandbox() && ws.roots().len() == 1);
    assert!(ws.read_files().next().is_none() && ws.toolchains().is_empty());
    ui.submit("/sandbox off");
    assert!(render(&mut ui, 90, 14).contains("Sandbox off"));
    Ok(())
}

#[tokio::test]
async fn invalid_grants_leave_the_workspace_unchanged() -> Result<()> {
    use clap::Parser;
    let (root, mut ui, _model) = testing::project()?;
    let dir = root.path();
    std::fs::create_dir(dir.join("read only"))?;
    for arg in ["maybe", "add", "toolchain ../read only", "read ../missing"] {
        ui.pending.clear();
        ui.submit(&format!("/sandbox {arg}"));
        assert!(ui.panel == Panel::None);
        assert!(
            ui.pending
                .iter()
                .any(|line| line.to_string().contains("Sandbox ·"))
        );
    }
    let ws = &ui.settings.workspace;
    assert_eq!(ws.roots(), [ws.root()]);
    assert!(ws.read_files().next().is_none() && ws.toolchains().is_empty());
    assert!(
        crate::Cli::try_parse_from(["rupi", "--read-file", dir.to_str().unwrap()])?
            .workspace()
            .is_err()
    );
    Ok(())
}
