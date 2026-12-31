//! Live file-tool undo. Never infer authorship from a workspace diff.
use super::*;
use std::{collections::VecDeque, sync::Mutex};

const BYTES: usize = 16 * 1024 * 1024;
const LIMIT: usize = 128;

#[derive(Clone, Default)]
pub struct FileHistory(Arc<Mutex<VecDeque<Change>>>);

struct Change {
    path: PathBuf,
    before: Option<String>,
    after: String,
}

impl Change {
    fn size(&self) -> usize {
        self.before.as_ref().map_or(0, String::len) + self.after.len()
    }
}

impl FileHistory {
    pub(super) fn record(&self, path: &Path, before: Option<String>, after: String) {
        let mut entries = self.0.lock().unwrap();
        let change = Change {
            path: path.into(),
            before,
            after,
        };
        if change.size() > BYTES {
            entries.retain(|c| c.path != path);
            return;
        }
        entries.push_back(change);
        let mut size: usize = entries.iter().map(Change::size).sum();
        while size > BYTES || entries.len() > LIMIT {
            size -= entries.pop_front().unwrap().size();
        }
    }

    pub fn paths(&self, ws: &Workspace) -> Vec<PathBuf> {
        let mut paths = vec![];
        for c in self.0.lock().unwrap().iter().rev() {
            if let Ok(rel) = c.path.strip_prefix(ws.root())
                && !paths.iter().any(|p| p == rel)
            {
                paths.push(rel.to_owned());
            }
        }
        paths
    }

    /// Show what applying a restore would change. No model or shell involved.
    pub fn preview(&self, ws: &Workspace, name: &str) -> Result<String> {
        self.access(ws, name, false)
    }
    pub fn restore(&self, ws: &Workspace, name: &str) -> Result<String> {
        self.access(ws, name, true)
    }

    fn access(&self, ws: &Workspace, name: &str, apply: bool) -> Result<String> {
        let _lock = ws
            .mutations
            .lock()
            .map_err(|_| anyhow::anyhow!("mutation interrupted"))?;
        let path = ws.resolve(name)?;
        ensure!(
            path.starts_with(ws.root()),
            "only project files can be restored"
        );
        ws.require_writable(&path)?;
        let mut entries = self.0.lock().unwrap();
        let index = entries
            .iter()
            .rposition(|c| c.path == path)
            .context("no saved file-tool change for this path")?;
        let change = &entries[index];
        let (dir, rel) = ws.locate(&path)?;
        ensure!(
            read_text(dir, &rel)? == change.after,
            "restore conflict. File changed since the agent wrote it"
        );
        if !apply {
            let previous = change
                .before
                .as_deref()
                .unwrap_or("[remove newly created file]");
            return Ok(format!(
                "Restore {name}\nCurrent\n{}\nPrevious\n{}\nUse /restore --apply {name} to confirm.",
                crate::context::excerpt(&change.after, 4096),
                crate::context::excerpt(previous, 4096)
            ));
        }
        if let Some(before) = &change.before {
            // The caller holds the mutation lock. Do not capture undo as another edit.
            let mut restore = ws.clone();
            restore.history = None;
            restore.observations = None;
            restore.mutate(
                &path,
                "write",
                &json!({"content": before}),
                true,
                Some(&change.after),
            )?;
        } else {
            dir.remove_file(rel)?;
        }
        entries.remove(index);
        Ok(format!("Restored {name}"))
    }
}
