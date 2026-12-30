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
            let staged = match args.get("staged") {
                Some(v) => v.as_bool().context("expected boolean staged")?,
                None => false,
            };
            let diff = if staged {
                staged_diff(&repo, &mut opts)?
            } else {
                repo.diff_index_to_workdir(None, Some(&mut opts))?
            };
            let result = diff.print(DiffFormat::Patch, |_, _, line| {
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
