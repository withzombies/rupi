//! Per-turn file context for follow-ups. Reservations and access checks
//! remain independent of who has seen a file before.
use super::*;
use std::path::Path;

type Entries = VecDeque<(PathBuf, String)>;
const RECENT_FILES: usize = 6;

#[derive(Default)]
pub(super) struct Recent {
    editors: Entries,
    readers: Entries,
}

impl Recent {
    pub(super) fn forget(&mut self, name: &str) {
        self.editors.retain(|(_, worker)| worker != name);
        self.readers.retain(|(_, worker)| worker != name);
    }

    fn remember(&mut self, path: PathBuf, name: &str, edited: bool) {
        // Track readers separately so a long inspection cannot evict the
        // editors and an independent reader can take over after a failure.
        let entries = if edited {
            &mut self.editors
        } else {
            &mut self.readers
        };
        entries.retain(|(p, _)| p != &path);
        entries.push_front((path, name.to_owned()));
        entries.truncate(RECENT_FILES);
    }
}

impl Pool {
    pub(in crate::agent) fn remember_file(&self, name: &str, ws: &Workspace, call: &Call) {
        let edited = match call.name.as_str() {
            "read" => false,
            "edit" | "write" => true,
            _ => return,
        };
        let Some(path) = call.args["path"].as_str() else {
            return;
        };
        let absolute = ws.root().join(path);
        // Only project files, never private grants or shell arguments.
        let Ok(relative) = absolute.strip_prefix(ws.root()) else {
            return;
        };
        let relative: PathBuf = relative.components().collect();
        self.state
            .lock()
            .unwrap()
            .files
            .remember(relative, name, edited);
    }
}

impl State {
    fn known_files(&self) -> impl Iterator<Item = (&Path, &str, &'static str)> {
        // List each file once, preferring a returning editor to a reader.
        let mut seen = HashSet::new();
        self.files
            .editors
            .iter()
            .map(|e| (e, "edited"))
            .chain(self.files.readers.iter().map(|e| (e, "read")))
            .filter(move |((path, name), _)| {
                self.idle.contains_key(name) && !self.active.contains_key(name) && seen.insert(path)
            })
            .map(|((path, name), action)| (path.as_path(), name.as_str(), action))
    }

    pub(super) fn suggest_workers(&self, out: &mut String) {
        let mut prefix = " Reuse for follow-ups: ";
        for (path, name, action) in self.known_files().take(RECENT_FILES) {
            let item = format!("{name} {action} {}", json!(path));
            if item.len() > 240 || out.len() + prefix.len() + item.len() > ROSTER_BYTES {
                continue;
            }
            out.push_str(prefix);
            out.push_str(&item);
            prefix = ", ";
        }
    }

    pub(super) fn reuse_workers(&self, jobs: &mut [Job]) -> Result<()> {
        if jobs.iter().all(|job| job.reuse_for.is_none()) {
            return Ok(());
        }
        let mut assigned = HashSet::new();
        for job in jobs {
            if let Some(file) = &job.reuse_for {
                let file = file.strip_prefix(".").unwrap_or(file);
                if let Some((_, name, _)) = self.known_files().find(|(p, _, _)| *p == file) {
                    job.name = name.to_owned();
                }
            }
            ensure!(
                assigned.insert(&job.name),
                "two tasks would reuse {}. Group related changes into one assignment or omit reuse_for for an independent worker.",
                job.name
            );
        }
        Ok(())
    }
}
