//! Follow-ups wait for the current answer and all its workers. A ready
//! follow-up takes precedence over further automatic persistent work.
//! Its contents never enter the active inbox or go through slash dispatch.
use super::*;

mod schedule;
pub(super) use schedule::{Next, QueuedTurn, TurnQueue};

impl Ui {
    pub(super) fn saved_queue(&self) -> Option<Vec<(String, Mode)>> {
        self.queue.save.then(|| {
            self.queue
                .items
                .iter()
                .filter(|t| t.images.is_empty() && t.staged.len() == 0)
                .map(|t| (self.pastes.expand(&t.draft), t.mode))
                .collect()
        })
    }
    pub(super) fn sync_queue(&mut self) -> bool {
        if !self.queue.dirty {
            return true;
        }
        self.queue.dirty = false;
        let waiting = self.saved_queue();
        if let Some(log) = &mut self.journal
            && let Err(e) = log.save_queue(waiting)
        {
            self.queue.save = false;
            self.note(
                format!("Queue save failed · {e:#} · recovery disabled"),
                GOLD,
            );
            return false;
        }
        true
    }
    pub(super) fn restore_queue(&mut self, items: Vec<(String, Mode)>) {
        self.queue.save = true;
        self.queue.items = items
            .into_iter()
            .map(|(text, mode)| QueuedTurn {
                draft: self.pastes.fold(text),
                mode,
                images: vec![],
                staged: Default::default(),
            })
            .collect();
        self.queue.paused = !self.queue.items.is_empty();
        if self.queue.paused {
            self.note(
                "Recovered waiting prompts · paused · /queue to inspect · /queue resume to run",
                GOLD,
            );
        }
    }
    pub(super) fn queue_command(&mut self, arg: &str) {
        let arg = arg.trim();
        if matches!(arg, "save on" | "save off") {
            if self.journal.is_none() {
                self.note("Queue recovery requires session logging", GOLD);
                return;
            }
            self.queue.save = arg == "save on";
            self.queue.dirty = true;
            if self.sync_queue() {
                let note = if self.queue.save {
                    "Recovery on · plain text turns saved in the journal · turns with attachments or command results excluded"
                } else {
                    "Recovery off · old records remain in the journal"
                };
                self.note(note, GOLD);
            }
            return;
        }
        let (action, rest) = arg.split_once(char::is_whitespace).unwrap_or((arg, ""));
        if action == "resume" {
            self.resume_queued();
            return;
        }
        if action == "pause" {
            self.queue.pause();
        } else if !action.is_empty() {
            let rest = rest.trim();
            let (number, text) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
            let Some(index) = number
                .parse::<usize>()
                .ok()
                .and_then(|n| n.checked_sub(1))
                .filter(|i| *i < self.queue.items.len())
            else {
                self.note("Use /queue edit N text or /queue remove N", GOLD);
                return;
            };
            match action {
                "remove" if text.is_empty() => {
                    self.queue.items.remove(index);
                }
                "edit" if !text.trim().is_empty() => {
                    self.queue.items[index].draft = self.pastes.fold(self.pastes.expand(text))
                }
                _ => {
                    self.note("Use /queue edit N text or /queue remove N", GOLD);
                    return;
                }
            }
            if self.queue.items.is_empty() {
                self.queue.paused = false;
            }
            self.queue.notify();
        }
        let mut lines = vec![];
        for (turn, _) in &self.queue.steering {
            lines.push(format!(
                "Before next step · {}",
                self.pastes.expand(&turn.draft)
            ));
        }
        for (i, turn) in self.queue.items.iter().enumerate() {
            lines.push(format!(
                "{} · {} · {} images · {} commands · {}",
                i + 1,
                if self.queue.paused {
                    "paused"
                } else {
                    "after answer"
                },
                turn.images.len(),
                turn.staged.len(),
                self.pastes.expand(&turn.draft)
            ));
        }
        if lines.is_empty() {
            lines.push("Queue empty".into());
        }
        self.note(lines.join("\n"), LILAC);
    }
    pub(super) fn queue_turn(&mut self) {
        let text = self
            .pastes
            .expand(input::unquote_prompt(&self.edit.lines().join("\n")));
        let text = if text.trim().is_empty() {
            if self.images.is_empty() {
                return;
            }
            "Describe the attached images.".to_owned()
        } else {
            text
        };
        // Only a manual prompt should start another persistent run.
        let mode = if self.active == Mode::Persistent || self.mode == Mode::Persistent {
            Mode::Chat
        } else {
            self.mode
        };
        self.queue.enqueue(QueuedTurn {
            // Freeze literal paste markers before later drafts can reuse them.
            draft: self.pastes.fold(text),
            images: std::mem::take(&mut self.images),
            staged: std::mem::take(&mut self.staged),
            mode,
        });
        self.edit = editor("");
        self.can_restore = false;
        self.history.reset();
        if !self.inputs.is_empty() {
            self.panel = Panel::Question;
        }
    }

    pub(super) fn recall_queued(&mut self) {
        if !self.edit.is_empty() || !self.images.is_empty() {
            self.hint = "Empty the draft before recalling a queued turn".into();
            return;
        }
        if let Some(mut turn) = self.queue.items.pop_back() {
            self.edit = editor(&input::quote_prompt(&turn.draft));
            self.images = turn.images;
            turn.staged.append(&mut self.staged);
            self.staged = turn.staged;
            self.can_restore = false;
            self.history.reset();
            if self.queue.items.is_empty() {
                self.queue.paused = false;
            }
            self.queue.notify();
        }
    }

    pub(super) fn resume_queued(&mut self) {
        self.queue.resume();
        self.start_queued();
    }

    pub(super) fn start_queued(&mut self) {
        if self.busy() {
            return;
        }
        let Some(mut turn) = self.queue.take_ready() else {
            return;
        };
        if let Err(err) = self.launch(&turn.draft, turn.mode, &mut turn.images, &mut turn.staged) {
            self.queue.rejected(turn);
            self.note(format!("Queue paused · {err:#}"), GOLD);
        }
    }
}

#[cfg(test)]
mod tests;
