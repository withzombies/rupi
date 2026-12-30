use super::*;
use testing::{copied, key, project, render, ui};

fn post(u: &mut Ui, author: &str, recipient: Option<&str>, text: &str) {
    u.update(
        author.into(),
        Update::Post(
            Post {
                from: author.into(),
                to: recipient.map(str::to_owned),
                message: text.into(),
            },
            PostKind::Update,
        ),
    );
}

#[test]
fn filters_match_whole_worker_names_and_explicit_recipients() {
    let mut u = ui();
    u.board.assign("dev", "Build");
    post(&mut u, "dev", None, "own");
    post(&mut u, "you", Some("dev"), "direct");
    post(&mut u, "lead", None, "review with @dev, please");
    post(&mut u, "lead", None, "for @developer and @dev-2");
    post(&mut u, "lead", None, "user@dev.example");
    post(&mut u, "lead", None, "@dev_ops");
    u.open(Panel::Board);
    key(&mut u, K::Char('p'), Mod::NONE);
    let screen = render(&mut u, 116, 34);
    assert!(screen.contains("dev · Build"));
    assert_eq!(u.board.visible(), [0, 1, 2], "{screen}");
    key(&mut u, K::Char('c'), Mod::NONE);
    assert_eq!(copied(&mut u), "review with @dev, please");
    key(&mut u, K::Char('p'), Mod::NONE);
    key(&mut u, K::Char('p'), Mod::NONE);
    assert_eq!(u.board.visible().len(), 6);
}

#[test]
fn the_selected_assignment_and_latest_message_stay_visible_together() {
    let mut u = ui();
    u.board.assign("api", "Check endpoints");
    post(
        &mut u,
        "api",
        None,
        &format!("{}latest line", "line\n".repeat(40)),
    );
    u.open(Panel::Board);
    key(&mut u, K::Char('p'), Mod::NONE);
    key(&mut u, K::Enter, Mod::NONE);
    for (w, h) in [(100, 22), (45, 18)] {
        let frame = render(&mut u, w, h);
        assert!(
            frame.contains("api · Check endpoints") && frame.contains("latest line"),
            "{frame}"
        );
    }
}

#[test]
fn reading_older_posts_stays_paused_until_follow_is_restored() {
    let mut u = ui();
    u.open(Panel::Board);
    key(&mut u, K::Char('o'), Mod::NONE);
    assert!(u.hint.contains("No post"));
    key(&mut u, K::Char('m'), Mod::NONE);
    assert!(u.hint.contains("swarm"));
    for msg in ["one", "two", "three"] {
        post(&mut u, "dev", None, msg)
    }
    key(&mut u, K::Up, Mod::NONE);
    key(&mut u, K::Enter, Mod::NONE);
    post(&mut u, "dev", None, "four");
    for (c, msg) in [('c', "two"), ('[', "one"), (']', "two"), ('f', "four")] {
        key(&mut u, K::Char(c), Mod::NONE);
        assert!(u.monitor.expanded);
        assert_eq!(u.board.post().unwrap().message, msg);
    }
    post(&mut u, "dev", None, &"line\n".repeat(30));
    for code in [K::PageDown, K::PageDown, K::Up, K::PageUp] {
        key(&mut u, code, Mod::NONE)
    }
    assert_eq!(u.board.scroll.offset, 7);
    key(&mut u, K::Esc, Mod::NONE);
    assert!(u.panel == Panel::Board && !u.monitor.expanded);
    key(&mut u, K::Tab, Mod::NONE);
    assert!(u.panel == Panel::Agents);
    key(&mut u, K::Esc, Mod::NONE);
    assert!(u.panel == Panel::None);
}

#[tokio::test]
async fn live_board_follows_the_end_of_new_posts_through_zoom_filter_and_resize() -> Result<()> {
    let (_dir, mut u, mut model) = project()?;
    u.submit("/swarm plan together");
    let _lead = model.next(&mut u).await;
    u.open(Panel::Board);
    post(
        &mut u,
        "dev",
        None,
        &format!("{}first-tail", "line\n".repeat(50)),
    );
    let frame = render(&mut u, 90, 19);
    assert!(
        frame.contains("● live") && frame.contains("first-tail"),
        "{frame}"
    );
    key(&mut u, K::Down, Mod::NONE);
    post(
        &mut u,
        "dev",
        None,
        &format!("{}second-tail", "wrapped ".repeat(200)),
    );
    key(&mut u, K::Char('z'), Mod::NONE);
    for (w, h) in [(90, 19), (42, 13)] {
        let frame = render(&mut u, w, h);
        assert!(
            frame.contains("second-tail") && frame.contains("● live"),
            "{frame}"
        );
    }
    key(&mut u, K::PageUp, Mod::NONE);
    let paused = render(&mut u, 42, 13);
    assert!(
        paused.contains("paused") && !paused.contains("second-tail"),
        "{paused}"
    );
    post(&mut u, "dev", None, "third-tail");
    assert!(!render(&mut u, 42, 13).contains("third-tail"));
    key(&mut u, K::End, Mod::NONE);
    assert!(render(&mut u, 42, 13).contains("third-tail"));
    key(&mut u, K::Char('p'), Mod::NONE);
    post(
        &mut u,
        "dev",
        None,
        &format!("{}filtered-tail", "line\n".repeat(40)),
    );
    post(&mut u, "other", None, "unrelated");
    key(&mut u, K::Enter, Mod::NONE);
    let frame = render(&mut u, 90, 19);
    assert!(
        frame.contains("filtered-tail") && !frame.contains("unrelated"),
        "{frame}"
    );
    key(&mut u, K::Char('o'), Mod::NONE);
    assert!(u.panel == Panel::Agents);
    assert!(render(&mut u, 90, 19).contains("filtered-tail"));
    u.cancel();
    Ok(())
}

