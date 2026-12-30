use super::*;

#[test]
fn diff_uses_dirty_baseline() {
    let d = tempfile::tempdir().unwrap();
    let f = d.path().join("dirty");
    std::fs::write(&f, "existing\n").unwrap();
    let before = Snapshot::capture(d.path());
    std::fs::write(f, "existing\nadded\n").unwrap();
    std::fs::write(d.path().join("new"), "shell\n").unwrap();
    let patch = before.compare(d.path());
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
    let patch = before.compare(d.path());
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
    assert!(before.compare(&root).contains("Deleted gone"));
    std::fs::remove_dir(&root).unwrap();
    let patch = before_loss.compare(&root);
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
    let patch = before.compare(dir.path());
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
fn a_missing_baseline_or_followup_is_not_evidence_of_an_edit() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let dir = root.path();
    std::fs::write(dir.join("unread"), "still the same")?;
    for (start, end) in [(0, 32), (32, 0)] {
        let before = Snapshot::read(dir, None, start);
        let after = Snapshot::read(dir, Some(&before), end);
        let patch = before.diff(after);
        assert!(
            patch.contains("Partial snapshot") && !patch.contains("Modified unread"),
            "{patch}"
        );
    }
    Ok(())
}

#[test]
fn new_output_cannot_consume_the_snapshot_budget_ahead_of_existing_files() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let dir = root.path();
    std::fs::write(dir.join("main.rs"), "original\n")?;
    std::fs::write(dir.join("untouched"), "unchanged\n")?;
    let before = Snapshot::capture(dir);
    std::fs::write(dir.join("main.rs"), "replacement\n")?;
    std::fs::write(dir.join("build-00"), "x".repeat(32))?;
    let after = Snapshot::read(dir, Some(&before), 32);
    let patch = before.diff(after);
    assert!(
        patch.contains("-original") && patch.contains("+replacement"),
        "{:.200}",
        patch
    );
    assert!(!patch.contains("Modified untouched"));
    assert!(patch.contains("Partial snapshot"));
    Ok(())
}

#[test]
fn a_large_batch_of_new_files_cannot_hide_source_changes() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let dir = root.path();
    std::fs::create_dir(dir.join("src"))?;
    std::fs::write(dir.join("src/main.rs"), "original\n")?;
    std::fs::write(dir.join("src/obsolete.rs"), "old\n")?;
    let before = Snapshot::capture(dir);
    let shell = ShellSnapshot::metadata(dir, None);
    std::fs::create_dir(dir.join("build"))?;
    for i in 0..40 {
        std::fs::write(
            dir.join(format!("build/output-{i:02}")),
            "generated\n".repeat(300),
        )?;
    }
    std::fs::write(dir.join("src/main.rs"), "replacement\n")?;
    std::fs::remove_file(dir.join("src/obsolete.rs"))?;
    std::fs::write(dir.join("src/parser.rs"), "new module\n")?;
    let patch = before.compare(dir);
    let recap = shell.recap(&ShellSnapshot::metadata(dir, None)).unwrap();
    for text in [&patch, &recap] {
        for label in [
            "Modified src/main.rs",
            "Deleted src/obsolete.rs",
            "Added src/parser.rs",
            "41 added",
            "40 under build/",
        ] {
            assert!(text.contains(label), "missing {label} in {:.320}", text);
        }
    }
    assert!(patch.contains("+replacement") && patch.contains("+new module"));
    assert!(patch.len() <= 50000 && patch.contains("[diff truncated]"));
    assert!(recap.len() < 900 && recap.contains("+37 more"));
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
fn a_small_shell_recap_survives_a_delay_before_the_first_entry() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let dir = root.path();
    std::fs::create_dir(dir.join("logs"))?;
    std::fs::write(dir.join("logs/session.jsonl"), "pending")?;
    std::fs::write(dir.join("sample"), "content")?;
    // Simulate the whole budget expiring during setup or a scheduling pause.
    let delayed = || ShellSnapshot::metadata(dir, Some(Instant::now()));
    let before = delayed();
    std::fs::copy(dir.join("sample"), dir.join("generated"))?;
    let after = delayed();
    assert!(
        before
            .recap(&after)
            .is_some_and(|s| s.contains("Added generated"))
    );
    Ok(())
}

#[test]
fn a_walk_cut_short_does_not_invent_changes_for_unvisited_paths() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    for i in 0..32 {
        std::fs::write(root.path().join(format!("already-there-{i:02}")), "content")?;
    }
    let before = ShellSnapshot::metadata(root.path(), None);
    let partial = ShellSnapshot::metadata(root.path(), Some(Instant::now()));
    assert!(!before.partial());
    assert_eq!(before.files.len(), 32);
    assert!(partial.partial() && partial.files.len() < before.files.len());
    assert!(before.recap(&partial).is_none());
    assert!(partial.recap(&before).is_none());

    std::fs::write(root.path().join("already-there-00"), "new contents")?;
    let changed = ShellSnapshot::metadata(root.path(), Some(Instant::now()));
    let recap = before.recap(&changed).unwrap();
    assert!(recap.contains("Modified already-there-00") && recap.contains("partial scan"));
    assert!(!recap.contains("Deleted"), "{recap}");
    Ok(())
}
