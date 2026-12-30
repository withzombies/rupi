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
