use super::*;

#[tokio::test]
async fn fork_keeps_dirty_original_and_separate_histories() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().join("project");
    let repo = git2::Repository::init(&root)?;
    let path = root.join("server");
    std::fs::write(&path, "base")?;
    let mut index = repo.index()?;
    index.add_path(Path::new("server"))?;
    index.write()?;
    let sig = git2::Signature::now("Test", "test@example.org")?;
    repo.commit(
        Some("HEAD"),
        &sig,
        &sig,
        "base",
        &repo.find_tree(index.write_tree()?)?,
        &[],
    )?;
    std::fs::write(&path, "dirty")?;
    let mut ui = testing::ui_with_model();
    ui.settings.workspace = Workspace::new(&root)?;
    ui.journal = Some(sessions::Journal::new(
        dir.path().join("logs"),
        root.canonicalize()?,
    ));
    ui.log_start(sessions::Prompt::plain("start", Mode::Chat), 0)?;
    ui.session.messages.push(Message::User("start".into()));
    ui.session.messages.push(Message::Assistant(Reply {
        text: "answer".into(),
        ..Default::default()
    }));
    ui.log_finish(Some("answer"), sessions::AnswerKind::Reply);
    let first = ui.journal.as_ref().unwrap().id().unwrap().to_owned();
    ui.fork("")?;
    assert_ne!(ui.journal.as_ref().unwrap().id(), Some(first.as_str()));
    assert_eq!(
        ui.journal
            .as_ref()
            .unwrap()
            .load(&first)?
            .state
            .messages
            .len(),
        2
    );
    ui.submit("/timeout 1800");
    let original = ui.settings.workspace.clone();
    ui.fork("--worktree trial")?;
    assert!(
        ui.settings
            .workspace
            .project_context()
            .0
            .contains("HEAD only")
    );
    assert_eq!(ui.settings.workspace.bash_limits(), (1800, 1800));
    ui.submit("/timeout off");
    assert_eq!(original.bash_limits(), (1800, 1800));
    let file = ui.settings.workspace.root().join("server");
    assert_eq!(std::fs::read_to_string(&file)?, "base");
    std::fs::write(file, "trial")?;
    assert!(
        ui.settings
            .workspace
            .execute("git_diff", &serde_json::json!({}))
            .await?
            .contains("+trial")
    );
    assert_eq!(std::fs::read_to_string(path)?, "dirty");
    assert!(
        ui.journal
            .as_ref()
            .unwrap()
            .load("latest")?
            .state
            .messages
            .len()
            >= 2
    );
    Ok(())
}

#[tokio::test]
async fn relative_grants_follow_the_active_checkout() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let checkout = dir.path().join("checkout");
    std::fs::create_dir(&checkout)?;
    std::fs::create_dir(dir.path().join("shared-artifacts"))?;
    let rules = dir.path().join("build-rules.txt");
    std::fs::write(&rules, "rules")?;
    let mut ui = testing::ui_with_model();
    ui.settings.workspace = Workspace::new(checkout)?;
    ui.submit("/sandbox read ../build-rules.txt");
    ui.submit("/sandbox add ../shared-artifacts");
    let ws = &ui.settings.workspace;
    assert!(ws.is_read_only(&rules.canonicalize()?));
    assert!(
        ws.roots()
            .contains(&dir.path().join("shared-artifacts").canonicalize()?)
    );
    Ok(())
}
