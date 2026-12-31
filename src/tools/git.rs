//! Fixed local inspections. No shell, user-supplied flags or external diff drivers.
use super::*;
use git2::{DiffFormat, DiffOptions, ErrorCode, Repository, StatusOptions};

fn staged_diff<'repo>(
    repo: &'repo Repository,
    opts: &mut DiffOptions,
) -> Result<git2::Diff<'repo>> {
    let tree = match repo.head() {
        Ok(head) => Some(head.peel_to_tree()?),
        Err(e) if e.code() == ErrorCode::UnbornBranch => None,
        Err(e) => return Err(e.into()),
    };
    Ok(repo.diff_tree_to_index(tree.as_ref(), None, Some(opts))?)
}

impl Workspace {
    // A linked checkout may point outside the workspace. Accept only the
    // reciprocal registration for a named checkout in our local pool.
    pub(crate) fn git_metadata(root: &Path) -> Option<PathBuf> {
        let dot = root.join(".git");
        let meta = dot.symlink_metadata().ok()?;
        if meta.is_dir() {
            return Some(dot);
        }
        if !meta.is_file() || meta.len() > 4096 {
            return None;
        }
        let pool = root.parent()?;
        let main = pool.parent()?.parent()?;
        if pool != main.join(".agents/worktrees") {
            return None;
        }
        let expected = main.join(".git/worktrees").join(root.file_name()?);
        if expected.canonicalize().ok()? != expected {
            return None;
        }
        let linked = std::fs::read_to_string(&dot).ok()?;
        if Path::new(linked.trim().strip_prefix("gitdir: ")?)
            .canonicalize()
            .ok()?
            != expected
        {
            return None;
        }
        let backlink = std::fs::read_to_string(expected.join("gitdir")).ok()?;
        (Path::new(backlink.trim()).canonicalize().ok()? == dot).then_some(expected)
    }
    pub(crate) fn git_root(&self) -> bool {
        Self::git_metadata(self.git_base()).is_some()
    }
    fn git_repository(&self) -> Result<Repository> {
        let expected = Self::git_metadata(self.git_base())
            .context("Open a repository root or a managed worktree")?;
        let repo = Repository::open(self.git_base())?;
        ensure!(
            repo.workdir().context("bare repository")?.canonicalize()? == self.git_base()
                && repo.path().canonicalize()? == expected,
            "Git workspace mismatch"
        );
        Ok(repo)
    }

    /// Compare trees only. A turn starts without reading working file
    /// contents or putting paths and patch text in the system prompt.
    pub(crate) fn staged_count(&self) -> Result<usize> {
        let repo = self.git_repository()?;
        Ok(staged_diff(&repo, &mut DiffOptions::new())?.deltas().len())
    }

    pub(super) fn git_read(&self, name: &str, args: &Value) -> Result<String> {
        let repo = self.git_repository()?;
        let mut text = String::new();
        if name == "git_status" {
            let mut opts = StatusOptions::new();
            opts.include_untracked(true).exclude_submodules(true);
            for entry in repo.statuses(Some(&mut opts))?.iter() {
                text.push_str(&format!(
                    "{:?} {}\n",
                    entry.status(),
                    String::from_utf8_lossy(entry.path_bytes())
                ));
                if text.len() > MAX {
                    break;
                }
            }
            if text.is_empty() {
                text.push_str("Clean working tree");
            }
        } else {
            let mut opts = DiffOptions::new();
            opts.ignore_submodules(true).max_size(4 * 1024 * 1024);
            let target = if let Some(raw) = optional_field(args, "path")? {
                // A deleted file or an index-only path need not exist on disk.
                let mut path = PathBuf::new();
                for part in Path::new(raw).components() {
                    match part {
                        Component::Normal(name) => path.push(name),
                        Component::CurDir => (),
                        _ => bail!("git_diff needs a repository-relative path without .."),
                    }
                }
                ensure!(path.file_name().is_some(), "git_diff needs a file path");
                opts.disable_pathspec_match(true).pathspec(path.as_path())?;
                Some(path)
            } else {
                None
            };
            let diff = if flag(args, "staged")? {
                staged_diff(&repo, &mut opts)?
            } else {
                repo.diff_index_to_workdir(None, Some(&mut opts))?
            };
            let result = diff.print(DiffFormat::Patch, |delta, _, line| {
                // Even with globbing disabled, libgit2 can match a directory
                // prefix or a special pathspec. Only render the requested file.
                if let Some(path) = target.as_deref()
                    && delta.old_file().path() != Some(path)
                    && delta.new_file().path() != Some(path)
                {
                    return true;
                }
                if matches!(line.origin(), '+' | '-' | ' ') {
                    text.push(line.origin());
                }
                let bytes = line.content();
                text.push_str(&String::from_utf8_lossy(&bytes[..bytes.len().min(MAX + 1)]));
                text.len() <= MAX
            });
            if text.len() <= MAX {
                result?;
            }
            if text.is_empty() {
                text.push_str("No changes in this diff");
            }
        }
        Ok(text)
    }
}

#[cfg(test)]
mod tests;

impl Workspace {
    /// Only allocate a fresh branch. Never check out over an existing directory.
    pub fn worktree(&self, name: &str) -> Result<Workspace> {
        let root = self.root();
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
        let mut fork = Workspace::new(&path)?;
        fork.set_shell_sandbox(self.shell_sandbox());
        fork.allow_loopback(self.loopback());
        fork.set_bash_timeout(self.bash_timeout())?;
        Ok(fork)
    }
}
