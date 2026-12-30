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

#[tokio::test]
async fn a_buffered_enter_cannot_approve_a_plan_before_the_first_render() -> Result<()> {
    let (_root, mut ui, mut model) = testing::project()?;
    ui.submit("/plan write a greeting");
    let request = model.next(&mut ui).await;
    let enter = Event::Key(KeyEvent::new(K::Enter, Mod::NONE));
    let mut buffered = VecDeque::from([enter.clone(), enter.clone()]);
    request.answer("Write greeting.txt");
    // The provider finished between reading the keyboard batch and drawing
    // the next frame. The pending keys belong to the old screen.
    tokio::time::timeout(Duration::from_secs(2), async {
        while !ui.run.as_ref().unwrap().task.is_finished() {
            tokio::task::yield_now().await;
        }
    })
    .await?;
    assert!(ui.buffered_submission(&mut buffered).is_none());
    ui.tick().await;
    assert!(!ui.busy(), "an unseen decision started implementation");
    assert!(testing::render(&mut ui, 90, 6).contains("Plan ready"));
    ui.input(enter);
    let approved = model.next(&mut ui).await;
    assert!(approved.tools.iter().any(|tool| tool == "write"));
    approved.answer("implemented");
    model.finish(&mut ui, "implemented").await;
    Ok(())
}
