use super::*;
use crate::ui::testing::{render, ui};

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
    let clipboard::Content::Text(copied) = u.clipboard.paste().unwrap() else {
        panic!("expected a copied transcript");
    };
    assert_eq!(copied, "First\nλ雪 with a very long wrapped line of text");
    u.select_key(KeyEvent::new(K::Char('q'), Mod::NONE));
    assert!(u.panel == Panel::None)
}
