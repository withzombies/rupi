use super::*;
use crate::ui::testing::{render, ui};

fn enter(ui: &mut Ui, text: &str) {
    ui.edit = editor(text);
    assert!(ui.key(KeyEvent::new(K::Enter, Mod::NONE)).is_none());
}

async fn finish(ui: &mut Ui) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while ui.user_shell.is_some() {
            ui.poll_command().await;
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn direct_commands_can_be_retimed_and_stopped_before_launch() -> Result<()> {
    let (_dir, mut ui, _model) = testing::project()?;
    ui.settings.workspace.set_shell_sandbox(false);
    for prefix in ["!", "!!"] {
        enter(&mut ui, &format!("{prefix}touch should-not-run"));
        // Current-thread runtime, no yield between Enter and control.
        ui.bash_command("/timeout", "you 45");
        assert_eq!(ui.hint, "you · 45s left");
        assert_eq!(ui.shells().next().unwrap().1.remaining_seconds(), 45);
        ui.bash_command("/kill", "you");
        assert_eq!(ui.hint, "Stopping your command");
        finish(&mut ui).await;
        assert!(!ui.settings.workspace.root().join("should-not-run").exists());
        let staged = std::mem::take(&mut ui.staged).resolve().await;
        if prefix == "!!" {
            assert!(staged.is_empty());
        } else {
            assert_eq!(staged.len(), 1);
            assert!(staged[0].contains("stopped by user before launch"));
        }
    }
    Ok(())
}

#[tokio::test]
async fn direct_commands_need_no_model_or_permission_and_only_share_on_submit() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut ui = ui();
    ui.settings.workspace = Workspace::new(dir.path())?;
    ui.settings.workspace.set_shell_sandbox(false);
    ui.settings.access = Access::Read;
    ui.default_mode = Mode::Plan;
    enter(&mut ui, "!printf 'hello' > sample; cat sample");
    assert!(!ui.busy() && ui.inputs.is_empty());
    finish(&mut ui).await;
    assert_eq!(std::fs::read_to_string(dir.path().join("sample"))?, "hello");
    assert!(ui.session.messages.is_empty());
    assert!(render(&mut ui, 90, 6).contains("1 command staged"));
    ui.session.jobs.retain_logs(true);
    enter(&mut ui, "!!printf hidden >&2; exit 7");
    finish(&mut ui).await;
    assert!(ui.pending.iter().any(|s| s.to_string().contains("hidden")));
    assert!(ui.history.search("hidden").is_empty());
    ui.key(KeyEvent::new(K::Up, Mod::NONE));
    assert!(ui.shell_draft().is_some());
    assert_eq!(ui.edit.lines(), ["!printf 'hello' > sample; cat sample"]);
    ui.key(KeyEvent::new(K::Down, Mod::NONE));
    assert!(ui.session.jobs.log("#1", "hidden", 0).is_err());
    assert!(ui.last_error.is_empty());
    assert_eq!(ui.staged.len(), 1);
    ui.submit("missing model");
    assert_eq!(ui.staged.len(), 1);
    let results = ui.staged.clone().resolve().await;
    assert!(results[0].contains("host · exit 0") && results[0].ends_with("hello"));
    assert!(!results[0].contains("hidden"));
    ui.clear();
    assert_eq!(ui.staged.len(), 0);
    Ok(())
}

#[tokio::test]
async fn a_private_paste_cannot_be_sent_to_the_lead_or_tab_queue() {
    let mut ui = ui();
    testing::mark_busy(&mut ui, Mode::Chat);
    ui.paste_text(&format!("!!printf private_result # {}", "x".repeat(2000)));
    assert!(ui.edit.lines()[0].starts_with("!![pasted "));
    assert!(render(&mut ui, 72, 6).contains("sandbox · private"));
    ui.key(KeyEvent::new(K::Tab, Mod::NONE));
    assert!(ui.queue.items.is_empty() && ui.shell_draft().is_some());
    ui.key(KeyEvent::new(K::Enter, Mod::NONE));
    finish(&mut ui).await;
    assert!(ui.pending.iter().any(|s| s.to_string() == "private_result"));
    assert!(ui.session.messages.is_empty() && ui.busy());
    assert_eq!(ui.staged.len(), 0);
    assert!(ui.history.search("private_result").is_empty());
    ui.cancel();
}

#[tokio::test]
async fn queued_turn_owns_its_shell_results_and_recall_keeps_them_in_order() {
    let mut ui = ui();
    testing::mark_busy(&mut ui, Mode::Chat);
    enter(&mut ui, "!printf first");
    ui.edit = editor("explain");
    ui.key(KeyEvent::new(K::Tab, Mod::NONE));
    assert_eq!(ui.staged.len(), 0);
    finish(&mut ui).await;
    enter(&mut ui, "!printf second >&2; exit 3");
    finish(&mut ui).await;
    assert_eq!(ui.staged.len(), 1);
    ui.recall_queued();
    assert_eq!(ui.edit.lines(), ["explain"]);
    assert!(render(&mut ui, 80, 6).contains("2 commands staged"));
    let results = std::mem::take(&mut ui.staged).resolve().await;
    assert_eq!(results.len(), 2);
    assert!(results[0].ends_with("first"));
    assert!(results[1].contains("exit status: 3") && results[1].ends_with("second"));
    ui.cancel();
}

