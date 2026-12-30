//! Follow-up scheduling and delivery receipts, independent of the editor.
use super::*;

#[derive(Default)]
pub(in crate::ui) struct TurnQueue {
    pub items: VecDeque<QueuedTurn>,
    pub paused: bool,
    pub save: bool,
    dirty: bool,
    pub steering: Vec<(QueuedTurn, tokio::sync::oneshot::Receiver<()>)>,
    delivered: Vec<String>,
    ready: tokio::sync::watch::Sender<bool>,
}

pub(in crate::ui) struct QueuedTurn {
    pub draft: String,
    pub images: Vec<Image>,
    pub staged: shell::Staged,
    pub mode: Mode,
}

#[derive(Debug, PartialEq, Eq)]
pub(in crate::ui) enum Next {
    Wait,
    Run,
    Suggest,
}

impl TurnQueue {
    pub fn finished(&mut self, success: bool) -> Next {
        self.prune();
        if !success || !self.steering.is_empty() {
            self.recover();
            Next::Wait
        } else if self.paused {
            Next::Wait
        } else if self.items.is_empty() {
            Next::Suggest
        } else {
            Next::Run
        }
    }

    pub fn enqueue(&mut self, turn: QueuedTurn) {
        self.items.push_back(turn);
        self.notify();
    }

    pub fn take_ready(&mut self) -> Option<QueuedTurn> {
        if self.paused {
            return None;
        }
        self.remove(0)
    }

    pub fn retract(&mut self) -> Option<QueuedTurn> {
        self.remove(self.items.len().checked_sub(1)?)
    }

    pub fn remove(&mut self, index: usize) -> Option<QueuedTurn> {
        let turn = self.items.remove(index)?;
        if self.items.is_empty() {
            self.paused = false;
        }
        self.notify();
        Some(turn)
    }

    pub fn set_recovery(&mut self, enabled: bool) {
        self.save = enabled;
        self.dirty = true;
    }

    pub fn needs_checkpoint(&self) -> bool {
        self.dirty
    }

    pub fn checkpointed(&mut self) {
        self.dirty = false;
    }

    pub fn rejected(&mut self, turn: QueuedTurn) {
        self.items.push_front(turn);
        self.pause();
    }

    pub fn resume(&mut self) {
        self.paused = false;
        self.notify();
    }

    pub fn watch(&self) -> tokio::sync::watch::Receiver<bool> {
        self.ready.subscribe()
    }

    pub(super) fn notify(&mut self) {
        self.dirty |= self.save;
        self.ready
            .send_replace(!self.paused && !self.items.is_empty());
    }

    pub fn prune(&mut self) {
        self.steering.retain_mut(|(turn, receipt)| {
            if receipt.try_recv().is_ok() {
                self.delivered.push(std::mem::take(&mut turn.draft));
                false
            } else {
                true
            }
        });
    }
    pub fn take_delivered(&mut self) -> Vec<String> {
        std::mem::take(&mut self.delivered)
    }
    pub fn recover(&mut self) {
        // Close first so delivery cannot race the decision to requeue.
        for (_, receipt) in &mut self.steering {
            receipt.close();
        }
        self.prune();
        for (turn, _) in self.steering.drain(..).rev() {
            self.items.push_front(turn);
        }
        self.pause();
    }
    pub fn pause(&mut self) {
        self.paused = !self.items.is_empty();
        self.notify();
    }
}

#[cfg(test)]
mod tests {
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
}
