//! One workspace walk and comparison for the turn diff and shell recaps.
use cap_std::fs::Dir;
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Read,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

pub(crate) type Snapshot = Tree<String>;

#[derive(Default)]
pub(crate) struct Tree<T> {
    files: BTreeMap<PathBuf, Option<T>>,
    limited: bool,
    incomplete: bool,
    root: Option<Dir>,
}

impl<T: PartialEq + Default> Tree<T> {
    fn scan(
        root: &Path,
        deadline: Option<Instant>,
        mut read: impl FnMut(&Dir, &Path, &std::fs::Metadata) -> Option<T>,
    ) -> Self {
        let mut snap = Self::default();
        let Ok(dir) = Dir::open_ambient_dir(root, cap_std::ambient_authority()) else {
            return Self {
                incomplete: true,
                ..Self::default()
            };
        };
        let walk = ignore::WalkBuilder::new(root)
            .parents(false)
            .hidden(false)
            .require_git(false)
            .sort_by_file_path(|a, b| a.cmp(b))
            .filter_entry(|e| e.file_name() != ".git")
            .build();
        for entry in walk {
            if deadline.is_some_and(|until| Instant::now() >= until) {
                snap.incomplete = true;
                break;
            }
            let Ok(e) = entry else {
                snap.incomplete = true;
                continue;
            };
            if !e.file_type().is_some_and(|t| t.is_file()) {
                continue;
            }
            if snap.files.len() >= 10000 {
                snap.incomplete = true;
                break;
            }
            let Ok(path) = e.path().strip_prefix(root) else {
                continue;
            };
            let data = e
                .metadata()
                .ok()
                .and_then(|metadata| read(&dir, path, &metadata));
            snap.limited |= data.is_none();
            snap.files.insert(path.into(), data);
        }
        snap.root = Some(dir);
        snap
    }
    fn changed<'a>(&'a self, after: &'a Self) -> impl Iterator<Item = (&'a PathBuf, &'static str)> {
        let paths = self
            .files
            .keys()
            .chain(after.files.keys())
            .collect::<BTreeSet<_>>();
        paths.into_iter().filter_map(|path| {
            let old = self.files.get(path);
            let new = after.files.get(path);
            if old == new {
                return None;
            }
            let kind = match (old, new) {
                (None, _) if !self.incomplete => "Added",
                (_, None) if after.confirmed_missing(path) => "Deleted",
                (Some(_), Some(_)) => "Modified",
                _ => return None,
            };
            Some((path, kind))
        })
    }

    // A new ignore rule or a walk limit can hide an existing file.
    fn confirmed_missing(&self, path: &Path) -> bool {
        !self.incomplete && self.root.as_ref().is_some_and(|dir| {
            matches!(dir.symlink_metadata(path), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
        })
    }

    fn partial(&self) -> bool {
        self.incomplete || self.limited
    }
}

impl Snapshot {
    pub fn capture(root: &Path) -> Self {
        let mut remaining = 24 * 1024 * 1024;
        Self::scan(root, None, |dir, path, metadata| {
            let size = usize::try_from(metadata.len()).ok()?;
            if size > 1024 * 1024 || size > remaining {
                return None;
            }
            let mut bytes = Vec::new();
            dir.open(path)
                .ok()?
                .take(size as u64 + 1)
                .read_to_end(&mut bytes)
                .ok()?;
            if bytes.len() != size || bytes.contains(&0) {
                return None;
            }
            remaining -= size;
            String::from_utf8(bytes).ok()
        })
    }
    pub fn compare(self, after: Self) -> String {
        if self.root.is_none() || after.root.is_none() {
            return "Partial snapshot · workspace unavailable, cannot compare changes.\n".into();
        }
        const LIMIT: usize = 50_000;
        const TRUNCATED: &str = "\n[diff truncated]\n";
        let mut patch = String::from(
            "Turn changes · concurrent edits may be included · ignored files excluded\n",
        );
        if self.partial() || after.partial() {
            patch.push_str("Partial snapshot · unreadable, binary or oversized files omitted.\n");
        }
        let header_len = patch.len();
        for (path, kind) in self.changed(&after) {
            let old = self.files.get(path);
            let new = after.files.get(path);
            patch.push_str(&format!("{kind} {}\n", path.display()));
            if !matches!(old, Some(None)) && !matches!(new, Some(None)) {
                let diff = similar::TextDiff::configure()
                    .timeout(Duration::from_millis(80))
                    .diff_lines(
                        old.and_then(Option::as_deref).unwrap_or(""),
                        new.and_then(Option::as_deref).unwrap_or(""),
                    );
                patch.push_str(&diff.unified_diff().context_radius(2).to_string());
            }
            if patch.len() > LIMIT {
                patch.truncate(patch.floor_char_boundary(LIMIT - TRUNCATED.len()));
                patch.push_str(TRUNCATED);
                break;
            }
        }
        if patch.len() == header_len {
            patch.push_str("No captured text changes.\n");
        }
        patch
    }
}

/// Metadata only. Even identical contents can be rewritten or touched. Never
/// attribute an observed change exclusively to the shell spanning the scan.
#[derive(Default, PartialEq)]
pub(crate) struct Stamp {
    file: (u64, u64),
    size: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}

pub(crate) type ShellSnapshot = Tree<Stamp>;

impl ShellSnapshot {
    pub fn capture(root: &Path) -> Self {
        let until = Instant::now() + Duration::from_millis(50);
        Self::metadata(root, Some(until))
    }

    fn metadata(root: &Path, deadline: Option<Instant>) -> Self {
        use std::os::unix::fs::MetadataExt;
        Self::scan(root, deadline, |_, _, m| {
            Some(Stamp {
                file: (m.dev(), m.ino()),
                size: m.len(),
                modified: (m.mtime(), m.mtime_nsec()),
                changed: (m.ctime(), m.ctime_nsec()),
            })
        })
    }

    pub fn recap(&self, after: &Self) -> Option<String> {
        if self.root.is_none() || after.root.is_none() {
            return None;
        }
        let mut paths = self.changed(after);
        let mut labels = vec![];
        for (path, kind) in paths.by_ref().take(6) {
            let mut label = format!("{kind} {}", path.to_string_lossy().escape_debug());
            if label.len() > 120 {
                label.truncate(label.floor_char_boundary(117));
                label.push('…');
            }
            labels.push(label);
        }
        if labels.is_empty() {
            return None;
        }
        let remaining = paths.count();
        if remaining > 0 {
            labels.push(format!("+{remaining} more"));
        }
        let partial = if self.partial() || after.partial() {
            "partial scan · "
        } else {
            ""
        };
        Some(format!(
            "Workspace changes during command · {} · {partial}concurrent edits may be included",
            labels.join(", ")
        ))
    }
}

#[cfg(test)]
mod tests;
