use super::*;
use crate::ui::testing::{render, ui};
use crate::ui::*;

#[tokio::test]
async fn up_and_reverse_search_recall_goal_as_a_command_and_send_just_its_argument() -> Result<()> {
    let (_root, mut ui, mut model) = testing::project()?;
    std::fs::write(ui.settings.workspace.root().join("build.log"), "verified")?;
    ui.submit("/goal check the build");
    let request = model.next(&mut ui).await;
    assert_eq!(request.users, ["check the build"]);
    request.call("read", serde_json::json!({"path":"build.log"}));
    model.next(&mut ui).await.call(
        "finish_goal",
        serde_json::json!({
            "status":"complete", "summary":"done", "evidence":"verified"
        }),
    );
    model.finish(&mut ui, "complete: done\nverified").await;
    ui.submit("check the build");
    model.complete(&mut ui, "plain answer").await;

    for source in ["live", "restart", "workspace"] {
        match source {
            "restart" => {
                ui.submit("/restart");
            }
            "workspace" => {
                ui.clear();
                ui.history = History::default();
                ui.history_loaded = false;
            }
            _ => (),
        }
        ui.edit = editor("unfinished");
        testing::key(&mut ui, K::Up, Mod::NONE);
        assert_eq!(ui.edit.lines(), ["check the build"], "{source}");
        testing::key(&mut ui, K::Up, Mod::NONE);
        assert_eq!(ui.edit.lines(), ["/goal check the build"], "{source}");
        testing::key(&mut ui, K::Down, Mod::NONE);
        testing::key(&mut ui, K::Down, Mod::NONE);
        assert_eq!(ui.edit.lines(), ["unfinished"]);
        testing::key(&mut ui, K::Char('r'), Mod::CONTROL);
        for c in "/goal".chars() {
            testing::key(&mut ui, K::Char(c), Mod::NONE);
        }
        testing::key(&mut ui, K::Enter, Mod::NONE);
        assert_eq!(ui.edit.lines(), ["/goal check the build"], "{source}");
    }
    let recalled = ui.key(KeyEvent::new(K::Enter, Mod::NONE)).unwrap();
    ui.submit(&recalled);
    assert_eq!(ui.mode(), Mode::Goal);
    let retried = model.next(&mut ui).await;
    assert_eq!(retried.users, ["check the build"]);
    assert!(retried.tools.iter().any(|t| t == "finish_goal"));
    ui.cancel();
    Ok(())
}

#[tokio::test]
async fn history_keeps_mode_commands_visible_when_their_arguments_are_folded() {
    for cmd in ["/goal", "/swarm", "/plan", "/persistent", "/chat"] {
        let mut ui = testing::ui_with_model();
        let argument = format!("!!literal [pasted 1 lines #1] {}", "λ".repeat(800));
        let folded = ui.pastes.fold(argument.clone());
        ui.submit(&format!("{cmd} {folded}"));
        ui.cancel();
        testing::key(&mut ui, K::Up, Mod::NONE);
        let draft = ui.edit.lines().join("\n");
        assert!(draft.starts_with(&format!("{cmd} ")), "{draft}");
        assert!(draft.len() < 80);
        assert_eq!(ui.pastes.expand(&draft), format!("{cmd} {argument}"));
    }
}

#[test]
fn control_a_e_move_to_logical_line_edges_while_wrapped() {
    let mut ui = ui();
    let second = "λ雪 hello world ".repeat(6);
    ui.edit = editor(&format!("first\n{second}"));
    render(&mut ui, 32, 6);
    ui.key(KeyEvent::new(K::Char('a'), Mod::CONTROL));
    assert_eq!((ui.edit.cursor().0, ui.edit.cursor().1), (1, 0));
    ui.key(KeyEvent::new(K::Char('f'), Mod::CONTROL));
    assert_eq!(ui.edit.cursor().1, 1);
    ui.key(KeyEvent::new(K::Char('e'), Mod::CONTROL));
    assert_eq!(
        (ui.edit.cursor().0, ui.edit.cursor().1),
        (1, second.chars().count())
    );
    ui.key(KeyEvent::new(K::Char('b'), Mod::CONTROL));
    assert_eq!(ui.edit.cursor().1, second.chars().count() - 1);
}
#[test]
fn control_a_e_edit_a_live_command_at_both_ends() {
    let mut ui = ui();
    ui.commands.set_live("post ping");
    for (c, m) in [
        ('a', Mod::CONTROL),
        ('/', Mod::NONE),
        ('e', Mod::CONTROL),
        ('!', Mod::NONE),
    ] {
        ui.key(KeyEvent::new(K::Char(c), m));
    }
    assert_eq!(ui.commands.live(), "/post ping!");
}

