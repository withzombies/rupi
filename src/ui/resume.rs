use super::*;
use crate::sessions::Saved;
use anyhow::Context;

impl Ui {
    pub(super) fn session_command(&mut self, cmd: &str, arg: &str) -> Result<()> {
        let journal = self
            .journal
            .as_ref()
            .context("Session logs disabled · --no-log")?;
        if cmd == "/sessions" || (cmd == "/resume" && arg.is_empty()) {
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
        ensure!(
            self.queue.items.is_empty(),
            "Waiting prompts · use /queue resume or /queue remove N before switching conversations"
        );
        let saved = journal.load_for_resume(id)?;
        let model = saved.target.find(&self.list)?.clone();
        if !self
            .choice
            .as_ref()
            .is_some_and(|m| sessions::Target::from(m) == saved.target)
        {
            self.use_model(model);
        }
        self.restore(saved);
        Ok(())
    }

    pub(super) fn restore(&mut self, mut saved: Saved) {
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
            for message in t.prompts() {
                self.history.push(message);
            }
            omitted += t.images;
            if let Some(answer) = &t.answer {
                self.last_answer = clean(answer);
                self.last_prompt = t.prompt.clone();
            } else if i + 1 == len {
                let latest = t.steering.last().unwrap_or(&t.prompt);
                let draft = self.pastes.fold(clean(latest));
                self.edit = Turn::new(draft, t.mode).editable(self.default_mode);
            }
            if i + 4 >= len {
                for message in t.prompts() {
                    self.note(format!("› {message}"), MINT);
                }
                if t.answer.is_none() {
                    for action in &t.actions {
                        self.note(format!("  · {action}"), GOLD)
                    }
                }
                self.note(t.response(), MUTED);
            }
        }
        if omitted > 0 {
            self.note(
                format!("  {omitted} image(s) omitted · reattach if needed"),
                GOLD,
            );
        }
        if let Some(turn) = saved.turns.last().filter(|t| t.answer.is_none()) {
            self.note(turn.resume_hint(self.default_mode), GOLD);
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
            self.board.push(p.clone());
            if p.from == "you" {
                continue;
            }
            let m = self.members.entry(p.from.clone()).or_default();
            m.phase = Phase::Finished(End::Saved);
            m.transcript.push(Line::from(clean(&p.message)));
        }
    }

    pub(super) fn log_start(&mut self, task: &str, mode: Mode, images: usize) -> Result<()> {
        let waiting = self.saved_queue();
        if let (Some(log), Some(model)) = (&mut self.journal, &self.choice) {
            log.begin_with_queue(&model.into(), task, mode, images, &self.session, waiting)?;
            // The prompt and remaining queue share one journal record.
            self.queue.checkpointed();
        }
        Ok(())
    }

    fn delivered_input(&mut self) -> Vec<String> {
        self.queue
            .take_delivered()
            .into_iter()
            .map(|draft| self.pastes.expand(&draft))
            .collect()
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
        self.context.recovery = sessions::remember_interruption(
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