#[tokio::test]
async fn zoomed_posts_keep_the_author_visible_and_resume_only_at_the_newest_post() -> Result<()> {
    let (_dir, mut u, mut model) = project()?;
    u.submit("/swarm plan together");
    let _lead = model.next(&mut u).await;
    u.open(Panel::Board);
    key(&mut u, K::Char('z'), Mod::NONE);
    for who in ["api", "docs"] {
        post(
            &mut u,
            who,
            None,
            &format!("{}done-{who}", "line\n".repeat(40)),
        );
    }
    let latest = render(&mut u, 45, 15);
    assert!(
        latest.contains("docs → all") && latest.contains("done-docs"),
        "{latest}"
    );
    key(&mut u, K::PageUp, Mod::NONE);
    assert!(render(&mut u, 45, 15).contains("paused"));
    key(&mut u, K::PageDown, Mod::NONE);
    assert!(render(&mut u, 45, 15).contains("● live"));
    key(&mut u, K::Char('['), Mod::NONE);
    for _ in 0..10 {
        key(&mut u, K::PageDown, Mod::NONE);
    }
    let old = render(&mut u, 45, 15);
    assert!(old.contains("paused") && old.contains("done-api"), "{old}");
    post(&mut u, "lead", None, "next");
    assert!(!render(&mut u, 45, 15).contains("next"));
    key(&mut u, K::End, Mod::NONE);
    assert!(render(&mut u, 45, 15).contains("next"));
    u.cancel();
    Ok(())
}

#[tokio::test]
async fn live_board_posting_targets_the_roster_or_everyone_and_keeps_errors_editable() -> Result<()>
{
    let (_dir, mut u, mut model) = project()?;
    u.submit("/swarm plan together");
    let _lead = model.next(&mut u).await;
    assert!(u.swarm().is_some());
    u.open(Panel::Board);
    assert!(render(&mut u, 80, 14).contains("● live"));
    for (target, body) in [(Some("lead"), "focus"), (None, "all hands")] {
        key(
            &mut u,
            K::Char(if target.is_some() { '1' } else { '3' }),
            Mod::NONE,
        );
        key(&mut u, K::Char('m'), Mod::NONE);
        assert_eq!(
            u.commands.live(),
            if target.is_some() {
                "/post @lead "
            } else {
                "/post "
            }
        );
        u.paste_text(body);
        assert!(render(&mut u, 90, 16).contains(body));
        key(&mut u, K::Enter, Mod::NONE);
        assert!(
            model
                .pump_until(&mut u, |u| u
                    .board
                    .posts
                    .last()
                    .is_some_and(|p| p.post.message == body))
                .await
                .is_none()
        );
        let p = &u.board.posts.last().unwrap().post;
        assert_eq!(p.from, "you");
        assert_eq!(p.to.as_deref(), target);
        assert!(!u.members.contains_key("you"));
    }
    key(&mut u, K::Up, Mod::NONE);
    assert!(render(&mut u, 80, 14).contains("paused"));
    for bad in ["@dev", "@missing ping"] {
        key(&mut u, K::Char('m'), Mod::NONE);
        u.paste_text(bad);
        key(&mut u, K::Enter, Mod::NONE);
        assert_eq!(u.commands.live(), format!("/post {bad}"));
        assert!(!u.hint.is_empty());
        key(&mut u, K::Esc, Mod::NONE);
    }
    key(&mut u, K::Char('t'), Mod::NONE);
    assert!(u.panel == Panel::Todos);
    key(&mut u, K::Char('b'), Mod::NONE);
    key(&mut u, K::Char('a'), Mod::NONE);
    assert!(u.panel == Panel::Agents);
    u.cancel();
    Ok(())
}

#[test]
fn message_text_cannot_impersonate_an_automatic_report() {
    let mut u = ui();
    post(&mut u, "dev", Some("lead"), "Report: still investigating");
    u.open(Panel::Board);
    let frame = render(&mut u, 110, 20);
    assert!(frame.contains("Update · Report:"), "{frame}");
}

#[test]
fn long_sender_names_keep_the_recipient_visible_in_the_inbox() {
    let mut u = ui();
    post(
        &mut u,
        "inspect-compression-design",
        Some("lead"),
        "need a decision",
    );
    u.open(Panel::Board);
    let screen = render(&mut u, 80, 18);
    assert!(screen.contains("… → lead"), "{screen}");
    assert!(screen.contains("inspect-compression-design → lead"));
}

#[test]
fn a_filter_change_while_paused_does_not_make_old_posts_look_new() {
    let mut u = ui();
    for who in ["dev", "dev", "lead", "lead", "lead"] {
        post(&mut u, who, None, "old");
    }
    u.open(Panel::Board);
    key(&mut u, K::Char('p'), Mod::NONE);
    render(&mut u, 110, 20);
    key(&mut u, K::Home, Mod::NONE);
    key(&mut u, K::Char('p'), Mod::NONE);
    let screen = render(&mut u, 110, 20);
    assert!(!screen.contains("1 new"), "{screen}");
    post(&mut u, "dev", None, "unrelated");
    post(&mut u, "lead", None, "new decision");
    assert!(render(&mut u, 110, 20).contains("1 new"));
}
