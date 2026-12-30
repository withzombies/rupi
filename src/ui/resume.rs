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
        let saved = journal.load(id)?;
        let model = saved.target.find(&self.list)?.clone();
        if !self
            .choice
            .as_ref()
            .is_some_and(|m| sessions::Target::from(m) == saved.target)
        {
            self.choice = Some(model);
            self.check_model = true;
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
            self.history.push(&t.prompt);
            omitted += t.images;
            if let Some(answer) = &t.answer {
                self.last_answer = clean(answer);
                self.last_prompt = t.prompt.clone();
            } else if i + 1 == len {
                self.edit = self.pastes.recall(&input::quote_prompt(&clean(&t.prompt)));
            }
            if i + 4 >= len {
                self.note(format!("› {}", t.prompt), MINT);
                if t.answer.is_none() {
                    for action in &t.actions {
                        self.note(format!("  · {action}"), GOLD)
                    }
                }
                self.note(t.answer.as_deref().unwrap_or("[interrupted]"), MUTED);
            }
        }
        if omitted > 0 {
            self.note(
                format!("  {omitted} image(s) omitted · reattach if needed"),
                GOLD,
            );
        }
        if saved.turns.last().is_some_and(|t| t.answer.is_none()) {
            self.note(
                "  Unfinished prompt restored as a draft · check for prior edits before retrying",
                GOLD,
            );
        }
        if let Some(queue) = saved.waiting.take() {
            self.restore_queue(queue);
        }
        self.session = self
            .journal
            .as_mut()
            .expect("saved session needs a journal")
            .resume(saved);
        self.recount();
        for p in &self.session.posts {
            self.board.push(p.clone());
            if p.from == "you" {
                continue;
            }
            let m = self.members.entry(p.from.clone()).or_default();
            m.done = true;
            m.state = "saved posts".into();
            m.lines.push(Line::from(clean(&p.message)));
        }
    }

    pub(super) fn log_start(&mut self, task: &str, mode: Mode, images: usize) -> Result<()> {
        let waiting = self.saved_queue();
        if let (Some(log), Some(model)) = (&mut self.journal, &self.choice) {
            log.begin_with_queue(&model.into(), task, mode, images, &self.session, waiting)?;
        }
        Ok(())
    }

    pub(super) fn log_interruption(&mut self) {
        if let Some(log) = &mut self.journal {
            sessions::remember_interruption(&mut self.session, &self.last_prompt, &log.interrupt());
        }
    }
    pub(super) fn log_finish(&mut self, answer: Option<&str>) {
        if let Some(log) = &mut self.journal {
            match answer {
                Some(answer) => {
                    if let Err(err) = log.finish(&self.session, answer) {
                        self.queue.pause();
                        self.note(
                            format!("  ! Could not save reply: {err:#}"),
                            Color::LightRed,
                        )
                    }
                }
                None => self.log_interruption(),
            }
        }
    }
}
