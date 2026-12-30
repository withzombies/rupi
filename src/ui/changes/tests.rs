use super::*;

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
