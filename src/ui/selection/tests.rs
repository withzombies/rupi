use super::*;
use crate::ui::testing::{copied, key, render, ui};

#[test]
fn copy_mode_freezes_logical_lines_and_supports_unicode_ranges() {
    let mut u = ui();
    u.scrollback.push(&[
        Line::from("First"),
        Line::from("λ雪 with a very long wrapped line of text"),
    ]);
    u.select_output();
    assert!(render(&mut u, 28, 9).contains("Copy text"));
    u.scrollback.push(&[Line::from("later update")]);
    for c in ['0', 'v', 'l', 'l'] {
        u.select_key(KeyEvent::new(K::Char(c), Mod::NONE))
    }
    let selection = u.selection.as_mut().unwrap();
    assert_eq!(selection.text(), "λ雪");
    selection.area.select_all();
    assert_eq!(
        selection.text(),
        "First\nλ雪 with a very long wrapped line of text"
    );
    u.select_key(KeyEvent::new(K::Char('y'), Mod::NONE));
    assert_eq!(
        copied(&mut u),
        "First\nλ雪 with a very long wrapped line of text"
    );
    u.select_key(KeyEvent::new(K::Char('q'), Mod::NONE));
    assert!(u.panel == Panel::None)
}

#[test]
fn agent_view_and_copy_keep_live_and_finished_thoughts_consistent() {
    let mut u = ui();
    u.update("dev".into(), Update::text("answer\n".into(), false));
    u.update("dev".into(), Update::text("idea\npar".into(), true));
    u.update("dev".into(), Update::text("tial".into(), true));
    u.open(Panel::Agents);
    for show in [false, true] {
        u.thinking = show;
        let view = render(&mut u, 100, 16);
        let expected = if show {
            "answer\n  ┊ idea\n  ┊ partial"
        } else {
            "answer"
        };
        assert_eq!(view.contains("  ┊ idea"), show);
        assert_eq!(view.contains("partial"), show);
        assert_eq!(view.contains("  ┊ partial"), show);
        key(&mut u, K::Char('x'), Mod::CONTROL);
        assert_eq!(copied(&mut u), expected);
        key(&mut u, K::Char('c'), Mod::NONE);
        key(&mut u, K::Char('a'), Mod::NONE);
        key(&mut u, K::Char('x'), Mod::CONTROL);
        assert_eq!(copied(&mut u), expected);
        key(&mut u, K::Esc, Mod::NONE);
    }
    u.update("dev".into(), Update::Done);
    key(&mut u, K::Char('x'), Mod::CONTROL);
    assert_eq!(copied(&mut u), "answer\n  ┊ idea\n  ┊ partial");
}

#[test]
fn streaming_and_flushed_answer_lines_match_without_copying_hidden_reasoning() {
    let mut u = ui();
    u.update("lead".into(), Update::text("thinking".into(), true));
    u.select_output();
    assert!(u.panel == Panel::None);
    u.update("lead".into(), Update::text("a".into(), false));
    u.update("lead".into(), Update::text("b\n\nc".into(), false));
    u.update("lead".into(), Update::text("invisible\n".into(), true));
    u.update("lead".into(), Update::text("d".into(), false));
    assert_eq!(u.partial_answer, "ab\n\ncd");
    for finished in [false, true] {
        if finished {
            u.update("lead".into(), Update::usage(Some(9), 9))
        }
        u.select_output();
        key(&mut u, K::Char('a'), Mod::NONE);
        key(&mut u, K::Enter, Mod::NONE);
        assert_eq!(copied(&mut u), "ab\n\nc\nd");
        key(&mut u, K::Esc, Mod::NONE);
    }
}

#[test]
fn selection_moves_between_words_pages_and_unicode_characters_and_can_be_cancelled() {
    let mut u = ui();
    u.note(
        "alpha beta\none\ntwo\nthree\nfour\nfive\nsix\nseven\neight\nnine\nλ雪 end",
        MINT,
    );
    u.select_output();
    let mut check = |keys: &[K], want: &str| {
        for &code in keys {
            key(&mut u, code, Mod::NONE)
        }
        key(&mut u, K::Char('y'), Mod::NONE);
        assert_eq!(copied(&mut u), want);
    };
    check(&[K::PageUp], "two");
    check(&[K::Up], "one");
    check(&[K::Down, K::PageDown], "λ雪 end");
    check(&[K::Char('g'), K::Char('w'), K::Char('v'), K::End], "beta");
    check(
        &[K::Char('v'), K::Char('b'), K::Home, K::Char('G')],
        "λ雪 end",
    );
    check(&[K::End, K::Left, K::Right], "λ雪 end");
    key(&mut u, K::Home, Mod::NONE);
    key(&mut u, K::Right, Mod::SHIFT);
    key(&mut u, K::Right, Mod::SHIFT);
    key(&mut u, K::Enter, Mod::NONE);
    assert_eq!(copied(&mut u), "λ雪");
    key(&mut u, K::Esc, Mod::NONE);
    assert!(u.selection.is_none());
}

#[test]
fn scrollback_retains_whole_recent_lines_under_both_limits() {
    let mut log = Scrollback::default();
    log.push(
        &(0..5002)
            .map(|i| Line::from(i.to_string()))
            .collect::<Vec<_>>(),
    );
    assert_eq!(log.lines.len(), 5000);
    assert_eq!(log.lines.front().unwrap(), "2");
    let large = "λ".repeat(524_289);
    log.push(&[Line::from(large.clone())]);
    assert_eq!(log.lines.len(), 1);
    assert_eq!(log.bytes, large.len());
    log.push(&[Line::from("new")]);
    assert_eq!(log.lines, ["new"]);
    assert_eq!(log.bytes, 3);
}
