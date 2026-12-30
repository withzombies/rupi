//! Terminal I/O stays here. Scripts and the terminal advance the same UI state
//! between input events, including queue checkpoints and prompt cancellation.
use super::*;

impl Ui {
    /// Drain ready events and report how long the terminal may wait for input.
    /// None means there is no active work and the terminal can block until a key.
    pub(super) async fn tick(&mut self) -> Option<Duration> {
        if std::mem::take(&mut self.check_model)
            && let Some(c) = &mut self.choice
        {
            c.check_vision().await;
            model::remember(&mut self.list, c);
        }
        self.poll_command().await;
        let watching_jobs = self.session.jobs.running() > 0;
        for notice in self.session.jobs.notifications() {
            self.note(format!("  Background {notice}"), LILAC);
        }
        while let Ok((who, u)) = self.rx.try_recv() {
            self.update(who, u)
        }
        if self.commands.task.as_ref().is_some_and(|t| t.is_finished())
            && let Ok(Ok(s)) = self.commands.task.take().unwrap().await
        {
            self.commands.next = s
        }
        if self.busy() && self.rx.is_closed() && self.rx.is_empty() {
            self.cancel();
            self.note("Agent stopped unexpectedly", GOLD)
        }
        self.queue.prune();
        self.prune_prompts();
        // Cancellation can return an undelivered correction to the queue.
        // Checkpoint before the terminal blocks for the next key.
        self.sync_queue();
        if self.busy() || self.user_shell.is_some() || watching_jobs {
            Some(Duration::from_millis(50))
        } else if self.commands.task.is_some() {
            Some(Duration::from_millis(200))
        } else {
            None
        }
    }

    pub(super) fn input(&mut self, event: event::Event) -> Option<String> {
        match event {
            event::Event::Key(k) if k.kind != event::KeyEventKind::Release => return self.key(k),
            event::Event::Paste(s) => self.paste_text(&s),
            _ => (),
        }
        None
    }
}

pub(crate) struct Startup {
    pub mode: Mode,
    pub thinking: bool,
    pub first: String,
    pub images: Vec<Image>,
    pub suggest: bool,
    pub journal: Option<sessions::Journal>,
    pub saved: Option<sessions::Saved>,
}
pub(crate) async fn run(
    config: Config,
    list: Catalog,
    choice: Option<Choice>,
    settings: Settings,
    Startup {
        mode,
        thinking,
        first,
        images,
        suggest,
        journal,
        saved,
    }: Startup,
) -> Result<()> {
    let mut screen = Screen::new()?;
    let mut ui = Ui::new(
        settings,
        mode,
        choice,
        list,
        thinking,
        Box::<clipboard::SystemClipboard>::default(),
    );
    ui.journal = journal;
    if let Some(saved) = saved {
        ui.restore(saved);
        if !first.is_empty() {
            ui.edit = editor("");
        }
    }
    ui.images = images;
    ui.commands.suggest = suggest;
    // Only typed commands can start local processes. Let the user review
    // an initial /bg line before executing it.
    let mut submitted = if first.split_whitespace().next() == Some("/bg") {
        ui.edit = editor(&first);
        None
    } else {
        (!first.is_empty()).then_some(first)
    };
    let mut input_changed = true;
    let mut pending = VecDeque::new();
    loop {
        if let Some(s) = submitted.take() {
            if matches!(s.trim(), "/models" | "/model") {
                ui.hint = "refreshing models…".into();
                screen.draw(&mut ui)?;
                ui.list = config.discover().await;
                ui.hint.clear();
                ui.refresh_choice();
            }
            if ui.submit(&s) {
                break;
            }
        }
        let refresh = ui.tick().await;
        let command = ui.command_text().starts_with('/') || ui.shell_draft();
        ui.edit.set_style(if command {
            ratatui::style::Style::default().fg(MINT).bold()
        } else {
            ratatui::style::Style::default()
        });
        ui.edit
            .set_placeholder_text(if ui.commands.next.is_empty() {
                "Ask rupi or type /help".to_owned()
            } else {
                format!("Tab › {}", ui.commands.next)
            });
        // No idle refreshes. Some terminal clients abandon the user's drag
        // selection on any output, including an unchanged cursor reset.
        if pending.is_empty() {
            if ui.panel != Panel::Select || input_changed {
                screen.draw(&mut ui)?;
            }
            if let Some(delay) = refresh
                && !event::poll(delay)?
            {
                input_changed = false;
                continue;
            }
            pending = paste::read_batch()?;
        }
        input_changed = true;
        submitted = ui.input(pending.pop_front().expect("nonempty input batch"));
    }
    drop(screen);
    if let Some(id) = ui.journal.as_ref().and_then(sessions::Journal::id) {
        eprintln!("Saved {id} · rupi --resume {id} with the same endpoint and session flags");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use event::Event;

    #[tokio::test]
    async fn disconnect_checkpoints_undelivered_input_before_going_idle() -> Result<()> {
        let root = tempfile::tempdir()?;
        let logs = tempfile::tempdir()?;
        let mut ui = testing::ui_with_model();
        ui.settings.workspace = Workspace::new(root.path())?;
        ui.journal = Some(sessions::Journal::new(
            logs.path().into(),
            ui.settings.workspace.root().into(),
        ));
        let mut model = testing::script(&mut ui);
        ui.submit("/queue save on");
        ui.submit("original");
        let _held = tokio::time::timeout(Duration::from_secs(4), model.next(&mut ui)).await?;
        let enter = KeyEvent::new(K::Enter, Mod::NONE);
        ui.input(Event::Paste("correct this".into()));
        ui.input(Event::Key(enter));
        ui.input(Event::Paste("later".into()));
        ui.input(Event::Key(KeyEvent::new(K::Tab, Mod::NONE)));
        ui.input(Event::Paste("my draft".into()));
        ui.input(Event::Key(KeyEvent {
            kind: event::KeyEventKind::Release,
            ..enter
        }));
        assert!(ui.tick().await.is_some());
        ui.rx.close();
        assert!(ui.tick().await.is_none());
        assert!(!ui.busy() && ui.queue.paused);
        assert_eq!(ui.edit.lines(), ["my draft"]);
        let saved = ui.journal.as_ref().unwrap().load("latest")?;
        assert_eq!(
            saved.waiting,
            Some(vec![
                ("correct this".into(), Mode::Chat),
                ("later".into(), Mode::Chat)
            ])
        );
        Ok(())
    }
}
