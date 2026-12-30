//! Fixed local inspections. No shell, user-supplied flags or external diff drivers.
use super::*;
use git2::{DiffFormat, DiffOptions, ErrorCode, Repository, StatusOptions};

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
    pub(super) fn git_read(&self, name: &str, args: &Value) -> Result<String> {
        let expected = Self::git_metadata(self.git_base())
            .context("Open a repository root or a managed worktree")?;
        let repo = Repository::open(self.git_base())?;
        ensure!(
            repo.workdir().context("bare repository")?.canonicalize()? == self.git_base()
                && repo.path().canonicalize()? == expected,
            "Git workspace mismatch"
        );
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
                let tree = match repo.head() {
                    Ok(head) => Some(head.peel_to_tree()?),
                    Err(e) if e.code() == ErrorCode::UnbornBranch => None,
                    Err(e) => return Err(e.into()),
                };
                repo.diff_tree_to_index(tree.as_ref(), None, Some(&mut opts))?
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
mod tests {
    use super::*;
    #[tokio::test]
    async fn parent_scope_is_explicit_and_read_only() -> Result<()> {
        let d = tempfile::tempdir()?;
        let repo = d.path().join("repo");
        Repository::init(&repo)?;
        let sub = repo.join("src");
        std::fs::create_dir(&sub)?;
        for (dir, text) in [(d.path(), "outside"), (&repo, "broad"), (&sub, "narrow")] {
            std::fs::write(dir.join("AGENTS.md"), text)?;
        }
        let mut ws = Workspace::new(&sub)?;
        assert!(ws.repository_scope("")?.contains("repo/AGENTS.md"));
        assert!(!ws.git_root() && !ws.project_context().0.contains("broad"));
        ws.repository_scope("repo")?;
        let text = ws.project_context().0;
        assert!(
            text.find("broad").unwrap() < text.find("narrow").unwrap() && !text.contains("outside")
        );
        assert!(
            ws.execute("git_status", &json!({}))
                .await?
                .contains("AGENTS.md")
        );
        assert!(
            ws.execute("write", &json!({"path":"../bad","content":"x"}))
                .await
                .is_err()
        );
        Ok(())
    }
    #[tokio::test]
    async fn git_reads_separate_index_and_worktree() -> Result<()> {
        let d = tempfile::tempdir()?;
        let repo = Repository::init(d.path())?;
        let ws = Workspace::new(d.path())?;
        let path = d.path().join("file");
        std::fs::write(&path, "first\n")?;
        let mut index = repo.index()?;
        index.add_path(Path::new("file"))?;
        index.write()?;
        std::fs::write(path, "second\n")?;
        let status = ws.execute("git_status", &json!({})).await?;
        assert!(
            status.contains("INDEX_NEW") && status.contains("WT_MODIFIED"),
            "{status}"
        );
        let staged = ws.execute("git_diff", &json!({"staged":true})).await?;
        assert!(staged.contains("+first") && !staged.contains("second"));
        let diff = ws.execute("git_diff", &json!({})).await?;
        assert!(diff.contains("-first") && diff.contains("+second"));
        Ok(())
    }
}
