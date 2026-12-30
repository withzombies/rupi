use super::*;
use ratatui_textarea::CursorMove;
use testing::{key, project};

#[test]
fn completion_edits_at_the_cursor_once_and_preserves_other_lines_and_undo() -> Result<()> {
    let (_dir, mut u, _) = project()?;
    let root = u.settings.workspace.root();
    std::fs::create_dir(root.join("文档"))?;
    std::fs::write(root.join("文档/hello.rs"), "")?;
    std::fs::write(root.join("other.txt"), "")?;
    let original = "λ 文 please\nother";
    u.edit = editor(original);
    u.edit.move_cursor(CursorMove::Jump(0, 3));
    key(&mut u, K::Tab, Mod::NONE);
    assert_eq!(u.edit.lines(), ["λ 文档/ please", "other"]);
    key(&mut u, K::Tab, Mod::NONE);
    assert_eq!(u.edit.lines(), ["λ 文档/hello.rs please", "other"]);
    assert!(u.edit.undo());
    assert_eq!(u.edit.lines(), ["λ 文档/ please", "other"]);
    assert!(u.edit.undo());
    assert_eq!(u.edit.lines().join("\n"), original);
    Ok(())
}

#[test]
fn shell_completions_insert_a_single_literal_argument_and_leave_sharing_unchanged() -> Result<()> {
    let (_dir, mut u, _) = project()?;
    let name = "part a's $report; final";
    std::fs::write(u.settings.workspace.root().join(name), "")?;
    for prefix in ["!cat ", "!!cat ", "/bg cat ", "/attach "] {
        let before = format!("{prefix}par");
        u.edit = editor(&before);
        let sharing = u.shell_draft();
        key(&mut u, K::Tab, Mod::NONE);
        let line = &u.edit.lines()[0];
        assert_eq!(
            shlex::split(line.strip_prefix(prefix).unwrap()),
            Some(vec![name.to_owned()]),
            "{line}"
        );
        assert!(u.shell_draft() == sharing);
        assert!(u.edit.undo());
        assert_eq!(u.edit.lines(), [before]);
    }
    u.edit = editor("explain par");
    key(&mut u, K::Tab, Mod::NONE);
    assert_eq!(u.edit.lines(), [format!("explain {name}")]);
    Ok(())
}

#[test]
fn ambiguous_matches_are_sorted_and_tokens_are_never_completed_across_a_selection() -> Result<()> {
    let (_dir, mut u, _) = project()?;
    for name in ["beta", "alpha-b", "alpha-a"] {
        std::fs::write(u.settings.workspace.root().join(name), "")?;
    }
    u.edit = editor("alpha");
    key(&mut u, K::Tab, Mod::NONE);
    assert_eq!(u.edit.lines(), ["alpha"]);
    assert_eq!(u.pending.pop().unwrap().to_string(), "alpha-a   alpha-b");
    u.edit = editor("look be");
    u.edit.select_all();
    key(&mut u, K::Tab, Mod::NONE);
    assert_eq!(u.edit.lines(), ["look be"]);
    Ok(())
}

#[cfg(unix)]
#[test]
fn completion_does_not_read_outside_the_workspace_or_insert_control_characters() -> Result<()> {
    let (dir, mut u, _) = project()?;
    let root = u.settings.workspace.root();
    std::fs::write(dir.path().join("private"), "")?;
    std::os::unix::fs::symlink(dir.path(), root.join("outside"))?;
    std::fs::write(root.join("bad\nname"), "")?;
    for prefix in [
        "outside/priv",
        "../priv",
        "./../priv",
        "bad",
        "missing/foo",
        "has space ",
    ] {
        u.edit = editor(prefix);
        key(&mut u, K::Tab, Mod::NONE);
        assert_eq!(u.edit.lines(), [prefix]);
        assert!(u.pending.is_empty());
    }
    Ok(())
}

#[tokio::test]
async fn tab_inside_a_running_turn_completes_shell_paths_without_scheduling_a_followup()
-> Result<()> {
    let (_dir, mut u, _) = project()?;
    let folder = u.settings.workspace.root().join("test files");
    std::fs::create_dir(&folder)?;
    std::fs::write(folder.join("log.txt"), "")?;
    testing::mark_busy(&mut u, Mode::Chat);
    u.edit = editor("!!cat tes");
    key(&mut u, K::Tab, Mod::NONE);
    key(&mut u, K::Tab, Mod::NONE);
    assert_eq!(
        shlex::split(&u.edit.lines()[0]).unwrap(),
        ["!!cat", "test files/log.txt"]
    );
    assert!(u.queue.items.is_empty() && u.user_shell.is_none());
    Ok(())
}

#[test]
fn completed_filenames_cannot_expand_the_contents_of_unrelated_pastes() -> Result<()> {
    let (_dir, mut u, _) = project()?;
    let marker = u.pastes.fold("private".repeat(500));
    let name = format!("path-{marker}");
    std::fs::write(u.settings.workspace.root().join(&name), "")?;
    for prefix in ["open ", "!cat ", "/bg cat "] {
        u.edit = editor(&format!("{prefix}pa"));
        key(&mut u, K::Tab, Mod::NONE);
        let expanded = u.pastes.expand(&u.edit.lines()[0]);
        assert!(!expanded.contains("private"));
        let argument = expanded.strip_prefix(prefix).unwrap();
        if prefix == "open " {
            assert_eq!(argument, name);
        } else {
            assert_eq!(shlex::split(argument), Some(vec![name.clone()]));
        }
    }
    Ok(())
}
