use super::*;
use testing::{copied, key, project, render, ui};

#[test]
fn agents_follow_new_messages_on_open_switch_and_reflow() {
    let mut u = ui();
    for who in ["alice", "bob"] {
        u.update(who.into(), Update::Start("assignment".into()));
        u.update(
            who.into(),
            Update::text(format!("{}{who}-last\n", "older\n".repeat(50)), false),
        );
    }
    key(&mut u, K::Char('a'), Mod::ALT);
    assert!(render(&mut u, 90, 15).contains("alice-last"));
    key(&mut u, K::Down, Mod::NONE);
    assert!(render(&mut u, 90, 15).contains("bob-last"));
    u.update(
        "bob".into(),
        Update::text(format!("{} new-tail", "wrapped ".repeat(140)), false),
    );
    for (w, h) in [(45, 12), (120, 24), (38, 10)] {
        if w < 80 {
            key(&mut u, K::Enter, Mod::NONE);
        }
        let frame = render(&mut u, w, h);
        if w < 80 {
            key(&mut u, K::Esc, Mod::NONE);
        }
        assert!(frame.contains("new-tail"), "{frame}");
    }
    u.update("amy".into(), Update::Start("more work".into()));
    u.update("bob".into(), Update::text("\nnewest\n".into(), false));
    assert!(render(&mut u, 90, 15).contains("newest"));
    key(&mut u, K::Up, Mod::NONE);
    key(&mut u, K::Up, Mod::NONE);
    assert!(render(&mut u, 90, 15).contains("alice-last"));
}

#[test]
fn agents_pause_to_read_and_resume_at_the_bottom_or_with_end() {
    let mut u = ui();
    u.update("dev".into(), Update::text("older\n".repeat(60), false));
    u.open(Panel::Agents);
    key(&mut u, K::End, Mod::NONE);
    render(&mut u, 90, 14);
    key(&mut u, K::PageUp, Mod::NONE);
    let paused = render(&mut u, 90, 14);
    assert!(paused.contains("paused"), "{paused}");
    u.update("dev".into(), Update::text("after-pause\n".into(), false));
    assert!(!render(&mut u, 90, 14).contains("after-pause"));
    for _ in 0..2 {
        key(&mut u, K::PageDown, Mod::NONE);
        render(&mut u, 90, 14);
    }
    u.update("dev".into(), Update::text("after-bottom\n".into(), false));
    assert!(render(&mut u, 90, 14).contains("after-bottom"));
    key(&mut u, K::Home, Mod::NONE);
    assert!(!render(&mut u, 90, 14).contains("after-bottom"));
    key(&mut u, K::End, Mod::NONE);
    key(&mut u, K::PageDown, Mod::NONE);
    u.update("dev".into(), Update::text("after-end\n".into(), false));
    assert!(render(&mut u, 90, 14).contains("after-end"));
    key(&mut u, K::Char('f'), Mod::NONE);
    u.update("dev".into(), Update::text("after-toggle\n".into(), false));
    assert!(!render(&mut u, 90, 14).contains("after-toggle"));
    key(&mut u, K::Char('f'), Mod::NONE);
    assert!(render(&mut u, 90, 14).contains("after-toggle"));
    // The keys in a single terminal batch can arrive between frames.
    key(&mut u, K::Home, Mod::NONE);
    key(&mut u, K::End, Mod::NONE);
    key(&mut u, K::PageUp, Mod::NONE);
    let frame = render(&mut u, 90, 14);
    assert!(
        frame.contains("paused") && !frame.contains("after-toggle"),
        "{frame}"
    );
}

#[tokio::test]
async fn a_queued_turn_replaces_the_roster_while_reading_or_copying_a_worker() -> Result<()> {
    for copying in [false, true] {
        let (_dir, mut u, mut model) = project()?;
        u.submit("first");
        let request = model.next(&mut u).await;
        u.edit = editor("follow up");
        key(&mut u, K::Tab, Mod::NONE);
        u.update("worker".into(), Update::Start("old assignment".into()));
        key(&mut u, K::Char('a'), Mod::ALT);
        key(&mut u, K::Down, Mod::NONE);
        assert!(render(&mut u, 80, 14).contains("old assignment"));
        key(&mut u, K::PageDown, Mod::NONE);
        if copying {
            key(&mut u, K::Char('c'), Mod::NONE)
        }
        request.answer("first answer");
        let second = model.next(&mut u).await;
        if copying {
            assert!(u.panel == Panel::Select);
            key(&mut u, K::Enter, Mod::NONE);
            assert_eq!(copied(&mut u), "old assignment");
            key(&mut u, K::Esc, Mod::NONE);
        }
        assert!(u.panel == Panel::Agents);
        assert_eq!(
            u.members.keys().nth(u.index).map(String::as_str),
            Some("lead")
        );
        assert_eq!(u.scroll.offset, 0);
        second.answer("new work");
        model.finish(&mut u, "new work").await;
        assert!(render(&mut u, 80, 14).contains("new work"));
    }
    Ok(())
}

#[test]
fn history_filter_and_cycle_preserve_the_draft_until_enter() {
    let mut u = ui();
    u.edit = editor("existing");
    for text in ["first λ", "second λ", "third"] {
        u.history.push(text);
    }
    key(&mut u, K::Char('r'), Mod::CONTROL);
    assert!(u.panel == Panel::History);
    key(&mut u, K::Char('λ'), Mod::NONE);
    let screen = render(&mut u, 76, 14);
    assert!(screen.contains("second λ") && !screen.contains("third"));
    key(&mut u, K::Char('r'), Mod::CONTROL);
    key(&mut u, K::Char('x'), Mod::CONTROL);
    assert_eq!(copied(&mut u), "first λ");
    key(&mut u, K::Char('r'), Mod::CONTROL);
    assert_eq!(u.index, 0);
    key(&mut u, K::Down, Mod::NONE);
    key(&mut u, K::Down, Mod::NONE);
    assert_eq!(u.index, 1);
    key(&mut u, K::Up, Mod::NONE);
    key(&mut u, K::Backspace, Mod::NONE);
    u.paste_text("unknown");
    key(&mut u, K::Enter, Mod::NONE);
    assert!(u.panel == Panel::History);
    key(&mut u, K::Esc, Mod::NONE);
    assert_eq!(u.edit.lines(), ["existing"]);
    key(&mut u, K::Char('r'), Mod::CONTROL);
    u.paste_text("FIRST");
    key(&mut u, K::Enter, Mod::NONE);
    assert!(u.panel == Panel::None);
    assert_eq!(u.edit.lines(), ["first λ"]);
}
