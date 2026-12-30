use super::*;

#[test]
fn project_documents_skip_symlinks_binary_files_and_parent_directories() -> Result<()> {
    let parent = tempfile::tempdir()?;
    let root = parent.path().join("project");
    std::fs::create_dir(&root)?;
    let mut ws = Workspace::new(&root)?;
    std::fs::write(parent.path().join("AGENTS.md"), "parent")?;
    std::fs::write(root.join("README.md"), b"binary\0data")?;
    assert!(ws.project_context().0.is_empty());
    std::fs::write(root.join("other"), "linked")?;
    std::os::unix::fs::symlink("other", root.join("AGENTS.md"))?;
    std::fs::write(root.join("README.md"), "overview")?;
    let docs = ws.project_context().0;
    assert!(docs.contains("overview") && !docs.contains("linked"));
    std::fs::write(
        root.join("README.md"),
        format!("{}\n## Testing", "x".repeat(2048)),
    )?;
    let (excerpt, inventory) = ws.project_context();
    assert!(!excerpt.contains("Testing") && inventory.contains("omitted headings ## Testing"));
    ws.full_documents = true;
    assert!(ws.project_context().0.contains("Testing"));
    Ok(())
}
