//! Per-turn file context for follow-ups. Reservations and access checks
//! remain independent of who has seen a file before.
use super::*;
use std::path::Path;

type Entries = VecDeque<(PathBuf, String)>;
const SUGGESTED_FILES: usize = 6;
const FILES_PER_WORKER: usize = 6;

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

    fn remember(&mut self, path: PathBuf, name: &str, edited: bool, slots: usize) {
        // Track readers separately so a long inspection cannot evict the
        // editors and an independent reader can take over after a failure.
        let entries = if edited {
            &mut self.editors
        } else {
            &mut self.readers
        };
        // Bound both one busy worker's share and the whole turn, which
        // can cycle through more names than there are concurrent slots.
        let mut count = 0;
        entries.retain(|(p, worker)| {
            if worker != name {
                // Only the latest editor, but keep other readers available.
                return !edited || p != &path;
            }
            if p == &path {
                return false;
            }
            count += 1;
            count < FILES_PER_WORKER
        });
        entries.push_front((path, name.to_owned()));
        entries.truncate(slots.saturating_mul(FILES_PER_WORKER));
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
            .remember(relative, name, edited, self.limit);
    }
}

impl State {
    pub(super) fn idle_editor(&self, name: &str, file: &Path) -> bool {
        let file = file.strip_prefix(".").unwrap_or(file);
        self.idle.contains_key(name)
            && !self.reserved(name)
            && self
                .files
                .editors
                .iter()
                .any(|(p, editor)| p == file && editor == name)
    }

    fn known_files(&self) -> impl Iterator<Item = (&Path, &str, &'static str)> {
        // List each file once, preferring a returning editor to a reader.
        let mut seen = HashSet::new();
        self.files
            .editors
            .iter()
            .map(|e| (e, "edited"))
            .chain(self.files.readers.iter().map(|e| (e, "read")))
            .filter(move |((path, name), _)| {
                self.idle.contains_key(name) && !self.reserved(name) && seen.insert(path)
            })
            .map(|((path, name), action)| (path.as_path(), name.as_str(), action))
    }

    pub(super) fn suggest_workers(&self, out: &mut String) {
        let mut prefix = " Reuse for follow-ups: ";
        for (path, name, action) in self.known_files().take(SUGGESTED_FILES) {
            let item = format!("{name} {action} {}", json!(path));
            if item.len() > 240 || out.len() + prefix.len() + item.len() > ROSTER_BYTES {
                continue;
            }
            out.push_str(prefix);
            out.push_str(&item);
            prefix = ", ";
        }
    }

    /// Explain substitutions in the launch receipt. The fallback name
    /// need not be the name the lead should address on the board.
    pub(super) fn reuse_workers(&self, jobs: &mut [Job]) -> Result<Vec<String>> {
        let mut routes = Vec::new();
        if jobs.iter().all(|job| job.reuse_for.is_none()) {
            return Ok(routes);
        }
        let owners: HashMap<_, _> = self
            .known_files()
            .map(|(path, name, _)| (path, name))
            .collect();
        let mut assigned = HashSet::new();
        for job in jobs {
            if let Some(file) = &job.reuse_for {
                let file = file.strip_prefix(".").unwrap_or(file);
                if let Some(&name) = owners.get(file)
                    && name != job.name
                {
                    routes.push(format!("{} → {name}", job.name));
                    name.clone_into(&mut job.name);
                }
            }
            ensure!(
                assigned.insert(&job.name),
                "two tasks would reuse {}. Group related changes into one assignment or omit reuse_for for an independent worker.",
                job.name
            );
        }
        Ok(routes)
    }
}
