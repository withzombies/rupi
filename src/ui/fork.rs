use super::*;
use std::path::Path;

/// Only allocate a fresh branch. Never check out over an existing directory.
fn worktree(root: &Path, name: &str) -> Result<PathBuf> {
    ensure!(
        !name.is_empty()
            && name.len() <= 80
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            && !name.starts_with('-'),
        "Use /fork --worktree NAME with letters, digits, - or _"
    );
    let repo = git2::Repository::open(root)?;
    ensure!(
        repo.workdir().context("bare repository")?.canonicalize()? == root,
        "Start from the checkout root"
    );
    ensure!(
        repo.find_branch(name, git2::BranchType::Local).is_err(),
        "Branch already exists"
    );
    let head = repo.head()?.peel_to_commit()?;
    let parent = root.join(".agents");
    let pool = parent.join("worktrees");
    for dir in [&parent, &pool] {
        match std::fs::create_dir(dir) {
            Ok(()) if dir == &pool => std::fs::write(pool.join(".gitignore"), "*\n")?,
            Ok(()) => (),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => ensure!(
                dir.symlink_metadata()?.is_dir(),
                "Expected directory {}",
                dir.display()
            ),
            Err(e) => return Err(e.into()),
        }
    }
    let path = pool.join(name);
    ensure!(path.symlink_metadata().is_err(), "Checkout already exists");

    let mut branch = repo.branch(name, &head, false)?;
    let mut opts = git2::WorktreeAddOptions::new();
    opts.reference(Some(branch.get()));
    if let Err(e) = repo.worktree(name, &path, Some(&opts)) {
        if !path.exists() {
            let _ = branch.delete();
        }
        return Err(e.into());
    }
    Ok(path)
}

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
            let path = worktree(ws.root(), name)?;
            let mut fork = Workspace::new(&path)?;
            fork.set_shell_sandbox(ws.shell_sandbox());
            fork.allow_loopback(ws.loopback());
            if ws.bash_limits().0 == ws.bash_limits().1 {
                fork.set_bash_timeout(Some(ws.bash_limits().0))?;
            }
            ws = fork;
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
