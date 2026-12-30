use super::*;
use crate::ui::testing::{render, ui};
use crate::ui::*;

#[test]
fn control_a_e_move_to_logical_line_edges_while_wrapped() {
    let mut ui = ui();
    let second = "λ雪 hello world ".repeat(6);
    ui.edit = editor(&format!("first\n{second}"));
    render(&mut ui, 32, 6);
    ui.key(KeyEvent::new(K::Char('a'), Mod::CONTROL));
    assert_eq!((ui.edit.cursor().0, ui.edit.cursor().1), (1, 0));
    ui.key(KeyEvent::new(K::Char('f'), Mod::CONTROL));
    assert_eq!(ui.edit.cursor().1, 1);
    ui.key(KeyEvent::new(K::Char('e'), Mod::CONTROL));
    assert_eq!(
        (ui.edit.cursor().0, ui.edit.cursor().1),
        (1, second.chars().count())
    );
    ui.key(KeyEvent::new(K::Char('b'), Mod::CONTROL));
    assert_eq!(ui.edit.cursor().1, second.chars().count() - 1);
}
#[test]
fn control_a_e_edit_a_live_command_at_both_ends() {
    let mut ui = ui();
    ui.commands.set_live("post ping");
    for (c, m) in [
        ('a', Mod::CONTROL),
        ('/', Mod::NONE),
        ('e', Mod::CONTROL),
        ('!', Mod::NONE),
    ] {
        ui.key(KeyEvent::new(K::Char(c), m));
    }
    assert_eq!(ui.commands.live(), "/post ping!");
}

#[test]
fn up_down_and_reverse_search() {
    let mut h = History::default();
    h.push("read file");
    h.push("test");
    h.push("read more");
    assert_eq!(h.recall(true, "draft".into()), "read more");
    assert_eq!(h.recall(true, "read more".into()), "test");
    assert_eq!(h.recall(false, "test".into()), "read more");
    assert_eq!(h.recall(false, "read more".into()), "draft");
    assert_eq!(h.search("READ"), ["read more", "read file"]);
}

#[test]
fn older_prompts_are_deduplicated_and_never_displace_the_draft() {
    let mut h = History::default();
    h.push("recent");
    h.older(vec![
        "recent".into(),
        "prior".into(),
        "prior".into(),
        "old".into(),
    ]);
    assert_eq!(h.search(""), ["recent", "prior", "old"]);
    assert_eq!(h.recall(true, "unfinished".into()), "recent");
    assert_eq!(h.recall(false, "".into()), "unfinished");
}