#[test]
fn up_down_and_reverse_search() {
    let mut h = History::default();
    h.push("read file");
    h.push("test");
    h.push("read more");
    assert_eq!(h.recall(true, "draft".into()), "read more");
    assert_eq!(h.recall(true, "read more".into()), "test");
    assert_eq!(h.recall(false, "test".into()), "read more");
    assert_eq!(h.recall(false, "read more".into()), "draft");
    assert_eq!(h.search("READ"), ["read more", "read file"]);
}

#[test]
fn older_prompts_are_deduplicated_and_never_displace_the_draft() {
    let mut h = History::default();
    h.push("recent");
    h.older(vec![
        ("recent".into(), None),
        ("prior".into(), None),
        ("prior".into(), None),
        ("old".into(), None),
    ]);
    assert_eq!(h.search(""), ["recent", "prior", "old"]);
    assert_eq!(h.recall(true, "unfinished".into()), "recent");
    assert_eq!(h.recall(false, "".into()), "unfinished");
}

const NEWLINES: [(K, Mod); 4] = [
    (K::Enter, Mod::ALT),
    (K::Char('j'), Mod::CONTROL),
    (K::Enter, Mod::SHIFT),
    (K::Enter, Mod::CONTROL),
];

#[test]
fn newline_shortcuts_edit_the_focused_multiline_field_without_submitting() {
    for (code, modifiers) in NEWLINES {
        let mut u = ui();
        u.edit = editor("/go");
        testing::key(&mut u, code, modifiers);
        assert_eq!(u.edit.lines(), ["/go", ""], "{modifiers:?}");
        u.edit = editor("");
        u.offer_plan();
        testing::key(&mut u, code, modifiers);
        assert_eq!(u.answer.lines(), ["", ""], "{modifiers:?}");
        assert!(u.plan == plan::PlanPrompt::Focused(plan::Decision::Revise));
        testing::key(&mut u, K::Esc, Mod::NONE);

        let (prompt, mut reply) = Prompt::question("Why?".into(), vec![], None);
        u.request_input(prompt);
        u.paste_text("first");
        testing::key(&mut u, code, modifiers);
        assert!(
            u.panel == Panel::Question,
            "{modifiers:?} submitted the question"
        );
        u.paste_text("second");
        testing::key(&mut u, K::Enter, Mod::NONE);
        assert_eq!(reply.try_recv().unwrap().as_deref(), Some("first\nsecond"));
    }
}

#[tokio::test]
async fn newline_shortcuts_cannot_approve_an_action_or_execute_a_live_command() {
    for (code, modifiers) in NEWLINES {
        let mut u = testing::ui_with_model();
        testing::mark_busy(&mut u, Mode::Chat);
        let mut permission = testing::approval(&mut u, "lead", "Write?");
        testing::key(&mut u, K::Down, Mod::NONE);
        testing::key(&mut u, code, modifiers);
        assert!(
            u.approving() && permission.try_recv().is_err(),
            "{modifiers:?}"
        );
        u.commands.set_live("/yolo");
        testing::key(&mut u, code, modifiers);
        assert_eq!(u.commands.live.lines(), ["/yolo"]);
        assert_eq!(u.settings.access, Access::Ask);
        testing::key(&mut u, K::Esc, Mod::NONE);
        testing::key(&mut u, K::Esc, Mod::NONE);
        assert!(!permission.try_recv().unwrap());
        u.cancel();
    }
}

