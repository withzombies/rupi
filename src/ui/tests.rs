use super::*;

#[tokio::test]
async fn model_outage_and_switch_keep_state() {
    let mut ui = testing::ui_with_model();
    ui.session.messages.push(Message::User("original".into()));
    ui.edit = editor("waiting");
    ui.queue_turn();
    ui.queue.pause();
    ui.list = Catalog::default();
    ui.refresh_choice();
    assert!(ui.list.errors[0].contains("retry"));
    let mut other = ui.choice.clone().unwrap();
    other.id = "other".into();
    ui.list.models.push(other);
    ui.choose(1);
    assert_eq!(ui.choice.unwrap().id, "other");
    assert_eq!(ui.queue.items[0].draft, "waiting");
    assert_eq!(ui.session.messages.len(), 1);
}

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
