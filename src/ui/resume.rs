use super::*;
use crate::sessions::Saved;
use anyhow::Context;

impl Ui {
    pub(super) fn session_command(&mut self, cmd: &str, arg: &str) -> Result<()> {
        let list = cmd == "/sessions" || (cmd == "/resume" && arg.is_empty());
        if !list {
            ensure!(
                self.queue.items.is_empty(),
                "Waiting prompts · use /queue resume or /queue remove N before switching conversations"
            );
            self.flush_queue()?;
        }
        let journal = self
            .journal
            .as_ref()
            .context("Session logs disabled · --no-log")?;
        if list {
            self.saved_sessions = journal.list()?;
            if self.saved_sessions.is_empty() {
                self.note("No saved conversations in this workspace", MUTED);
            } else {
                self.open(Panel::Sessions);
            }
            return Ok(());
        }
        let id = if arg.is_empty() {
            journal.id().unwrap_or("latest")
        } else {
            arg
        };
        let saved = journal.load_for_resume(id)?;
        let model = saved.target.find(&self.list)?.clone();
        if !self
            .choice
            .as_ref()
            .is_some_and(|m| sessions::Target::from(m) == saved.target)
        {
            self.use_model(model);
        }
        self.restore(saved, "");
        Ok(())
    }

    fn restore_interruption(&mut self, turn: &sessions::Turn, recovered: usize) {
        let latest = turn.steering.last().unwrap_or(&turn.prompt);
        let draft = self.pastes.fold(clean(latest));
        // A correction is a separate message, even if its parent was a command.
        let explicit = turn.command.is_some() && turn.steering.is_empty();
        let recovered_turn = if explicit {
            Turn::command(draft, turn.mode)
        } else {
            Turn::new(draft, turn.mode)
        };
        self.edit = recovered_turn.editable(self.default_mode);

        let mut hint = if self.context.followup.available() {
            "Interrupted follow-up restored as a draft · send it or type ‘continue’ in the same mode to include it."
        } else if recovered == 0 {
            "The unfinished request is only in the draft · send it in full. Typing ‘continue’ won't include it."
        } else {
            "Unfinished prompt restored as a draft · check for prior edits before retrying"
        }.to_owned();
        let current = self.default_mode;
        if turn.mode != current {
            let name = sessions::mode_name(turn.mode);
            let how = if turn.mode == Mode::Plan || (explicit && recovered == 0) {
                format!("The restored draft stays in /{name}")
            } else if recovered == 0 {
                format!("Prefix the draft with /{name} to resume in {:?}", turn.mode)
            } else {
                format!("Use /{name} continue to resume in {:?}", turn.mode)
            };
            hint.push_str(&format!("\nPlain messages use {current:?} · {how}"));
        }
        self.note(hint, GOLD);
    }

