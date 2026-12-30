use super::*;
use testing::{key, ui};

#[test]
fn permission_uses_the_selected_action_independently_of_its_display_label() {
    let mut ui = ui();
    for (keycode, allowed) in [(K::Enter, false), (K::Char('y'), true), (K::Esc, false)] {
        let (mut prompt, mut result) = Prompt::approval("Write?".into());
        prompt.options = vec!["Skip".into(), "Confirm".into()];
        ui.request_input(prompt);
        key(&mut ui, K::Char('j'), Mod::NONE);
        assert_eq!(ui.scroll.offset, 4);
        key(&mut ui, K::PageDown, Mod::NONE);
        assert_eq!(ui.scroll.offset, 12);
        key(&mut ui, K::PageUp, Mod::NONE);
        key(&mut ui, K::Char('k'), Mod::NONE);
        assert_eq!(ui.scroll.offset, 0);
        key(&mut ui, keycode, Mod::NONE);
        assert_eq!(result.try_recv().unwrap(), allowed);
    }
}

#[test]
fn a_withdrawn_question_cannot_transfer_its_answer_to_the_next_one() {
    let mut ui = ui();
    let (first, withdrawn) = Prompt::question("Where?".into(), vec![]);
    let (second, mut answer) = Prompt::question("Which?".into(), vec!["red".into(), "blue".into()]);
    ui.request_input(first);
    ui.paste_text("nowhere");
    ui.request_input(second);
    drop(withdrawn);
    ui.prune_prompts();
    assert!(ui.answer.is_empty() && ui.panel == Panel::Question);
    key(&mut ui, K::Down, Mod::NONE);
    key(&mut ui, K::Up, Mod::NONE);
    key(&mut ui, K::Enter, Mod::NONE);
    assert_eq!(answer.try_recv().unwrap().as_deref(), Some("red"));
    assert!(ui.panel == Panel::None);
}
