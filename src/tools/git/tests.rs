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
async fn git_diff_can_focus_on_a_literal_path_before_clipping() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let repo = Repository::init(dir.path())?;
    let ws = Workspace::new(dir.path())?;
    std::fs::create_dir(dir.path().join("src"))?;
    let mut index = repo.index()?;
    for (file, text) in [
        ("big", "unrelated\n".repeat(9000)),
        ("src/a1", "other file\n".into()),
        ("src/a[1]", "target\n".into()),
    ] {
        std::fs::write(dir.path().join(file), text)?;
        index.add_path(Path::new(file))?;
    }
    index.write()?;
    std::fs::write(dir.path().join("src/a1"), "unrelated change\n")?;
    std::fs::write(dir.path().join("src/a[1]"), "edited\n")?;
    let staged = ws
        .execute("git_diff", &json!({"path":"src/a[1]", "staged":true}))
        .await?;
    assert!(staged.contains("+target"));
    assert!(!staged.contains("unrelated") && !staged.contains("other file"));
    let patch = ws
        .execute("git_diff", &json!({"path":"./src/a[1]"}))
        .await?;
    assert!(patch.contains("-target") && patch.contains("+edited"));
    assert!(!patch.contains("unrelated"));
    std::fs::remove_file(dir.path().join("src/a[1]"))?;
    let deleted = ws.execute("git_diff", &json!({"path":"src/a[1]"})).await?;
    assert!(deleted.contains("-target") && !deleted.contains("unrelated"));
    for other in ["src/*", "*", "src", "#comment", "!src/a1"] {
        let none = ws.execute("git_diff", &json!({"path":other})).await?;
        assert_eq!(none, "No changes in this diff", "{other}");
    }
    let all = ws.execute("git_diff", &json!({})).await?;
    assert!(all.contains("unrelated change") && all.contains("-target"));
    Ok(())
}

#[tokio::test]
async fn invalid_git_diff_paths_do_not_fall_back_to_the_whole_repository() -> Result<()> {
    let dir = tempfile::tempdir()?;
    Repository::init(dir.path())?;
    let ws = Workspace::new(dir.path())?;
    for path in json!([
        null,
        7,
        "",
        ".",
        "./",
        "../other",
        "src/../file",
        "/other",
        "a\0b"
    ])
    .as_array()
    .unwrap()
    {
        assert!(
            ws.execute("git_diff", &json!({"path":path})).await.is_err(),
            "{path}"
        );
    }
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
    assert_eq!(ws.staged_count()?, 1);
    let status = ws.execute("git_status", &json!({})).await?;
    assert!(
        status.contains("INDEX_NEW") && status.contains("WT_MODIFIED"),
        "{status}"
    );
    let staged = ws.execute("git_diff", &json!({"staged":true})).await?;
    assert!(staged.contains("+first") && !staged.contains("second"));
    let diff = ws.execute("git_diff", &json!({})).await?;
    assert!(diff.contains("-first") && diff.contains("+second"));
    let user = git2::Signature::now("Test", "test@example.invalid")?;
    let tree = repo.find_tree(index.write_tree()?)?;
    repo.commit(Some("HEAD"), &user, &user, "baseline", &tree, &[])?;
    assert_eq!(ws.staged_count()?, 0, "the worktree alone changed");
    index.add_path(Path::new("file"))?;
    index.write()?;
    assert_eq!(ws.staged_count()?, 1);
    Ok(())
}
