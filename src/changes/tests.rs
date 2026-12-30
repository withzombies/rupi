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
    let dir = tempfile::tempdir().unwrap();
    let mut before = Snapshot::capture(dir.path());
    for i in 0..5000 {
        before.files.insert(format!("binary-{i}").into(), None);
    }
    let patch = before.compare(Snapshot::capture(dir.path()));
    assert!(patch.len() <= 50000 && patch.contains("truncated"));
}

#[test]
fn shell_recap_respects_ignore_rules_and_escapes_single_line_paths() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let dir = root.path();
    std::fs::write(dir.join("same-size"), "old")?;
    std::fs::write(dir.join("later-hidden"), "hidden secret")?;
    std::fs::write(dir.join(".gitignore"), "*.skip\n")?;
    let before = ShellSnapshot::metadata(dir, None);
    std::fs::write(dir.join("file\nwith\tescape"), [0, 1, 2])?;
    std::fs::write(dir.join(".gitignore"), "*.skip\nlater-hidden\n")?;
    std::fs::write(dir.join("ignored.skip"), "secret")?;
    std::fs::write(dir.join("tmp"), "new")?;
    std::fs::rename(dir.join("tmp"), dir.join("same-size"))?;
    std::os::unix::fs::symlink(dir.join("ignored.skip"), dir.join("link"))?;
    let after = ShellSnapshot::metadata(dir, None);
    let recap = before.recap(&after).unwrap();
    assert_eq!(recap.lines().count(), 1);
    assert!(
        recap.starts_with("Workspace changes during command · "),
        "{recap}"
    );
    assert!(recap.contains(r"Added file\nwith\tescape"), "{recap}");
    assert!(recap.contains("Modified same-size"));
    for hidden in ["later-hidden", "ignored.skip", "link", "secret"] {
        assert!(!recap.contains(hidden), "{recap}");
    }
    assert!(after.recap(&ShellSnapshot::metadata(dir, None)).is_none());
    Ok(())
}

#[test]
fn shell_recap_bounds_long_paths_and_counts_omissions() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let dir = root.path();
    let before = ShellSnapshot::metadata(dir, None);
    for i in 0..20 {
        std::fs::write(dir.join(format!("p-{i:02}-{}", "日".repeat(72))), "data")?;
    }
    let after = ShellSnapshot::metadata(dir, None);
    let recap = before.recap(&after).unwrap();
    assert!(recap.len() < 900 && recap.contains("+14 more"), "{recap}");
    assert!(recap.contains("Added p-00") && !recap.contains("Added p-06"));
    std::fs::remove_dir_all(dir)?;
    assert!(after.recap(&ShellSnapshot::metadata(dir, None)).is_none());
    Ok(())
}

#[test]
fn a_walk_cut_short_does_not_invent_changes_for_unvisited_paths() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    std::fs::write(root.path().join("already-there"), "content")?;
    let before = ShellSnapshot::metadata(root.path(), None);
    let partial = ShellSnapshot::metadata(root.path(), Some(Instant::now()));
    assert!(!before.partial());
    assert_eq!(before.files.len(), 1);
    assert!(partial.partial() && partial.files.is_empty());
    assert!(before.recap(&partial).is_none());
    assert!(partial.recap(&before).is_none());
    Ok(())
}
