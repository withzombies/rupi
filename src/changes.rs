//! One workspace walk and comparison for the turn diff and shell recaps.
use cap_std::fs::Dir;
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Read,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

pub(crate) type Snapshot = Tree<String>;
const RECAP_PATHS: usize = 6;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Change {
    Modified,
    Deleted,
    Added,
}

impl Change {
    fn label(self, path: &Path) -> String {
        format!("{self:?} {}", path.to_string_lossy().escape_debug())
    }
}

/// Both bounded views should show the same files first. Show existing
/// edits before additions, then smaller groups of additions before large
/// ones. A directory name alone cannot tell us whether files are generated.
struct Changes<'a> {
    paths: Vec<(&'a Path, Change)>,
    summary: Option<String>,
}

impl<'a> Changes<'a> {
    fn new(mut paths: Vec<(&'a Path, Change)>) -> Self {
        if paths.len() <= RECAP_PATHS {
            return Self {
                paths,
                summary: None,
            };
        }
        let mut groups = BTreeMap::new();
        let mut modified = 0;
        let mut deleted = 0;
        for &(path, change) in &paths {
            match change {
                Change::Modified => modified += 1,
                Change::Deleted => deleted += 1,
                Change::Added => *groups.entry(path.iter().next()).or_insert(0usize) += 1,
            }
        }
        paths.sort_by_key(|&(path, change)| match change {
            Change::Modified => 0,
            Change::Deleted => 1,
            Change::Added => 1 + groups[&path.iter().next()],
        });
        let added = paths.len() - modified - deleted;
        let mut summary = format!("{modified} modified, {deleted} deleted, {added} added");
        if let Some((Some(dir), count)) = groups.into_iter().max_by_key(|(_, n)| *n)
            && count > RECAP_PATHS
        {
            let dir = bounded_label(dir.to_string_lossy().escape_debug().to_string(), 48);
            summary.push_str(&format!(" ({count} under {dir}/)"));
        }
        Self {
            paths,
            summary: Some(summary),
        }
    }
}

fn bounded_label(mut label: String, limit: usize) -> String {
    if label.len() > limit {
        label.truncate(label.floor_char_boundary(limit - '…'.len_utf8()));
        label.push('…');
    }
    label
}

#[derive(Default)]
pub(crate) struct Tree<T> {
    files: BTreeMap<PathBuf, Option<T>>,
    limited: bool,
    incomplete: bool,
    root: Option<Dir>,
}

impl<T: PartialEq> Tree<T> {
    fn changed<'a>(&'a self, after: &'a Self) -> Changes<'a> {
        let paths = self
            .files
            .keys()
            .chain(after.files.keys())
            .collect::<BTreeSet<_>>();
        let changed = paths.into_iter().filter_map(|path| {
            let old = self.files.get(path);
            let new = after.files.get(path);
            if old == new {
                return None;
            }
            let kind = match (old, new) {
                (None, _) if !self.incomplete => Change::Added,
                (_, None) if after.confirmed_missing(path) => Change::Deleted,
                (Some(Some(_)), Some(Some(_))) => Change::Modified,
                _ => return None,
            };
            Some((path.as_path(), kind))
        });
        Changes::new(changed.collect())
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

fn read_text(dir: &Dir, path: &Path, size: u64, remaining: usize) -> Option<String> {
    if size > 1024 * 1024 || size > remaining as u64 {
        return None;
    }
    let mut bytes = Vec::new();
    dir.open(path)
        .ok()?
        .take(size + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 != size || bytes.contains(&0) {
        return None;
    }
    String::from_utf8(bytes).ok()
}

impl Snapshot {
    pub fn capture(root: &Path) -> Self {
        Self::read(root, None, Self::BUDGET)
    }

    const BUDGET: usize = 24 * 1024 * 1024;

    fn read(root: &Path, baseline: Option<&Self>, mut remaining: usize) -> Self {
        let index = ShellSnapshot::metadata(root, None);
        let mut snapshot = Self {
            root: index.root,
            incomplete: index.incomplete,
            ..Self::default()
        };
        let Some(dir) = snapshot.root.as_ref() else {
            return snapshot;
        };
        let mut files: Vec<_> = index.files.into_iter().collect();
        // A build can create more text than the entire snapshot budget.
        // Compare files that had a readable baseline before spending it on new files.
        if let Some(before) = baseline {
            files.sort_by_key(|(path, _)| !matches!(before.files.get(path), Some(Some(_))));
        }
        for (path, stamp) in files {
            let text = stamp.and_then(|s| read_text(dir, &path, s.size, remaining));
            if let Some(content) = &text {
                remaining -= content.len();
            } else {
                snapshot.limited = true;
            }
            snapshot.files.insert(path, text);
        }
        snapshot
    }

    pub fn compare(self, root: &Path) -> String {
        let after = Self::read(root, Some(&self), Self::BUDGET);
        self.diff(after)
    }

    fn diff(self, after: Self) -> String {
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
        let changes = self.changed(&after);
        if let Some(total) = changes.summary {
            patch.push_str(&total);
            patch.push('\n');
        }
        let header_len = patch.len();
        for (path, kind) in changes.paths {
            let old = self.files.get(path);
            let new = after.files.get(path);
            patch.push_str(&kind.label(path));
            patch.push('\n');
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
        // Always inspect a small first batch. A scheduling pause or loading
        // ignore rules can otherwise exhaust the budget before the first file.
        const FIRST_BATCH: usize = 8;
        for (index, entry) in walk.enumerate() {
            if index >= FIRST_BATCH && deadline.is_some_and(|until| Instant::now() >= until) {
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
            let data = e.metadata().ok().map(|m| Stamp {
                file: (m.dev(), m.ino()),
                size: m.len(),
                modified: (m.mtime(), m.mtime_nsec()),
                changed: (m.ctime(), m.ctime_nsec()),
            });
            snap.limited |= data.is_none();
            snap.files.insert(path.into(), data);
        }
        snap.root = Some(dir);
        snap
    }

    pub fn recap(&self, after: &Self) -> Option<String> {
        if self.root.is_none() || after.root.is_none() {
            return None;
        }
        let changes = self.changed(after);
        let mut paths = changes.paths.into_iter();
        let mut labels = vec![];
        for (path, kind) in paths.by_ref().take(RECAP_PATHS) {
            labels.push(bounded_label(kind.label(path), 108));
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
        let total = changes
            .summary
            .map_or_else(String::new, |s| format!("{s} · "));
        Some(format!(
            "Workspace changes during command · {total}{} · {partial}concurrent edits may be included",
            labels.join(", ")
        ))
    }
}

#[cfg(test)]
mod tests;
