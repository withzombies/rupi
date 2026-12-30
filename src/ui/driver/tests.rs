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

#[tokio::test]
async fn enter_can_steer_before_the_first_terminal_refresh_and_tab_still_waits() -> Result<()> {
    let (_root, mut ui, mut model) = testing::project()?;
    ui.submit("start");
    // No tick, yield or model event between launching and the next key batch.
    let mut keys = VecDeque::from([
        Event::Paste("check first".into()),
        Event::Key(KeyEvent::new(K::Enter, Mod::NONE)),
        Event::Paste("later".into()),
        Event::Key(KeyEvent::new(K::Tab, Mod::NONE)),
    ]);
    assert!(ui.buffered_submission(&mut keys).is_none());
    assert_eq!(ui.queue.steering.len(), 1, "{}", ui.hint);
    assert_eq!(ui.queue.items.len(), 1);
    let first = model.next(&mut ui).await;
    assert_eq!(first.users, ["start", "check first"]);
    first.answer("checked");
    let queued = model.next(&mut ui).await;
    assert_eq!(queued.users, ["start", "check first", "later"]);
    queued.answer("done");
    model.finish(&mut ui, "done").await;
    Ok(())
}

#[tokio::test]
async fn stopping_before_the_first_refresh_recovers_an_immediate_correction() -> Result<()> {
    let (_root, mut ui, _) = testing::project()?;
    ui.submit("/goal check");
    ui.input(Event::Paste("and test it".into()));
    ui.input(Event::Key(KeyEvent::new(K::Enter, Mod::NONE)));
    ui.cancel();
    assert!(ui.edit.is_empty());
    assert!(ui.queue.paused);
    assert_eq!(ui.queue.items.len(), 1);
    assert_eq!(ui.queue.items[0].draft, "and test it");
    Ok(())
}
