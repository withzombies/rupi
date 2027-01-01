//! Terminal I/O stays here. Scripts and the terminal advance the same UI state
//! between input events, including queue checkpoints and prompt cancellation.
use super::*;
use crate::shutdown;
use std::io::Write as _;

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
        if std::mem::take(&mut self.check_loaded)
            && let Some(c) = &mut self.choice
            && c.check_loaded().await
        {
            model::remember(&mut self.list, c);
            let limits = c.limits();
            self.note(format!("  Model loaded · {limits}"), MUTED);
        }
        self.poll_command().await;
        let watching_jobs = self.session.jobs.running() > 0;
        for notice in self.session.jobs.notifications() {
            self.note(format!("  Background {notice}"), LILAC);
        }
        // A continuous producer must not starve the poll for Esc or steering.
        // Keep ordering across all sources, then poll without sleeping.
        for _ in 0..256 {
            let Some(run) = &mut self.run else { break };
            let Ok((who, u)) = run.updates.try_recv() else {
                break;
            };
            self.update(who, u);
        }
        self.commands.next.poll().await;
        if self.run.as_ref().is_some_and(|run| {
            (run.task.is_finished() || run.updates.is_closed()) && run.updates.is_empty()
        }) {
            self.cancel();
            self.note("Agent stopped unexpectedly", GOLD)
        }
        self.queue.prune();
        self.prune_prompts();
        // Cancellation can return an undelivered correction to the queue.
        // Checkpoint before the terminal blocks for the next key.
        if self.queue.needs_checkpoint() {
            self.sync_queue();
        }
        if self.run.as_ref().is_some_and(|run| !run.updates.is_empty()) {
            return Some(Duration::ZERO);
        }
        // Resting needs only a countdown. A key still wakes the event loop
        // immediately. Keep normal frame pacing while anyone is streaming.
        if self.user_shell.is_none()
            && !watching_jobs
            && self.members.get("lead").is_some_and(Member::resting)
            && self
                .members
                .iter()
                .all(|(name, m)| name == "lead" || m.done())
        {
            Some(Duration::from_millis(250))
        } else if self.busy() || self.user_shell.is_some() || watching_jobs {
            Some(Duration::from_millis(50))
        } else if self.commands.next.pending() {
            Some(Duration::from_millis(200))
        } else {
            None
        }
    }

    // A key batch belongs to the screen the user saw. Do not drain model
    // events between keys and send a pending Enter to a new decision.
    fn buffered_submission(&mut self, pending: &mut VecDeque<event::Event>) -> Option<String> {
        while let Some(event) = pending.pop_front() {
            if let Some(draft) = self.input(event) {
                return Some(draft);
            }
        }
        None
    }

    pub(super) fn input(&mut self, event: event::Event) -> Option<String> {
        match event {
            event::Event::Key(k) if !input::released(&event) => return self.key(k),
            event::Event::Paste(s) => self.paste_text(&s),
            _ => (),
        }
        None
    }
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
        journal,
        saved,
    }: Startup,
    suggest: bool,
) -> Result<()> {
    use std::sync::atomic::{AtomicBool, Ordering};
    let stopping = Arc::new(AtomicBool::new(false));
    let stop = stopping.clone();
    tokio::spawn(async move {
        shutdown::requested().await;
        stop.store(true, Ordering::Relaxed);
    });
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
        ui.restore(saved, &first);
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
    'terminal: loop {
        if stopping.load(Ordering::Relaxed) {
            // Record the interruption like Esc. Dropping the UI then stops
            // every command it owns.
            ui.cancel();
            break;
        }
        while let Some(s) = submitted
            .take()
            .or_else(|| ui.buffered_submission(&mut pending))
        {
            if matches!(s.trim(), "/models" | "/model") {
                ui.hint = "refreshing models…".into();
                screen.draw(&mut ui)?;
                ui.refresh_models(config.discover().await);
                ui.hint.clear();
            }
            if ui.submit(&s) {
                break 'terminal;
            }
        }
        let refresh = ui.tick().await;
        let command = ui.command_text().starts_with('/') || ui.shell_draft().is_some();
        ui.edit.set_style(if command {
            ratatui::style::Style::default().fg(MINT).bold()
        } else {
            ratatui::style::Style::default()
        });
        ui.edit
            .set_placeholder_text(ui.commands.next.text().map_or_else(
                || "Ask rupi or type /help".to_owned(),
                |text| format!("Tab › {text}"),
            ));
        // No idle refreshes. Some terminal clients abandon the user's drag
        // selection on any output, including an unchanged cursor reset.
        if ui.panel != Panel::Select || input_changed {
            screen.draw(&mut ui)?;
        }
        // Wake while idle only to notice a termination signal. Never redraw.
        let wait = refresh.unwrap_or(Duration::from_millis(250));
        let mut ready = event::poll(wait)?;
        while !ready && refresh.is_none() && !stopping.load(Ordering::Relaxed) {
            ready = event::poll(wait)?;
        }
        if !ready {
            input_changed = false;
            continue;
        }
        pending = paste::read_batch()?;
        input_changed = !pending.is_empty();
    }
    drop(screen);
    if let Some(id) = ui.journal.as_ref().and_then(sessions::Journal::id) {
        let _ = writeln!(
            std::io::stderr(),
            "Saved {id} · rupi --resume {id} with the same endpoint and session flags"
        );
    }
    ensure!(!stopping.load(Ordering::Relaxed), "terminated");
    Ok(())
}

#[cfg(test)]
mod tests;
