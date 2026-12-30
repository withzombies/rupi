use super::*;
use crate::ui::testing::{render, ui};

mod attachments;

#[test]
fn long_paste_is_one_edit_and_history_resolves_it_again() {
    let mut u = ui();
    u.edit = editor("λ before ");
    let body = " body\n".repeat(300);
    u.paste_text(&body);
    assert_eq!(u.edit.lines(), ["λ before [pasted 301 lines #1]"]);
    assert!(render(&mut u, 40, 8).contains("[pasted 301 lines #1]"));
    u.key(KeyEvent::new(K::Backspace, Mod::NONE));
    assert_eq!(u.edit.lines(), ["λ before "]);
    u.paste_text(&body);
    u.edit.insert_str("after");
    let expected = format!("λ before {body}after");
    let sent = u.key(KeyEvent::new(K::Enter, Mod::NONE)).unwrap();
    assert_eq!(u.pastes.expand(&sent), expected);
    u.history.push(&expected);
    u.key(KeyEvent::new(K::Char('p'), Mod::CONTROL));
    assert!(u.edit.lines()[0].contains("[pasted 301 lines #"));
    assert_eq!(u.pastes.expand(&u.edit.lines().join("\n")), expected);
    u.key(KeyEvent::new(K::Char('n'), Mod::CONTROL));
    assert_eq!(u.edit.lines(), [""]);
}
#[test]
fn short_paste_keeps_indentation_and_final_newline_on_submit() {
    let mut u = ui();
    u.paste_text("    line one\r\n\tline two\r\n");
    let draft = u.key(KeyEvent::new(K::Enter, Mod::NONE)).unwrap();
    u.submit(&draft);
    // No model is selected, so the exact submitted prompt is restored.
    assert_eq!(u.edit.lines().join("\n"), "    line one\n\tline two\n");
}

#[test]
fn recalled_text_cannot_expand_a_marker_from_a_different_paste() {
    let mut u = ui();
    let draft = "important draft\n".repeat(220);
    u.paste_text(&draft);
    let marker = u.edit.lines()[0].clone();
    let literal = format!("Documentation says {marker}");
    u.history.push(&literal);
    u.key(KeyEvent::new(K::Up, Mod::NONE));
    assert_eq!(u.pastes.expand(&u.edit.lines().join("\n")), literal);
    u.key(KeyEvent::new(K::Down, Mod::NONE));
    assert_eq!(u.edit.lines(), [marker]);
    assert_eq!(u.pastes.expand(&u.edit.lines().join("\n")), draft);
}

#[test]
fn large_saved_prompts_fold_on_search_and_survive_a_model_change() {
    let mut u = ui();
    let prior = "  prior λ\n".repeat(1800);
    u.history.push(&prior);
    u.open(Panel::History);
    u.key(KeyEvent::new(K::Enter, Mod::NONE));
    assert_eq!(u.edit.lines().len(), 1);
    u.clear();
    assert_eq!(u.pastes.expand(&u.edit.lines().join("\n")), prior);
}

#[test]
fn picker_copy_and_kill_undo_preserve_the_whole_message() {
    let mut u = ui();
    let long = "λ word\n".repeat(80);
    u.history.push(&long);
    u.open(Panel::History);
    assert_eq!(u.picker_text().unwrap(), long);
    u.open(Panel::None);
    u.edit = editor("restore this");
    for key in [K::Char('w'), K::Char('u'), K::Esc] {
        u.key(KeyEvent::new(
            key,
            if key == K::Esc {
                Mod::NONE
            } else {
                Mod::CONTROL
            },
        ));
        assert_ne!(u.edit.lines(), ["restore this"]);
        u.key(KeyEvent::new(K::Char('y'), Mod::CONTROL));
        assert_eq!(u.edit.lines(), ["restore this"]);
    }
    u.key(KeyEvent::new(K::Char('j'), Mod::CONTROL));
    assert_eq!(u.edit.lines(), ["restore this", ""]);
}

fn copied(ui: &mut Ui) -> String {
    let Content::Text(text) = ui.clipboard.paste().unwrap() else {
        panic!("expected text")
    };
    text
}

#[test]
fn copy_and_paste_shortcuts_use_the_current_answer_and_respect_focus() {
    let mut ui = testing::ui();
    ui.last_answer = "previous answer".into();
    ui.partial_answer = "now streaming λ".into();
    ui.key(KeyEvent::new(K::Char('y'), Mod::CONTROL));
    assert_eq!(copied(&mut ui), "now streaming λ");
    ui.key(KeyEvent::new(K::Char('v'), Mod::CONTROL));
    assert_eq!(ui.edit.lines(), ["now streaming λ"]);
    ui.clear_draft();
    ui.commands.set_live("/queue");
    ui.key(KeyEvent::new(K::Char('y'), Mod::CONTROL));
    assert!(ui.edit.is_empty());
    ui.commands.set_live("");
    ui.key(KeyEvent::new(K::Char('y'), Mod::CONTROL));
    assert_eq!(ui.edit.lines(), ["now streaming λ"]);
}

#[tokio::test]
async fn repeated_copy_of_a_selection_does_not_cancel_the_active_turn() {
    let mut ui = testing::ui_with_model();
    ui.start("working", Mode::Chat);
    ui.edit = editor("first\nλ雪");
    ui.edit.select_all();
    for _ in 0..2 {
        ui.key(KeyEvent::new(K::Char('c'), Mod::CONTROL));
        assert!(ui.busy());
        assert_eq!(copied(&mut ui), "first\nλ雪");
    }
    ui.cancel();
}

#[test]
fn only_main_editor_selections_expand_folded_text() {
    let mut ui = testing::ui();
    let body = "my draft\n".repeat(200);
    ui.paste_text(&body);
    let marker = ui.edit.lines()[0].clone();
    ui.edit.select_all();
    ui.clipboard_key(KeyEvent::new(K::Char('c'), Mod::CONTROL));
    assert_eq!(copied(&mut ui), body);
    ui.panel = Panel::Question;
    ui.answer = editor(&marker);
    ui.answer.select_all();
    ui.clipboard_key(KeyEvent::new(K::Char('c'), Mod::CONTROL));
    assert_eq!(copied(&mut ui), marker);
    ui.commands.set_live(&format!("/post {marker}"));
    ui.commands.live.select_all();
    ui.clipboard_key(KeyEvent::new(K::Char('c'), Mod::CONTROL));
    assert_eq!(copied(&mut ui), format!("/post {marker}"));
}

#[test]
fn pasting_into_a_live_command_cannot_attach_an_image_to_a_different_draft() -> Result<()> {
    let mut ui = testing::ui_with_model();
    ui.submit("/vision on");
    ui.clipboard = Box::new(testing::MemoryClipboard(Some(Content::Picture(
        Image::new("image/png", b"example")?,
    ))));
    ui.commands.set_live("/queue edit 1 ");
    ui.clipboard_key(KeyEvent::new(K::Char('v'), Mod::CONTROL));
    assert!(ui.images.is_empty());
    assert!(ui.hint.contains("main prompt"));
    ui.commands.set_live("");
    ui.clipboard_key(KeyEvent::new(K::Char('v'), Mod::CONTROL));
    assert_eq!(ui.images.len(), 1);
    Ok(())
}
