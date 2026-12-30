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

#[tokio::test]
async fn fork_keeps_dirty_original_and_separate_histories() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().join("project");
    let repo = git2::Repository::init(&root)?;
    let path = root.join("server");
    std::fs::write(&path, "base")?;
    let mut index = repo.index()?;
    index.add_path(Path::new("server"))?;
    index.write()?;
    let sig = git2::Signature::now("Test", "test@example.org")?;
    repo.commit(
        Some("HEAD"),
        &sig,
        &sig,
        "base",
        &repo.find_tree(index.write_tree()?)?,
        &[],
    )?;
    std::fs::write(&path, "dirty")?;
    let mut ui = commands::ui_with_model();
    ui.settings.workspace = Workspace::new(&root)?;
    ui.journal = Some(sessions::Journal::new(
        dir.path().join("logs"),
        root.canonicalize()?,
    ));
    ui.log_start("start", Mode::Chat, 0)?;
    ui.session.messages.push(Message::User("start".into()));
    ui.session.messages.push(Message::Assistant(Reply {
        text: "answer".into(),
        ..Default::default()
    }));
    ui.log_finish(Some("answer"));
    let first = ui.journal.as_ref().unwrap().id().unwrap().to_owned();
    ui.fork("")?;
    assert_ne!(ui.journal.as_ref().unwrap().id(), Some(first.as_str()));
    assert_eq!(
        ui.journal
            .as_ref()
            .unwrap()
            .load(&first)?
            .state
            .messages
            .len(),
        2
    );
    ui.fork("--worktree trial")?;
    let file = ui.settings.workspace.root().join("server");
    assert_eq!(std::fs::read_to_string(&file)?, "base");
    std::fs::write(file, "trial")?;
    assert!(
        ui.settings
            .workspace
            .execute("git_diff", &serde_json::json!({}))
            .await?
            .contains("+trial")
    );
    assert_eq!(std::fs::read_to_string(path)?, "dirty");
    assert!(
        ui.journal
            .as_ref()
            .unwrap()
            .load("latest")?
            .state
            .messages
            .len()
            >= 2
    );
    Ok(())
}

#[tokio::test]
async fn relative_grants_follow_the_active_checkout() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let checkout = dir.path().join("checkout");
    std::fs::create_dir(&checkout)?;
    std::fs::create_dir(dir.path().join("shared-artifacts"))?;
    let rules = dir.path().join("build-rules.txt");
    std::fs::write(&rules, "rules")?;
    let mut ui = commands::ui_with_model();
    ui.settings.workspace = Workspace::new(checkout)?;
    ui.submit("/sandbox read ../build-rules.txt");
    ui.submit("/sandbox add ../shared-artifacts");
    let ws = &ui.settings.workspace;
    assert!(ws.is_read_only(&rules.canonicalize()?));
    assert!(
        ws.roots()
            .contains(&dir.path().join("shared-artifacts").canonicalize()?)
    );
    Ok(())
}
