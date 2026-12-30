//! Follow-ups wait for the current answer and all its workers. A ready
//! follow-up takes precedence over further automatic persistent work.
//! Its contents never enter the active inbox or go through slash dispatch.
use super::*;

#[derive(Default)]
pub(super) struct TurnQueue {
    pub items: VecDeque<QueuedTurn>,
    pub paused: bool,
    pub save: bool,
    pub dirty: bool,
    pub steering: Vec<(QueuedTurn, tokio::sync::oneshot::Receiver<()>)>,
    ready: tokio::sync::watch::Sender<bool>,
}

pub(super) struct QueuedTurn {
    pub draft: String,
    pub images: Vec<Image>,
    pub staged: shell::Staged,
    pub mode: Mode,
}

impl TurnQueue {
    pub fn watch(&self) -> tokio::sync::watch::Receiver<bool> {
        self.ready.subscribe()
    }

    fn notify(&mut self) {
        self.dirty |= self.save;
        self.ready
            .send_replace(!self.paused && !self.items.is_empty());
    }

    pub fn prune(&mut self) {
        self.steering
            .retain_mut(|(_, receipt)| receipt.try_recv().is_err());
    }
    pub fn recover(&mut self) {
        for (turn, mut receipt) in self.steering.drain(..).rev() {
            receipt.close();
            if receipt.try_recv().is_err() {
                self.items.push_front(turn);
            }
        }
        self.pause();
    }
    pub fn pause(&mut self) {
        self.paused = !self.items.is_empty();
        self.notify();
    }
}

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
        let text = self.pastes.expand(&self.edit.lines().join("\n"));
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
        self.queue.items.push_back(QueuedTurn {
            // Freeze literal paste markers before later drafts can reuse them.
            draft: self.pastes.fold(text),
            images: std::mem::take(&mut self.images),
            staged: std::mem::take(&mut self.staged),
            mode,
        });
        self.queue.notify();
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
            self.edit = editor(&turn.draft);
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
        self.queue.paused = false;
        self.queue.notify();
        self.start_queued();
    }

    pub(super) fn start_queued(&mut self) {
        if self.busy() || self.queue.paused {
            return;
        }
        let Some(mut turn) = self.queue.items.pop_front() else {
            return;
        };
        self.queue.notify();
        if let Err(err) = self.launch(&turn.draft, turn.mode, &mut turn.images, &mut turn.staged) {
            self.queue.items.push_front(turn);
            self.queue.pause();
            self.note(format!("Queue paused · {err:#}"), GOLD);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn recover_only_unconsumed_steers() {
        let mut ui = commands::ui_with_model();
        for text in ["sent", "unsent"] {
            ui.edit = editor(text);
            ui.queue_turn();
            let (tx, rx) = tokio::sync::oneshot::channel();
            if text == "sent" {
                tx.send(()).unwrap();
            }
            ui.queue
                .steering
                .push((ui.queue.items.pop_back().unwrap(), rx));
        }
        ui.edit = editor("newer");
        ui.queue.recover();
        assert!(ui.queue.paused);
        assert_eq!(ui.queue.items.len(), 1);
        assert_eq!(ui.queue.items[0].draft, "unsent");
        assert_eq!(ui.edit.lines(), ["newer"]);
    }
    #[tokio::test]
    async fn edit_and_remove_in_order() {
        let mut ui = commands::ui_with_model();
        for text in ["a", "b", "c"] {
            ui.edit = editor(text);
            ui.queue_turn();
        }
        ui.submit("/queue pause");
        ui.submit("/queue remove 2");
        ui.submit("/queue edit 1 first task");
        assert_eq!(ui.queue.items[0].draft, "first task");
        assert_eq!(ui.queue.items[1].draft, "c");
        assert!(!ui.submit("/quit"));
        assert!(ui.submit("/quit discard"));
    }
    #[tokio::test]
    async fn queue_recovers_paused_without_shell_dispatch() -> Result<()> {
        let mut ui = commands::ui_with_model();
        let d = tempfile::tempdir()?;
        ui.journal = Some(sessions::Journal::new(
            d.path().into(),
            ui.settings.workspace.root().into(),
        ));
        ui.start("initial", Mode::Chat);
        ui.commands.set_live("/queue save on");
        key(&mut ui, K::Enter, Mod::NONE);
        assert!(ui.queue.save);
        for text in ["!echo literal", "/yolo"] {
            ui.edit = editor(text);
            ui.queue_turn();
            ui.sync_queue();
        }
        ui.cancel();
        assert!(ui.submit("/quit"));
        let saved = ui.journal.as_ref().unwrap().load("latest")?;
        ui.restore(saved);
        assert!(ui.queue.paused && !ui.busy() && ui.queue.items.len() == 2);
        ui.submit("/queue resume");
        assert_eq!(ui.last_prompt, "!echo literal");
        assert!(ui.user_shell.is_none());
        finish(&mut ui, "ok");
        assert_eq!(ui.last_prompt, "/yolo");
        assert_eq!(ui.settings.access, Access::Ask);
        finish(&mut ui, "ok");
        assert!(
            ui.journal
                .as_ref()
                .unwrap()
                .load("latest")?
                .waiting
                .unwrap()
                .is_empty()
        );
        Ok(())
    }
    fn key(ui: &mut Ui, code: K, modifiers: Mod) {
        assert!(ui.key(KeyEvent::new(code, modifiers)).is_none());
    }

    fn finish(ui: &mut Ui, answer: &str) {
        // A synchronous fake completion keeps these tests off the network.
        ui.job.take().unwrap().abort();
        let mut session = ui.session.clone();
        session.messages.push(Message::User(ui.last_prompt.clone()));
        session.messages.push(Message::Assistant(Reply {
            text: answer.into(),
            ..Default::default()
        }));
        ui.update("lead".into(), Update::Finished(session, Ok(answer.into())));
    }

    #[tokio::test]
    async fn tab_waits_for_the_whole_turn_and_keeps_later_drafts_separate() -> Result<()> {
        let mut ui = commands::ui_with_model();
        let dir = tempfile::tempdir()?;
        ui.journal = Some(sessions::Journal::new(
            dir.path().into(),
            ui.settings.workspace.root().into(),
        ));
        ui.start("initial", Mode::Swarm);
        ui.commands.suggest = true;
        key(&mut ui, K::Tab, Mod::NONE);
        assert!(ui.queue.items.is_empty());
        let long = format!("{}\n  [pasted 1 lines #123]\n", "test ".repeat(500));
        ui.paste_text(&long);
        ui.images.push(Image::new("image/png", b"first")?);
        key(&mut ui, K::Tab, Mod::NONE);
        ui.edit = editor("then document it");
        key(&mut ui, K::Tab, Mod::NONE);
        assert_eq!(ui.last_prompt, "initial");
        assert!(view::tests::render(&mut ui, 40, 6).contains("2 queued"));
        ui.edit = editor("still typing");
        ui.images.push(Image::new("image/jpeg", b"unsent")?);
        finish(&mut ui, "integrated");
        assert_eq!(ui.active, Mode::Chat);
        assert_eq!(ui.last_prompt, long);
        assert!(ui.commands.task.is_none());
        finish(&mut ui, "tested");
        assert_eq!(ui.last_prompt, "then document it");
        assert!(ui.commands.task.is_none());
        ui.commands.suggest = false;
        finish(&mut ui, "documented");
        assert!(!ui.busy());
        assert_eq!(ui.edit.lines(), ["still typing"]);
        assert_eq!(ui.images[0].media_type(), "image/jpeg");
        let saved = ui.journal.as_ref().unwrap().load("latest")?;
        let prompts = saved
            .turns
            .iter()
            .map(|t| (t.prompt.as_str(), t.images))
            .collect::<Vec<_>>();
        assert_eq!(
            prompts,
            [("initial", 0), (long.as_str(), 1), ("then document it", 0)]
        );
        assert!(saved.turns.iter().all(|t| t.answer.is_some()));
        Ok(())
    }

    #[tokio::test]
    async fn queued_chat_takes_priority_and_leaves_persistent_mode_selected() {
        let mut ui = commands::ui_with_model();
        ui.submit("/persistent");
        ui.submit("initial");
        let ready = ui.queue.watch();
        ui.edit = editor("first");
        key(&mut ui, K::Tab, Mod::NONE);
        assert!(*ready.borrow());
        key(&mut ui, K::Up, Mod::ALT);
        assert!(!*ready.borrow());
        key(&mut ui, K::Tab, Mod::NONE);
        ui.edit = editor("second");
        key(&mut ui, K::Tab, Mod::NONE);
        finish(&mut ui, "answer");
        assert_eq!(ui.active, Mode::Chat);
        assert_eq!(ui.last_prompt, "first");
        assert!(*ready.borrow());
        finish(&mut ui, "first response");
        assert_eq!(ui.active, Mode::Chat);
        assert_eq!(ui.last_prompt, "second");
        assert!(!*ready.borrow());
        finish(&mut ui, "second response");
        ui.submit("manual");
        assert_eq!(ui.active, Mode::Persistent);
        ui.cancel();
    }

    #[tokio::test]
    async fn stop_pauses_until_explicit_resume_or_recall() {
        let mut ui = commands::ui_with_model();
        ui.mode = Mode::Goal;
        ui.start("initial", Mode::Goal);
        for text in ["first", "second"] {
            ui.edit = editor(text);
            key(&mut ui, K::Tab, Mod::NONE);
        }
        key(&mut ui, K::Esc, Mod::NONE);
        assert!(ui.queue.paused && !ui.busy());
        ui.edit = editor("draft");
        key(&mut ui, K::Up, Mod::ALT);
        assert_eq!(ui.edit.lines(), ["draft"]);
        assert_eq!(ui.queue.items.len(), 2);
        ui.edit = editor("");
        key(&mut ui, K::Up, Mod::ALT);
        assert_eq!(ui.edit.lines(), ["second"]);
        key(&mut ui, K::Down, Mod::ALT);
        assert_eq!(ui.last_prompt, "first");
        assert_eq!(ui.active, Mode::Goal);
        assert_eq!(ui.edit.lines(), ["second"]);
        assert!(ui.queue.items.is_empty() && ui.busy());
        ui.cancel();
    }

    #[tokio::test]
    async fn automatic_start_preserves_history_navigation_and_its_unsent_draft() {
        let mut ui = commands::ui_with_model();
        ui.start("initial", Mode::Chat);
        ui.edit = editor("next");
        key(&mut ui, K::Tab, Mod::NONE);
        ui.edit = editor("unfinished");
        key(&mut ui, K::Up, Mod::NONE);
        assert_eq!(ui.edit.lines(), ["initial"]);
        finish(&mut ui, "done");
        assert_eq!(ui.edit.lines(), ["initial"]);
        key(&mut ui, K::Down, Mod::NONE);
        assert_eq!(ui.edit.lines(), ["next"]);
        key(&mut ui, K::Down, Mod::NONE);
        assert_eq!(ui.edit.lines(), ["unfinished"]);
        ui.cancel();
    }

    #[tokio::test]
    async fn tab_only_queues_from_the_editor_while_approval_is_pending() {
        let mut ui = commands::ui_with_model();
        ui.start("initial", Mode::Chat);
        let (answer, mut reply) = tokio::sync::oneshot::channel();
        ui.update(
            "lead".into(),
            Update::Input(Prompt {
                title: "Run this?".into(),
                options: vec!["Deny".into(), "Allow once".into()],
                permission: true,
                answer,
            }),
        );
        key(&mut ui, K::Tab, Mod::NONE);
        assert_eq!(ui.index, 1);
        key(&mut ui, K::BackTab, Mod::SHIFT);
        assert_eq!(ui.index, 0);
        assert_eq!(ui.settings.access, Access::Ask);
        assert!(reply.try_recv().is_err());
        assert!(ui.queue.items.is_empty());
        key(&mut ui, K::F(2), Mod::NONE);
        ui.edit = editor("after approval");
        key(&mut ui, K::Tab, Mod::NONE);
        assert!(ui.panel == Panel::Question);
        assert_eq!(ui.queue.items[0].draft, "after approval");
        assert!(reply.try_recv().is_err());
        key(&mut ui, K::Char('n'), Mod::NONE);
        assert_eq!(reply.try_recv().unwrap(), None);
        ui.cancel();
    }

    #[tokio::test]
    async fn error_and_failed_launch_preserve_queue_and_images() -> Result<()> {
        let mut ui = view::tests::ui();
        ui.job = Some(tokio::spawn(std::future::pending()));
        ui.images.push(Image::new("image/png", b"example")?);
        key(&mut ui, K::Enter, Mod::NONE);
        assert_eq!(ui.images.len(), 1);
        key(&mut ui, K::Tab, Mod::NONE);
        ui.job.take().unwrap().abort();
        ui.update(
            "lead".into(),
            Update::Finished(Session::default(), Err(anyhow::anyhow!("failed"))),
        );
        assert!(ui.queue.paused);
        key(&mut ui, K::Down, Mod::ALT);
        assert!(ui.queue.paused && !ui.busy());
        key(&mut ui, K::Up, Mod::ALT);
        assert_eq!(ui.images.len(), 1);
        assert!(ui.queue.items.is_empty() && !ui.queue.paused);
        Ok(())
    }

    #[tokio::test]
    async fn tab_keeps_panel_and_command_shortcuts_and_never_replays_commands() {
        let mut ui = commands::ui_with_model();
        ui.start("initial", Mode::Chat);
        ui.open(Panel::Agents);
        key(&mut ui, K::Tab, Mod::NONE);
        assert!(ui.panel == Panel::Board);
        ui.open(Panel::None);
        ui.commands.set_live("/sto");
        key(&mut ui, K::Tab, Mod::NONE);
        assert_eq!(ui.commands.live(), "/stop");
        assert!(ui.queue.items.is_empty());
        key(&mut ui, K::Esc, Mod::NONE);
        ui.edit = editor("/yolo");
        key(&mut ui, K::Tab, Mod::NONE);
        finish(&mut ui, "done");
        assert_eq!(ui.last_prompt, "/yolo");
        assert_eq!(ui.settings.access, Access::Ask);
        ui.cancel();
    }
}
