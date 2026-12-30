use super::*;

fn turn(text: &str) -> QueuedTurn {
    QueuedTurn {
        draft: text.into(),
        images: vec![],
        staged: Default::default(),
        mode: Mode::Chat,
    }
}

#[test]
fn cancelled_and_rejected_turns_stay_in_order_until_explicit_resume() {
    let mut queue = TurnQueue::default();
    let ready = queue.watch();
    queue.enqueue(turn("first"));
    queue.enqueue(turn("second"));
    assert!(*ready.borrow());
    assert_eq!(queue.finished(false), Next::Wait);
    assert!(!*ready.borrow());
    assert!(queue.take_ready().is_none());
    queue.resume();
    let first = queue.take_ready().unwrap();
    queue.rejected(first);
    assert_eq!(queue.finished(true), Next::Wait);
    assert!(!*ready.borrow());
    queue.resume();
    assert_eq!(queue.take_ready().unwrap().draft, "first");
    assert_eq!(queue.finished(true), Next::Run);
    assert_eq!(queue.take_ready().unwrap().draft, "second");
    assert_eq!(queue.finished(true), Next::Suggest);
    assert!(!*ready.borrow());
}

#[test]
fn undelivered_steering_pauses_followups_even_after_success() {
    let mut queue = TurnQueue::default();
    let (tx, rx) = tokio::sync::oneshot::channel();
    queue.steering.push((turn("correction"), rx));
    queue.enqueue(turn("later"));
    drop(tx);
    assert_eq!(queue.finished(true), Next::Wait);
    assert!(queue.take_ready().is_none());
    queue.resume();
    assert_eq!(queue.take_ready().unwrap().draft, "correction");
}
