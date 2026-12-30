use super::*;
use testing::{copied, key, project, render, ui};

fn post(u: &mut Ui, author: &str, recipient: Option<&str>, text: &str) {
    u.update(
        author.into(),
        Update::Post(Post {
            from: author.into(),
            to: recipient.map(str::to_owned),
            message: text.into(),
        }),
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
    for c in ['1', 'j', 'p'] {
        key(&mut u, K::Char(c), Mod::NONE)
    }
    let screen = render(&mut u, 116, 34);
    assert!(screen.contains("dev · Build"));
    assert_eq!(u.board.visible(), [0, 1, 2], "{screen}");
    key(&mut u, K::Char('c'), Mod::NONE);
    assert_eq!(copied(&mut u), "review with @dev, please");
    key(&mut u, K::Char('p'), Mod::NONE);
    assert_eq!(u.board.visible().len(), 6);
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
        assert!(u.board.zoom);
        assert_eq!(u.board.post().unwrap().message, msg);
    }
    post(&mut u, "dev", None, &"line\n".repeat(30));
    for code in [K::PageDown, K::PageDown, K::Up, K::PageUp] {
        key(&mut u, code, Mod::NONE)
    }
    assert_eq!(u.board.offset, 4);
    key(&mut u, K::Esc, Mod::NONE);
    assert!(u.panel == Panel::Board && !u.board.zoom);
    key(&mut u, K::Tab, Mod::NONE);
    assert_eq!(u.board.focus, 0);
    key(&mut u, K::Esc, Mod::NONE);
    assert!(u.panel == Panel::None);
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
            K::Char(if target.is_some() { '1' } else { '2' }),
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
                    .is_some_and(|p| p.message == body))
                .await
                .is_none()
        );
        let p = u.board.posts.last().unwrap();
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
