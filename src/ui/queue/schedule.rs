//! Follow-up scheduling and delivery receipts, independent of the editor.
use super::*;

#[derive(Default)]
pub(in crate::ui) struct TurnQueue {
    pub items: VecDeque<Turn>,
    pub paused: bool,
    pub save: bool,
    pub(super) checkpoint: Checkpoint,
    pub steering: Vec<(Turn, tokio::sync::oneshot::Receiver<()>)>,
    delivered: Vec<String>,
    ready: tokio::sync::watch::Sender<bool>,
}

/// Retry failed writes on a change or an explicit session transition,
/// never on a frame timer.
#[derive(Default, PartialEq, Eq)]
pub(super) enum Checkpoint {
    #[default]
    Current,
    Pending,
    Failed,
}

#[derive(Debug, PartialEq, Eq)]
pub(in crate::ui) enum Next {
    Interrupted,
    Paused,
    Run,
    Idle,
}

impl TurnQueue {
    pub fn finished(&mut self, success: bool) -> Next {
        self.prune();
        if !success || !self.steering.is_empty() {
            self.recover();
            Next::Interrupted
        } else if self.paused {
            Next::Paused
        } else if self.items.is_empty() {
            Next::Idle
        } else {
            Next::Run
        }
    }

    pub fn enqueue(&mut self, turn: Turn) {
        self.items.push_back(turn);
        self.notify();
    }

    pub fn take_ready(&mut self) -> Option<Turn> {
        if self.paused {
            return None;
        }
        self.remove(0)
    }

    pub fn retract(&mut self) -> Option<Turn> {
        self.remove(self.items.len().checked_sub(1)?)
    }

    pub fn remove(&mut self, index: usize) -> Option<Turn> {
        let turn = self.items.remove(index)?;
        if self.items.is_empty() {
            self.paused = false;
        }
        self.notify();
        Some(turn)
    }

    pub fn set_recovery(&mut self, enabled: bool) {
        self.save = enabled;
        self.checkpoint = Checkpoint::Pending;
    }

    pub fn needs_checkpoint(&self) -> bool {
        self.checkpoint == Checkpoint::Pending
    }

    pub fn checkpointed(&mut self) {
        self.checkpoint = Checkpoint::Current;
    }

    pub fn rejected(&mut self, turn: Turn) {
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
        if self.save {
            self.checkpoint = Checkpoint::Pending;
        }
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
mod tests;
