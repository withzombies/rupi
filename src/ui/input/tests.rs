use super::*;
use crate::ui::testing::{render, ui};
use crate::ui::*;

#[tokio::test]
async fn up_and_reverse_search_recall_goal_as_a_command_and_send_just_its_argument() -> Result<()> {
    let (_root, mut ui, mut model) = testing::project()?;
    ui.submit("/goal check the build");
    let request = model.next(&mut ui).await;
    assert_eq!(request.users, ["check the build"]);
    request.call(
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

        let (prompt, mut reply) = Prompt::question("Why?".into(), vec![]);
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