    pub(super) fn restore(&mut self, mut saved: Saved, first: &str) {
        self.clear();
        self.open(Panel::None);
        self.history = History::default();
        self.history_loaded = false;
        self.edit = editor("");
        let len = saved.turns.len();
        self.note(
            format!("Resumed {} · {len} turn(s)", saved.target.label),
            MINT,
        );
        let mut omitted = 0;
        for (i, t) in saved.turns.iter().enumerate() {
            self.history.remember(&t.prompt, t.command);
            for message in &t.steering {
                self.history.push(message);
            }
            self.planning.begin(t.mode, &t.prompt);
            self.planning.steer(&t.steering);
            omitted += t.images;
            if let Some(answer) = &t.answer {
                self.last_answer = clean(answer);
                self.last_prompt = t.prompt.clone();
            }
            if i + 4 >= len {
                for message in t.prompts() {
                    self.note(format!("› {message}"), MINT);
                }
                if t.answer.is_none() {
                    for action in t.details() {
                        self.note(format!("  · {action}"), GOLD)
                    }
                }
                self.note(t.response(), MUTED);
            }
        }
        if let Some(turn) = saved.turns.last().filter(|t| t.answer.is_some())
            && (turn.mode.is_persistent() || turn.mode == Mode::Goal)
        {
            self.note(selection::ANSWER_HINT, MUTED);
            if turn.mode == Mode::PersistentSwarm
                && first.is_empty()
                && saved.waiting.as_ref().is_none_or(Vec::is_empty)
            {
                self.note("  Persistent swarm idle", GOLD);
                let hint = if self.default_mode == Mode::PersistentSwarm {
                    "  Type continue or send a task"
                } else {
                    "  /persistent-swarm continue"
                };
                self.note(hint, LILAC);
            }
        }
        if omitted > 0 {
            self.note(
                format!("  {omitted} image(s) omitted · reattach if needed"),
                GOLD,
            );
        }
        self.context.followup = std::mem::take(&mut saved.followup);
        if let Some(turn) = saved.turns.last().filter(|t| t.answer.is_none()) {
            if first.is_empty() {
                self.restore_interruption(turn, saved.recovery);
            } else if saved.recovery == 0
                && !(self.context.followup.available()
                    && first.trim().eq_ignore_ascii_case("continue"))
            {
                self.note("New prompt supplied · the interrupted request isn't in model history. Use ↑ to recall it.", GOLD);
            }
        }
        if saved
            .turns
            .last()
            .is_some_and(|t| t.kind == sessions::AnswerKind::Proposal)
        {
            // A restored session must never turn Enter on a new draft into approval.
            self.defer_plan();
        }
        if let Some(queue) = saved.waiting.take() {
            self.restore_queue(queue);
        }
        self.context.recovery = saved.recovery;
        self.session = self
            .journal
            .as_mut()
            .expect("saved session needs a journal")
            .resume(saved);
        self.recount();
        if let Some(hint) = self.context.history.resume_hint() {
            self.note(hint, GOLD);
        }
        for p in &self.session.posts {
            self.board.push(p.clone(), None);
            if p.from == "you" {
                continue;
            }
            let m = self.members.entry(p.from.clone()).or_default();
            m.phase = Phase::Finished(End::Saved);
            m.transcript.push(Line::from(clean(&p.message)));
        }
    }

    pub(super) fn log_start(&mut self, prompt: sessions::Prompt<'_>, images: usize) -> Result<()> {
        let waiting = self.saved_queue();
        if let (Some(log), Some(model)) = (&mut self.journal, &self.choice) {
            log.begin_with_queue(&model.into(), prompt, images, &self.session, waiting)?;
            // The prompt and remaining queue share one journal record.
            self.queue.checkpointed();
        }
        Ok(())
    }

    fn delivered_input(&mut self) -> Vec<String> {
        let messages: Vec<_> = self
            .queue
            .take_delivered()
            .into_iter()
            .map(|draft| self.pastes.expand(&draft))
            .collect();
        self.planning.steer(&messages);
        messages
    }

    pub(super) fn log_interruption(&mut self) {
        let steering = self.delivered_input();
        let mut actions = vec![];
        if let Some(log) = &mut self.journal {
            let result = log.interrupted_input(&steering);
            actions = log.interrupt();
            if let Err(err) = result {
                self.note(format!("Could not save corrections · {err:#}"), GOLD);
            }
        }
        self.context.recovery = self.context.followup.interrupt(
            &mut self.session,
            &self.last_prompt,
            &actions,
            &steering,
        );
        self.recount();
    }
    pub(super) fn log_finish(&mut self, answer: Option<&str>, kind: sessions::AnswerKind) {
        let Some(answer) = answer else {
            return self.log_interruption();
        };
        self.context.recovery = 0;
        self.context.followup = Default::default();
        let steering = self.delivered_input();
        if let Some(log) = &mut self.journal
            && let Err(err) = log.finish(&self.session, answer, kind, steering)
        {
            self.queue.pause();
            self.note(
                format!("  ! Could not save reply: {err:#}"),
                Color::LightRed,
            );
        }
    }
}

#[cfg(test)]
mod tests;
