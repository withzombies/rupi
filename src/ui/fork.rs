use super::*;
#[cfg(test)]
use std::path::Path;

impl Ui {
    pub(super) fn fork(&mut self, arg: &str) -> Result<()> {
        ensure!(
            self.queue.items.is_empty()
                && self.user_shell.is_none()
                && self.session.jobs.running() == 0,
            "Finish commands and queued turns before forking"
        );
        self.flush_queue()?;
        let mut ws = self.settings.workspace.clone();
        let mut state = self.session.clone();
        state.jobs = Default::default();
        state.files = Default::default();
        state.observations = Default::default();
        let origin = self
            .journal
            .as_ref()
            .and_then(sessions::Journal::id)
            .unwrap_or("in-memory")
            .to_owned();
        let mut title = format!("Fork of {origin}");
        if !arg.is_empty() {
            let name = arg
                .strip_prefix("--worktree ")
                .context("Use /fork or /fork --worktree NAME")?
                .trim();
            ws = ws.worktree(name)?;
            let path = ws.root();
            title.push_str(&format!(
                " · branch {name} at {} · HEAD only · extra grants reset",
                path.display()
            ));
        }
        let journal = self
            .journal
            .as_ref()
            .map(|source| source.fork(ws.root().to_owned(), &title))
            .transpose()?;
        self.settings.workspace = ws;
        self.journal = journal;
        self.session = state;
        self.changes.clear();
        self.queue = Default::default();
        self.commands.clear_next();
        self.commands.check = None;
        self.recount();
        self.note(
            format!(
                "{title} · session {}",
                self.journal
                    .as_ref()
                    .and_then(sessions::Journal::id)
                    .unwrap_or("in-memory")
            ),
            MINT,
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests;
