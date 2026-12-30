use super::*;
use event::Event;

#[tokio::test]
async fn disconnect_checkpoints_undelivered_input_before_going_idle() -> Result<()> {
    let (_root, mut ui, mut model) = testing::project()?;
    ui.submit("/queue save on");
    ui.submit("original");
    let _held = model.next(&mut ui).await;
    let enter = KeyEvent::new(K::Enter, Mod::NONE);
    ui.input(Event::Paste("correct this".into()));
    ui.input(Event::Key(enter));
    ui.input(Event::Paste("later".into()));
    ui.input(Event::Key(KeyEvent::new(K::Tab, Mod::NONE)));
    ui.input(Event::Paste("my draft".into()));
    ui.input(Event::Key(KeyEvent {
        kind: event::KeyEventKind::Release,
        ..enter
    }));
    assert!(ui.tick().await.is_some());
    ui.run.as_mut().unwrap().updates.close();
    assert!(ui.tick().await.is_none());
    assert!(!ui.busy() && ui.queue.paused);
    assert_eq!(ui.edit.lines(), ["my draft"]);
    let saved = ui.journal.as_ref().unwrap().load("latest")?;
    assert_eq!(
        saved.waiting,
        Some(vec![
            ("correct this".into(), Mode::Chat),
            ("later".into(), Mode::Chat)
        ])
    );
    Ok(())
}
