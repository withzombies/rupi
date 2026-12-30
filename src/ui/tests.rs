use super::*;

#[test]
fn solo_mode_and_checklist_fit() {
    let mut ui = testing::ui_with_model();
    ui.session.todos.push(Todo {
        step: "check".into(),
        status: Status::Pending,
    });
    let screen = testing::render(&mut ui, 60, 6);
    assert!(
        screen.contains("Chat") && screen.contains("0/1 checklist"),
        "{screen}"
    );
}