#[tokio::test]
async fn each_interrupt_stops_only_one_target_and_a_held_key_cannot_discard_the_draft() -> Result<()>
{
    use crate::ui::event::KeyEventKind;
    for (code, modifiers) in [(K::Char('c'), Mod::CONTROL), (K::Esc, Mod::NONE)] {
        let (_root, mut ui, _model) = testing::project()?;
        testing::mark_busy(&mut ui, Mode::Chat);
        ui.edit = editor("!touch should-never-run");
        testing::key(&mut ui, K::Enter, Mod::NONE);
        ui.edit = editor("draft to keep");
        let repeat = KeyEvent {
            kind: KeyEventKind::Repeat,
            ..KeyEvent::new(code, modifiers)
        };
        testing::key(&mut ui, code, modifiers);
        let results = std::mem::take(&mut ui.staged).resolve().await;
        assert!(results[0].contains("stopped by user"));
        ui.tick().await;
        assert!(ui.user_shell.is_none() && ui.busy());
        assert!(
            !ui.settings
                .workspace
                .root()
                .join("should-never-run")
                .exists()
        );
        ui.key(repeat);
        assert!(ui.busy(), "repeated {code:?} cancelled the agent");
        testing::key(&mut ui, code, modifiers);
        assert!(!ui.busy());
        ui.key(repeat);
        assert_eq!(ui.edit.lines(), ["draft to keep"]);
        ui.open(Panel::Agents);
        testing::key(&mut ui, code, modifiers);
        assert!(ui.panel == Panel::None);
        assert_eq!(ui.edit.lines(), ["draft to keep"]);
        testing::key(&mut ui, code, modifiers);
        assert!(ui.edit.is_empty());
        testing::key(&mut ui, K::Char('y'), Mod::CONTROL);
        assert_eq!(ui.edit.lines(), ["draft to keep"]);
    }
    Ok(())
}

#[test]
fn deleting_the_end_of_a_recalled_prompt_can_be_undone_and_the_original_draft_restored() {
    let mut u = ui();
    u.history.remember("fix parser", Some(Mode::Goal));
    u.edit = editor("my notes");
    testing::key(&mut u, K::Up, Mod::NONE);
    for _ in 0.."parser".len() {
        testing::key(&mut u, K::Left, Mod::NONE);
    }
    testing::key(&mut u, K::Char('k'), Mod::CONTROL);
    assert_eq!(u.edit.lines(), ["/goal fix "]);
    testing::key(&mut u, K::Char('y'), Mod::CONTROL);
    assert_eq!(u.edit.lines(), ["/goal fix parser"]);
    testing::key(&mut u, K::Down, Mod::NONE);
    assert_eq!(u.edit.lines(), ["my notes"]);
}

#[tokio::test]
async fn pasting_a_long_goal_keeps_the_command_visible_before_and_after_submission() -> Result<()> {
    let (_root, mut ui, mut model) = testing::project()?;
    let task = "verify the full build and test report\n".repeat(80);
    let command = format!("/goal {task}");
    ui.input(event::Event::Paste(command.clone()));
    assert!(!ui.busy());
    assert!(
        ui.edit.lines()[0].starts_with("/goal [pasted "),
        "{:?}",
        ui.edit.lines()
    );
    let draft = ui.key(KeyEvent::new(K::Enter, Mod::NONE)).unwrap();
    ui.submit(&draft);
    let request = model.next(&mut ui).await;
    assert_eq!(request.users, [task]);
    assert!(request.tools.iter().any(|tool| tool == "finish_goal"));
    ui.cancel();
    testing::key(&mut ui, K::Up, Mod::NONE);
    let restored = ui.edit.lines().join("\n");
    assert!(restored.starts_with("/goal [pasted "));
    assert_eq!(ui.pastes.expand(&restored), command);
    Ok(())
}

#[tokio::test]
async fn folded_examples_are_literal_only_at_the_escaped_prefix() -> Result<()> {
    for prefix in [r"\/goal ", r"\!!", r"\\!", r"\/plan "] {
        let (_root, mut ui, mut model) = testing::project()?;
        let text = format!("{prefix}{}", "an example ".repeat(110));
        ui.paste_text(&text);
        let draft = ui.key(KeyEvent::new(K::Enter, Mod::NONE)).unwrap();
        ui.submit(&draft);
        let request = model.next(&mut ui).await;
        assert_eq!(ui.mode(), Mode::Chat);
        assert_eq!(request.users, [text[1..].to_owned()], "{prefix}");
        ui.cancel();
    }
    Ok(())
}

#[test]
fn folding_a_mode_inside_an_argument_or_an_access_command_never_dispatches_it() {
    let body = "λ".repeat(paste::THRESHOLD);
    for (start, added) in [
        ("example ", "/goal "),
        ("example ", r"\/goal "),
        ("", "/yolo "),
    ] {
        let mut ui = ui();
        ui.edit = editor(start);
        ui.paste_text(&format!("{added}{body}"));
        let draft = ui.edit.lines().join("\n");
        assert!(draft.starts_with(&format!("{start}[pasted ")), "{draft}");
        assert_eq!(ui.pastes.expand(&draft), format!("{start}{added}{body}"));
    }
}
