//! Follow-ups wait for the current answer and all its workers. A ready
//! follow-up takes precedence over further automatic persistent work.
//! Its contents never enter the active inbox or go through slash dispatch.
use super::*;

mod command;
mod schedule;
use schedule::Checkpoint;
pub(super) use schedule::{Next, TurnQueue};

impl Ui {
    pub(super) fn leave_session(&mut self, cmd: &str, arg: &str) -> bool {
        let quit = matches!(cmd, "/quit" | "/exit");
        let force_discard =
            arg == "discard" && !self.queue.save && self.queue.checkpoint == Checkpoint::Failed;
        match arg {
            "discard" if self.queue.save => self.queue.set_recovery(false),
            "discard" => (),
            "" if quit && self.queue.save && self.queue.items.iter().all(Turn::can_save) => (),
            "" if !self.queue.items.is_empty() => {
                self.note(
                    format!("Waiting prompts · /queue to inspect or {cmd} discard to proceed"),
                    GOLD,
                );
                return false;
            }
            "" => (),
            _ => {
                self.note(format!("Use {cmd} or {cmd} discard"), GOLD);
                return false;
            }
        }
        // Always try to clear a stale checkpoint first. A permanently
        // unavailable journal must still allow an explicitly warned exit.
        if !self.sync_queue() && !force_discard {
            return false;
        }
        if !quit {
            self.clear();
            self.note("New conversation", MINT);
        }
        quit
    }

    pub(super) fn saved_queue(&self) -> Option<Vec<(String, Mode)>> {
        self.queue.save.then(|| {
            self.queue
                .items
                .iter()
                .filter(|turn| turn.can_save())
                .map(|t| (self.pastes.expand(&t.draft), t.purpose.mode()))
                .collect()
        })
    }

    /// A command can switch journals before the next terminal tick.
    pub(super) fn flush_queue(&mut self) -> Result<()> {
        if self.queue.checkpoint == Checkpoint::Current {
            return Ok(());
        }
        let waiting = self.saved_queue();
        if let Some(log) = &mut self.journal
            && let Err(e) = log.save_queue(waiting)
        {
            self.queue.checkpoint = Checkpoint::Failed;
            let retry = if self.queue.save {
                "retry with /queue save on or /quit"
            } else {
                "retry with /queue save off or use /quit discard to leave anyway"
            };
            bail!("Queue save failed · {e:#} · previously saved prompts may return · {retry}");
        }
        self.queue.checkpointed();
        Ok(())
    }

    pub(super) fn sync_queue(&mut self) -> bool {
        if let Err(error) = self.flush_queue() {
            self.note(error.to_string(), GOLD);
            return false;
        }
        true
    }

    pub(super) fn restore_queue(&mut self, items: Vec<(String, Mode)>) {
        self.queue.save = true;
        self.queue.items = items
            .into_iter()
            .map(|(text, mode)| Turn::new(self.pastes.fold(text), mode))
            .collect();
        self.queue.paused = !self.queue.items.is_empty();
        if self.queue.paused {
            self.note(
                "Recovered waiting prompts · paused · /queue to inspect · /queue resume to run",
                GOLD,
            );
        }
    }

    pub(super) fn queue_command(&mut self, arg: &str, origin: input::Source) {
        use command::Action;
        match command::parse(arg, self.queue.items.len()) {
            Err(usage) => {
                self.note(usage, GOLD);
                return;
            }
            Ok(Action::Save(enabled)) => {
                if self.journal.is_none() {
                    self.note("Queue recovery requires session logging", GOLD);
                    return;
                }
                self.queue.set_recovery(enabled);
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
            Ok(Action::Resume) => return self.resume_queued(),
            Ok(Action::Pause) => self.queue.pause(),
            Ok(Action::Remove(index)) => {
                self.queue.remove(index);
            }
            Ok(Action::Edit(index, text)) => {
                self.queue.items[index].draft = self.pastes.fold(origin.text(&self.pastes, text));
                self.queue.notify();
            }
            Ok(Action::Show) => (),
        }
        self.show_queue();
    }

    fn show_queue(&mut self) {
        let mut lines = vec![];
        for (turn, _) in &self.queue.steering {
            lines.push(format!(
                "Before next step · {}",
                self.pastes.expand(&turn.draft)
            ));
        }
        for (i, turn) in self.queue.items.iter().enumerate() {
            lines.push(format!(
                "{} · {} · {:?} · {} images · {} commands · {}",
                i + 1,
                if self.queue.paused {
                    "paused"
                } else {
                    "after answer"
                },
                turn.purpose.mode(),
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

    /// Capture exactly what the user sent, even if the draft includes a
    /// literal marker that will be assigned to a different paste later.
    fn followup(&mut self, message: String, mode: Mode) -> Turn {
        let mut turn = Turn::new(self.pastes.fold(message), mode);
        self.take_attachments(&mut turn);
        turn
    }

    /// Returns false and keeps the draft when the lead cannot take it.
    pub(super) fn steer_turn(&mut self, draft: &str) -> bool {
        if !self.images.is_empty() {
            self.hint = "Tab queues images for the next turn".into();
            return false;
        }
        let draft = input::unquote_prompt(draft);
        let message = self.pastes.expand(draft);
        if message.trim().is_empty() {
            return false;
        }
        let sent = self
            .run
            .as_ref()
            .and_then(|run| run.lead.as_ref())
            .context("turn starting")
            .and_then(|lead| lead.send_tracked(&message, self.staged.clone().resolve()));
        match sent {
            Ok(receipt) => {
                self.history.remember(&message, None);
                // Recovered corrections stay read-only for planning turns.
                // Other undelivered messages become ordinary chat.
                let mode = if self.mode() == Mode::Plan {
                    Mode::Plan
                } else {
                    Mode::Chat
                };
                let turn = self.followup(message, mode);
                self.queue.steering.push((turn, receipt));
                self.finish_submission();
                self.note(format!("› {draft}"), MINT);
                self.hint = "Queued for the lead".into();
                true
            }
            Err(e) => {
                self.hint = format!("{e} · draft kept · Tab queues a new turn");
                false
            }
        }
    }

    pub(super) fn queued_mode(&self) -> Mode {
        // Only a manual prompt should start another persistent run.
        if self.mode().yields_to_queue() || self.default_mode.yields_to_queue() {
            Mode::Chat
        } else {
            self.default_mode
        }
    }

    pub(super) fn queue_turn(&mut self) {
        let text = self
            .pastes
            .expand(input::unquote_prompt(&self.edit.lines().join("\n")));
        let text = attachments::caption(&text, self.images.len());
        if text.trim().is_empty() {
            return;
        }
        let mode = self.queued_mode();
        if let Some(cmd) = self.literal_command() {
            self.hint = format!("Queued as {mode:?} text · {cmd} won't run · Alt-Up recall");
        }
        let turn = self.followup(text.to_owned(), mode);
        self.queue.enqueue(turn);
        self.finish_submission();
    }

    fn finish_submission(&mut self) {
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
        if let Some(mut turn) = self.queue.retract() {
            self.edit = turn.editable(self.default_mode);
            self.images = turn.images;
            turn.staged.append(&mut self.staged);
            self.staged = turn.staged;
            self.can_restore = false;
            self.history.reset();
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
        if let Err(err) = self.launch(&mut turn) {
            self.queue.rejected(turn);
            self.note(format!("Queue paused · {err:#}"), GOLD);
        }
    }
}

#[cfg(test)]
mod tests;
