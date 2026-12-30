use super::*;
use testing::{key, project, render, ui};

#[test]
fn tabs_keep_draft_selection_and_scroll_across_reopening() {
    let mut u = ui();
    u.edit = editor("keep draft");
    for who in ["lead", "api"] {
        u.update(who.into(), Update::Start(format!("task for {who}")));
        u.update(who.into(), Update::text("output\n".repeat(50), false));
    }
    key(&mut u, K::Char('o'), Mod::CONTROL);
    assert!(u.panel == Panel::Agents);
    assert!(render(&mut u, 100, 20).contains("Activity"));
    key(&mut u, K::Down, Mod::NONE);
    render(&mut u, 100, 20);
    key(&mut u, K::Home, Mod::NONE);
    assert!(render(&mut u, 100, 20).contains("task for api"));
    key(&mut u, K::Tab, Mod::NONE);
    assert!(render(&mut u, 100, 20).contains("No shell jobs"));
    key(&mut u, K::Right, Mod::NONE);
    assert!(u.panel == Panel::Board);
    key(&mut u, K::Char('o'), Mod::CONTROL);
    assert!(u.panel == Panel::None);
    assert_eq!(u.edit.lines(), ["keep draft"]);
    key(&mut u, K::Char('o'), Mod::CONTROL);
    assert!(u.panel == Panel::Board);
    key(&mut u, K::Char('1'), Mod::NONE);
    assert!(render(&mut u, 100, 20).contains("task for api"));
    key(&mut u, K::Enter, Mod::NONE);
    assert!(render(&mut u, 42, 14).contains("task for api"));
    key(&mut u, K::Esc, Mod::NONE);
    assert!(u.panel == Panel::Agents);
    key(&mut u, K::Esc, Mod::NONE);
    assert!(u.panel == Panel::None);
}

#[tokio::test]
async fn jobs_show_private_and_background_commands_and_confirm_only_the_original_launch()
-> Result<()> {
    let (_dir, mut u, _) = project()?;
    u.run_command("!!sleep 30", shell::Sharing::Private);
    u.submit("/bg sleep 25");
    u.submit("/jobs");
    let frame = render(&mut u, 120, 18);
    assert!(
        frame.contains("private") && frame.contains("sleep 30") && frame.contains("#1"),
        "{frame}"
    );
    key(&mut u, K::Char('x'), Mod::NONE);
    assert!(render(&mut u, 120, 18).contains("Stop"));
    u.user_shell.take();
    u.run_command("!!sleep 30", shell::Sharing::Private);
    key(&mut u, K::Char('y'), Mod::NONE);
    assert!(u.user_shell.as_ref().unwrap().control().is_some());
    assert_eq!(u.staged.len(), 0);
    render(&mut u, 120, 18);
    key(&mut u, K::Down, Mod::NONE);
    key(&mut u, K::Char('x'), Mod::NONE);
    key(&mut u, K::Char('y'), Mod::NONE);
    testing::wait_for_jobs(&u).await?;
    assert_eq!(u.session.jobs.notifications().len(), 1);
    Ok(())
}

#[test]
fn retry_confirmation_expires_even_when_replacement_has_the_same_start_time() {
    let mut u = ui();
    let now = Instant::now();
    let (first, _rx) = tokio::sync::oneshot::channel();
    u.update("lead".into(), Update::Inference(now, first));
    u.submit("/activity");
    key(&mut u, K::Char('r'), Mod::NONE);
    let (next, mut rx) = tokio::sync::oneshot::channel();
    u.update("lead".into(), Update::Inference(now, next));
    key(&mut u, K::Char('y'), Mod::NONE);
    assert!(rx.try_recv().is_err());
    key(&mut u, K::Char('r'), Mod::NONE);
    key(&mut u, K::Char('y'), Mod::NONE);
    assert!(rx.try_recv().is_ok());
}

#[test]
fn paused_activity_counts_new_lines_and_posts_until_follow_resumes() {
    let mut u = ui();
    u.update("dev".into(), Update::Start("assignment".into()));
    u.submit("/activity");
    for tab in ['1', '3'] {
        key(&mut u, K::Char(tab), Mod::NONE);
        render(&mut u, 110, 19);
        key(&mut u, K::Home, Mod::NONE);
        u.update(
            "dev".into(),
            Update::Post(
                Post {
                    from: "dev".into(),
                    to: None,
                    message: "news".into(),
                },
                PostKind::Update,
            ),
        );
        let frame = render(&mut u, 110, 19);
        assert!(frame.contains("1 new"), "{frame}");
        key(&mut u, K::End, Mod::NONE);
        assert!(!render(&mut u, 110, 19).contains("1 new"));
    }
}

#[test]
fn answering_an_approval_returns_to_the_expanded_transcript_on_a_phone() {
    let mut u = ui();
    u.update("dev".into(), Update::Start("assignment".into()));
    u.update("dev".into(), Update::text("latest detail".into(), false));
    u.open(Panel::Agents);
    key(&mut u, K::Enter, Mod::NONE);
    let mut decision = testing::approval(&mut u, "dev", "Run?");
    key(&mut u, K::Esc, Mod::NONE);
    assert!(!decision.try_recv().unwrap());
    assert!(render(&mut u, 45, 18).contains("latest detail"));
}

#[test]
fn clearing_the_session_releases_private_shell_previews() {
    let mut u = ui();
    u.monitor.jobs.text = "private output".into();
    u.clear();
    assert!(u.monitor.jobs.text.is_empty());
}
