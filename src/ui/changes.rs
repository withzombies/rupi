use super::*;
use std::{collections::BTreeSet, io::Read, path::Path};

#[derive(Default)]
pub(super) struct Snapshot {
    files: BTreeMap<PathBuf, Option<String>>,
    limited: bool,
    root: Option<cap_std::fs::Dir>,
}
impl Snapshot {
    pub fn capture(root: &Path) -> Self {
        let mut snap = Self::default();
        let mut remaining = 24 * 1024 * 1024;
        let Ok(dir) = cap_std::fs::Dir::open_ambient_dir(root, cap_std::ambient_authority()) else {
            return Self {
                limited: true,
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
            let Ok(e) = entry else {
                snap.limited = true;
                continue;
            };
            if !e.file_type().is_some_and(|t| t.is_file()) {
                continue;
            }
            if snap.files.len() >= 10000 {
                snap.limited = true;
                break;
            }
            let Ok(path) = e.path().strip_prefix(root) else {
                continue;
            };
            let data = (|| {
                let size = usize::try_from(e.metadata().ok()?.len()).ok()?;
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
            })();
            snap.limited |= data.is_none();
            snap.files.insert(path.into(), data);
        }
        snap.root = Some(dir);
        snap
    }
    pub fn compare(self, after: Self) -> String {
        if after.root.is_none() {
            return "Partial snapshot · workspace unavailable, cannot compare changes.\n".into();
        }
        const LIMIT: usize = 50_000;
        const TRUNCATED: &str = "\n[diff truncated]\n";
        let mut patch = String::from(
            "Turn changes · concurrent edits may be included · ignored files excluded\n",
        );
        if self.limited || after.limited {
            patch.push_str("Partial snapshot · unreadable, binary or oversized files omitted.\n");
        }
        let header_len = patch.len();
        for path in self
            .files
            .keys()
            .chain(after.files.keys())
            .collect::<BTreeSet<_>>()
        {
            let old = self.files.get(path);
            let new = after.files.get(path);
            if old == new {
                continue;
            }
            // A new ignore rule or a walk limit can hide an existing file.
            // Only include deleted contents when the path really disappeared.
            if new.is_none()
                && let Some(dir) = &after.root
                && !matches!(dir.symlink_metadata(path), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
            {
                continue;
            }
            let kind = if old.is_none() {
                "Added"
            } else if new.is_none() {
                "Deleted"
            } else {
                "Modified"
            };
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
#[test]
fn diff_uses_dirty_baseline() {
    let d = tempfile::tempdir().unwrap();
    let f = d.path().join("dirty");
    std::fs::write(&f, "existing\n").unwrap();
    let before = Snapshot::capture(d.path());
    std::fs::write(f, "existing\nadded\n").unwrap();
    std::fs::write(d.path().join("new"), "shell\n").unwrap();
    let patch = before.compare(Snapshot::capture(d.path()));
    assert!(
        patch.contains("+added") && patch.contains("+shell") && !patch.contains("+existing"),
        "{patch}"
    );
}

#[test]
fn ignored_files_are_not_deletions() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("data"), "old contents").unwrap();
    let before = Snapshot::capture(d.path());
    std::fs::write(d.path().join(".gitignore"), "data\n").unwrap();
    let patch = before.compare(Snapshot::capture(d.path()));
    assert!(
        !patch.contains("Deleted data") && !patch.contains("old contents"),
        "{patch}"
    );
}

#[test]
fn only_confirmed_deletions_are_reported() {
    let d = tempfile::tempdir().unwrap();
    let root = d.path().join("project");
    std::fs::create_dir(&root).unwrap();
    let file = root.join("gone");
    std::fs::write(&file, "contents").unwrap();
    let before = Snapshot::capture(&root);
    let before_loss = Snapshot::capture(&root);
    std::fs::remove_file(file).unwrap();
    assert!(
        before
            .compare(Snapshot::capture(&root))
            .contains("Deleted gone")
    );
    std::fs::remove_dir(&root).unwrap();
    let patch = before_loss.compare(Snapshot::capture(&root));
    assert!(
        patch.contains("Partial snapshot") && !patch.contains("Deleted gone"),
        "{patch}"
    );
}
#[test]
fn omitted_files_respect_diff_budget() {
    let mut before = Snapshot::default();
    for i in 0..5000 {
        before.files.insert(format!("binary-{i}").into(), None);
    }
    let dir = tempfile::tempdir().unwrap();
    let patch = before.compare(Snapshot::capture(dir.path()));
    assert!(patch.len() <= 50000 && patch.contains("truncated"));
}
