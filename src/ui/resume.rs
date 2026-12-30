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
            for message in &t.steering {
                self.history.push(message);
            }
            omitted += t.images;
            if let Some(answer) = &t.answer {
                self.last_answer = clean(answer);
                self.last_prompt = t.prompt.clone();
            } else if i + 1 == len {
                let latest = t.steering.last().unwrap_or(&t.prompt);
                self.edit = self.pastes.recall(&input::quote_prompt(&clean(latest)));
            }
            if i + 4 >= len {
                self.note(format!("› {}", t.prompt), MINT);
                if t.answer.is_none() {
                    for message in &t.steering {
                        self.note(format!("› {message}"), MINT);
                    }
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
            // The prompt and remaining queue share one journal record.
            self.queue.checkpointed();
        }
        Ok(())
    }

    pub(super) fn log_interruption(&mut self) {
        let steering: Vec<_> = self
            .queue
            .take_delivered()
            .into_iter()
            .map(|draft| self.pastes.expand(&draft))
            .collect();
        let mut actions = vec![];
        if let Some(log) = &mut self.journal {
            let result = log.interrupted_input(&steering);
            actions = log.interrupt();
            if let Err(err) = result {
                self.note(format!("Could not save corrections · {err:#}"), GOLD);
            }
        }
        sessions::remember_interruption(&mut self.session, &self.last_prompt, &actions, &steering);
        self.recount();
    }
    pub(super) fn log_finish(&mut self, answer: Option<&str>) {
        let Some(answer) = answer else {
            return self.log_interruption();
        };
        // The committed transcript already includes these messages.
        self.queue.take_delivered();
        if let Some(log) = &mut self.journal
            && let Err(err) = log.finish(&self.session, answer)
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
mod tests {
    use super::*;

    fn steer(ui: &mut Ui, message: &str) {
        ui.edit = editor(message);
        assert!(ui.key(KeyEvent::new(K::Enter, Mod::NONE)).is_none());
        assert!(ui.edit.is_empty());
    }

    #[tokio::test]
    async fn interrupt_keeps_delivered_corrections_as_context_and_only_requeues_the_rest()
    -> Result<()> {
        for restart in [false, true] {
            let root = tempfile::tempdir()?;
            let logs = tempfile::tempdir()?;
            let mut ui = testing::ui_with_model();
            ui.settings.workspace = Workspace::new(root.path())?;
            if restart {
                ui.journal = Some(sessions::Journal::new(
                    logs.path().into(),
                    ui.settings.workspace.root().into(),
                ));
                ui.submit("/queue save on");
            }
            let mut script = testing::script(&mut ui);
            tokio::time::timeout(Duration::from_secs(5), async {
                ui.submit("change the files");
                let first = script.next(&mut ui).await;
                steer(&mut ui, "only review them");
                steer(&mut ui, "keep all files unchanged");
                first.answer("checking");
                let second = script.next(&mut ui).await;
                assert_eq!(
                    second.users,
                    [
                        "change the files",
                        "only review them",
                        "keep all files unchanged"
                    ]
                );
                steer(&mut ui, "next question");
                ui.key(KeyEvent::new(K::Esc, Mod::NONE));
                ui.tick().await;
                if restart {
                    let saved = ui.journal.as_ref().unwrap().load("latest").unwrap();
                    ui.restore(saved);
                    assert_eq!(ui.edit.lines(), ["keep all files unchanged"]);
                    ui.edit = editor("");
                }
                assert!(ui.queue.paused);
                assert_eq!(ui.queue.items.len(), 1);
                assert_eq!(ui.queue.items[0].draft, "next question");
                ui.submit("continue");
                let resumed = script.next(&mut ui).await;
                assert_eq!(
                    resumed.users,
                    [
                        "change the files",
                        "only review them",
                        "keep all files unchanged",
                        "continue"
                    ]
                );
                resumed.answer("done");
                script.finish(&mut ui, "done").await;
                if restart {
                    let saved = ui.journal.as_ref().unwrap().load("latest").unwrap();
                    assert_eq!(
                        serde_json::to_value(saved.state.messages).unwrap(),
                        serde_json::to_value(&ui.session.messages).unwrap()
                    );
                }
            })
            .await?;
        }
        Ok(())
    }
    #[tokio::test]
    async fn failed_inference_saves_only_its_own_delivered_input() -> Result<()> {
        let root = tempfile::tempdir()?;
        let logs = tempfile::tempdir()?;
        let mut ui = testing::ui_with_model();
        ui.settings.workspace = Workspace::new(root.path())?;
        ui.journal = Some(sessions::Journal::new(
            logs.path().into(),
            ui.settings.workspace.root().into(),
        ));
        let mut script = testing::script(&mut ui);
        let long = "only review this file\n".repeat(100);
        tokio::time::timeout(Duration::from_secs(5), async {
            ui.submit("first task");
            let first = script.next(&mut ui).await;
            steer(&mut ui, "first correction");
            first.answer("initial");
            script.next(&mut ui).await.answer("done");
            script.finish(&mut ui, "done").await;
            ui.submit("second task");
            let initial = script.next(&mut ui).await;
            ui.paste_text(&long);
            ui.key(KeyEvent::new(K::Enter, Mod::NONE));
            initial.answer("checking");
            let failed = script.next(&mut ui).await;
            assert_eq!(failed.users.last().unwrap(), &long);
            failed.fail("provider disconnected");
            script.failed(&mut ui, "provider disconnected").await;
            assert!(ui.queue.items.is_empty());
            let saved = ui.journal.as_ref().unwrap().load("latest").unwrap();
            assert!(saved.turns[0].steering.is_empty());
            assert_eq!(saved.turns[1].steering, [long.as_str()]);
            ui.restore(saved);
            assert_eq!(ui.pastes.expand(&ui.edit.lines().join("\n")), long);
            ui.edit = editor("");
            ui.submit("continue");
            let next = script.next(&mut ui).await;
            assert_eq!(
                next.users,
                [
                    "first task",
                    "first correction",
                    "second task",
                    long.as_str(),
                    "continue"
                ]
            );
            next.answer("done");
            script.finish(&mut ui, "done").await;
        })
        .await?;
        Ok(())
    }
}