#[tokio::test]
async fn escape_stops_only_the_user_shell_and_keeps_the_partial_result() {
    let mut ui = ui();
    testing::mark_busy(&mut ui, Mode::Chat);
    enter(&mut ui, "!printf partial; sleep 30");
    tokio::time::timeout(Duration::from_secs(4), async {
        while !ui
            .shells()
            .any(|(n, s)| n == "you" && s.recent() == "partial")
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    ui.bash_command("/timeout", "you 60");
    assert!(ui.shells().next().unwrap().1.remaining().as_secs() > 30);
    let frame = render(&mut ui, 80, 6);
    assert!(
        frame.contains("you") && frame.contains("partial"),
        "{frame}"
    );
    ui.key(KeyEvent::new(K::Esc, Mod::NONE));
    finish(&mut ui).await;
    let results = std::mem::take(&mut ui.staged).resolve().await;
    assert!(results[0].contains("stopped by user") && results[0].ends_with("partial"));
    assert!(ui.busy());
    ui.cancel();
}

#[test]
fn a_space_escapes_the_prefix_and_empty_commands_keep_the_draft() {
    let mut ui = ui();
    enter(&mut ui, "!!   ");
    assert!(ui.user_shell.is_none() && !ui.edit.is_empty());
    ui.edit = editor(" !literal");
    assert_eq!(
        ui.key(KeyEvent::new(K::Enter, Mod::NONE)).as_deref(),
        Some(" !literal")
    );
}

#[tokio::test]
async fn a_new_shell_draft_always_shows_where_its_output_will_go() -> Result<()> {
    for (prefix, visibility) in [("!", "share with next message"), ("!!", "private")] {
        let (_root, mut ui, _model) = testing::project()?;
        ui.settings.workspace.set_shell_sandbox(false);
        ui.hint = "Copied".into();
        let command = format!("{prefix}printf sample # {}", "x".repeat(2000));
        ui.paste_text(&command);
        let frame = render(&mut ui, 80, 6);
        assert!(frame.contains(&format!("host · {visibility}")), "{frame}");
        testing::key(&mut ui, K::Enter, Mod::NONE);
        finish(&mut ui).await;
        assert_eq!(ui.staged.len(), usize::from(prefix == "!"));
        assert!(
            ui.pending
                .iter()
                .any(|s| s.to_string().contains(visibility))
        );
        assert!(ui.pending.iter().any(|s| s.to_string() == "sample"));
    }
    Ok(())
}

#[tokio::test]
async fn agent_shell_reports_observed_paths_before_the_turn_finishes_and_after_interruption()
-> Result<()> {
    let (_temp, mut ui, mut model) = testing::project()?;
    ui.settings.access = Access::All;
    ui.settings.workspace.set_shell_sandbox(false);
    let root = ui.settings.workspace.root();
    std::fs::write(root.join("existing"), "already dirty")?;
    std::fs::write(root.join("gone"), "previous contents")?;
    std::fs::write(root.join(".gitignore"), "*.tmp\n")?;
    ui.submit("generate and check");
    let script = "printf 'new contents' >existing; rm gone; mkdir src; printf body >src/generated; touch scratch.tmp; exit 4";
    model
        .next(&mut ui)
        .await
        .call("bash", serde_json::json!({"command":script}));
    let check = model.next(&mut ui).await;
    assert!(check.results[0].error);
    assert!(!check.results[0].content.contains("concurrent edits"));
    ui.tick().await;
    let visible = testing::shown(&ui);
    let saved = ui.journal.as_ref().unwrap().load("latest")?;
    let actions = &saved.turns[0].actions;
    assert_eq!(actions.len(), 1);
    assert!(actions[0].contains("exit 4"), "{actions:?}");
    for line in [&visible, &actions[0]] {
        for part in [
            "Modified existing",
            "Deleted gone",
            "Added src/generated",
            "concurrent edits",
        ] {
            assert!(line.contains(part), "missing {part:?} in {line}");
        }
        assert!(!line.contains("Added scratch.tmp") && !line.contains("previous contents"));
    }
    ui.cancel();
    let restored = ui.journal.as_ref().unwrap().load("latest")?;
    assert_eq!(restored.turns[0].actions, *actions);
    Ok(())
}

#[tokio::test]
async fn shell_recap_is_visible_without_a_journal_and_excludes_user_commands() -> Result<()> {
    let (_temp, mut ui, mut model) = testing::project()?;
    ui.journal = None;
    ui.settings.access = Access::All;
    ui.settings.workspace.set_shell_sandbox(false);
    enter(&mut ui, "!!touch private");
    finish(&mut ui).await;
    ui.submit("write one file");
    model
        .next(&mut ui)
        .await
        .call("bash", serde_json::json!({"command":"touch public"}));
    let check = model.next(&mut ui).await;
    assert!(!check.results[0].error);
    check.answer("done");
    model.finish(&mut ui, "done").await;
    let visible = testing::shown(&ui);
    assert!(visible.contains("Added public"), "{visible}");
    assert!(!visible.contains("Added private"));
    Ok(())
}
