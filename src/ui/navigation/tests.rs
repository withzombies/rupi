use super::*;
use testing::{copied, key, project, render, ui};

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
