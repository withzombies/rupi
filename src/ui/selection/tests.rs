use super::*;
use crate::ui::testing::{copied, key, render, ui};

#[test]
fn reading_the_previous_answer_keeps_a_pending_approval_and_its_return_position() {
    let mut u = ui();
    u.submit("/answer");
    assert!(u.panel == Panel::None && u.hint.contains("No answer"));
    u.last_answer = "Opening\n".to_owned() + &"body\n".repeat(50) + "Evidence";
    key(&mut u, K::Char('r'), Mod::ALT);
    assert!(render(&mut u, 40, 9).contains("Opening"));
    key(&mut u, K::End, Mod::NONE);
    assert!(render(&mut u, 40, 9).contains("Evidence"));
    let mut approval = testing::approval(&mut u, "lead", "Run checks?");
    assert!(u.approving());
    key(&mut u, K::Char('g'), Mod::CONTROL);
    key(&mut u, K::Char('r'), Mod::ALT);
    assert!(u.panel == Panel::None && u.hint.contains("question"));
    assert!(approval.try_recv().is_err());
    key(&mut u, K::Char('g'), Mod::CONTROL);
    key(&mut u, K::Esc, Mod::NONE);
    assert!(!approval.try_recv().unwrap());
    assert!(render(&mut u, 40, 9).contains("Evidence"));
    key(&mut u, K::Char('r'), Mod::ALT);
    assert!(u.panel == Panel::None);
}

#[test]
fn last_answer_reader_starts_at_the_top_and_pages_across_a_single_long_line() {
    let mut u = ui();
    u.note("unrelated tool output", MUTED);
    let answer = format!(
        "BEGIN {} END-雪",
        (0..90)
            .map(|n| format!("[{n:02}] evidence "))
            .collect::<String>()
    );
    u.last_answer = answer.clone();
    u.submit("/answer");
    let mut screen = render(&mut u, 32, 8);
    assert!(
        screen.contains("Last answer") && screen.contains("BEGIN"),
        "{screen}"
    );
    assert!(!screen.contains("unrelated") && !screen.contains("END-雪"));
    // A subsequent completion should not move or replace the open answer.
    u.last_answer = "new result".into();
    for _ in 0..40 {
        if screen.contains("END-雪") {
            break;
        }
        key(&mut u, K::PageDown, Mod::NONE);
        screen.push_str(&render(&mut u, 32, 8));
    }
    for n in 0..90 {
        assert!(screen.contains(&format!("[{n:02}]")), "skipped result {n}");
    }
    assert!(screen.contains("END-雪"));
    key(&mut u, K::Home, Mod::NONE);
    assert!(render(&mut u, 78, 12).contains("BEGIN"));
    key(&mut u, K::End, Mod::NONE);
    assert!(render(&mut u, 78, 12).contains("END-雪"));
    key(&mut u, K::Char('c'), Mod::NONE);
    assert_eq!(copied(&mut u), answer);
    key(&mut u, K::Esc, Mod::NONE);
    assert!(u.panel == Panel::None);
}

#[tokio::test]
async fn a_blocked_task_shows_the_next_direction_in_chat_and_the_lead_view() -> Result<()> {
    let (_root, mut ui, mut model) = testing::project()?;
    ui.submit("/persistent improve and stop after verification");
    model.next(&mut ui).await.call("ls", serde_json::json!({}));
    model.next(&mut ui).await.call(
        "update_plan",
        serde_json::json!({
            "plan":[{"step":"Verify Linux","status":"pending"}]
        }),
    );
    model.next(&mut ui).await.call(
        "finish_persistent",
        serde_json::json!({
            "status":"blocked","summary":"Cannot run Linux tests",
            "evidence":"No VM","alternatives":"No remote runner"
        }),
    );
    let next = model.next(&mut ui).await;
    assert!(!next.results[0].error);
    assert!(ui.last_answer.is_empty());
    next.call(
        "update_plan",
        serde_json::json!({"plan":[
            {"step":"Verify Linux","status":"pending"},
            {"step":"Test local cancellation","status":"in_progress"}
        ]}),
    );
    let finish = model.next(&mut ui).await;
    for view in [testing::shown(&ui), ui.agent_lines().unwrap().join("\n")] {
        assert!(
            view.contains("Looking for a missing regression case"),
            "{view}"
        );
        assert!(view.contains("Test local cancellation"), "{view}");
        assert!(!view.contains("finish_persistent  blocked"), "{view}");
    }
    finish.call(
        "finish_persistent",
        serde_json::json!({
            "status":"user_limit","limit":"stop after verification","summary":"Verified",
            "evidence":"Local check passed"
        }),
    );
    model
        .finish(
            &mut ui,
            "Verified\nUser limit reached: stop after verification\nLocal check passed",
        )
        .await;
    Ok(())
}

#[tokio::test]
async fn long_persistent_finish_is_readable_in_activity_and_after_resume() -> Result<()> {
    let (_root, mut u, mut model) = testing::project()?;
    let evidence = (0..180)
        .map(|n| format!("check-{n:03}"))
        .collect::<Vec<_>>()
        .join("\n");
    u.submit("/persistent check and stop after verification");
    model.next(&mut u).await.call("finish_persistent", serde_json::json!({
        "status":"user_limit", "limit":"stop after verification", "summary":"All done", "evidence":evidence
    }));
    let answer = format!("All done\nUser limit reached: stop after verification\n{evidence}");
    model.finish(&mut u, &answer).await;
    let shown = testing::shown(&u);
    assert_eq!(shown.matches("check-060").count(), 1);
    u.open(Panel::Agents);
    let lead = u.agent_lines().unwrap().join("\n");
    assert!(
        lead.contains("check-060") && !lead.contains("lines omitted"),
        "{lead}"
    );
    assert!(shown.contains("/answer"));
    u.edit = editor("unsent draft");
    key(&mut u, K::Char('r'), Mod::ALT);
    assert!(render(&mut u, 38, 10).contains("All done"));
    key(&mut u, K::Char('q'), Mod::NONE);
    assert!(u.panel == Panel::Agents);
    assert_eq!(u.edit.lines(), ["unsent draft"]);
    let saved = u.journal.as_ref().unwrap().load("latest")?;
    u.pending.clear();
    u.restore(saved, "");
    assert!(testing::shown(&u).contains("/answer"));
    u.submit("/answer");
    assert!(render(&mut u, 40, 9).contains("All done"));
    key(&mut u, K::End, Mod::NONE);
    assert!(render(&mut u, 40, 9).contains("check-179"));
    key(&mut u, K::Char('x'), Mod::CONTROL);
    assert_eq!(copied(&mut u), answer);
    Ok(())
}

#[test]
fn copy_mode_freezes_logical_lines_and_supports_unicode_ranges() {
    let mut u = ui();
    u.scrollback.push(&[
        Line::from("First"),
        Line::from("λ雪 with a very long wrapped line of text"),
    ]);
    u.select_output();
    assert!(render(&mut u, 28, 9).contains("Copy text"));
    u.scrollback.push(&[Line::from("later update")]);
    for c in ['0', 'v', 'l', 'l'] {
        u.select_key(KeyEvent::new(K::Char(c), Mod::NONE))
    }
    let selection = u.selection.as_mut().unwrap();
    assert_eq!(selection.text(), "λ雪");
    selection.area.select_all();
    assert_eq!(
        selection.text(),
        "First\nλ雪 with a very long wrapped line of text"
    );
    u.select_key(KeyEvent::new(K::Char('y'), Mod::NONE));
    assert_eq!(
        copied(&mut u),
        "First\nλ雪 with a very long wrapped line of text"
    );
    u.select_key(KeyEvent::new(K::Char('q'), Mod::NONE));
    assert!(u.panel == Panel::None)
}

#[test]
fn agent_view_and_copy_keep_live_and_finished_thoughts_consistent() {
    let mut u = ui();
    u.update("dev".into(), Update::text("answer\n".into(), false));
    u.update("dev".into(), Update::text("idea\npar".into(), true));
    u.update("dev".into(), Update::text("tial".into(), true));
    u.open(Panel::Agents);
    for show in [false, true] {
        u.thinking = show;
        let view = render(&mut u, 100, 16);
        let expected = if show {
            "answer\n  ┊ idea\n  ┊ partial"
        } else {
            "answer"
        };
        assert_eq!(view.contains("  ┊ idea"), show);
        assert_eq!(view.contains("partial"), show);
        assert_eq!(view.contains("  ┊ partial"), show);
        key(&mut u, K::Char('x'), Mod::CONTROL);
        assert_eq!(copied(&mut u), expected);
        key(&mut u, K::Char('c'), Mod::NONE);
        key(&mut u, K::Char('a'), Mod::NONE);
        key(&mut u, K::Char('x'), Mod::CONTROL);
        assert_eq!(copied(&mut u), expected);
        key(&mut u, K::Esc, Mod::NONE);
    }
    u.update("dev".into(), Update::Done);
    key(&mut u, K::Char('x'), Mod::CONTROL);
    assert_eq!(copied(&mut u), "answer\n  ┊ idea\n  ┊ partial");
}

#[test]
fn streaming_and_flushed_answer_lines_match_without_copying_hidden_reasoning() {
    let mut u = ui();
    u.update("lead".into(), Update::text("thinking".into(), true));
    u.select_output();
    assert!(u.panel == Panel::None);
    u.update("lead".into(), Update::text("a".into(), false));
    u.update("lead".into(), Update::text("b\n\nc".into(), false));
    u.update("lead".into(), Update::text("invisible\n".into(), true));
    u.update("lead".into(), Update::text("d".into(), false));
    assert_eq!(u.partial_answer, "ab\n\ncd");
    for finished in [false, true] {
        if finished {
            u.update("lead".into(), Update::usage(Some(9), 9))
        }
        u.select_output();
        key(&mut u, K::Char('a'), Mod::NONE);
        key(&mut u, K::Enter, Mod::NONE);
        assert_eq!(copied(&mut u), "ab\n\nc\nd");
        key(&mut u, K::Esc, Mod::NONE);
    }
}

#[test]
fn selection_moves_between_words_pages_and_unicode_characters_and_can_be_cancelled() {
    let mut u = ui();
    u.note(
        "alpha beta\none\ntwo\nthree\nfour\nfive\nsix\nseven\neight\nnine\nλ雪 end",
        MINT,
    );
    u.select_output();
    let mut check = |keys: &[K], want: &str| {
        for &code in keys {
            key(&mut u, code, Mod::NONE)
        }
        key(&mut u, K::Char('y'), Mod::NONE);
        assert_eq!(copied(&mut u), want);
    };
    check(&[K::PageUp], "two");
    check(&[K::Up], "one");
    check(&[K::Down, K::PageDown], "λ雪 end");
    check(&[K::Char('g'), K::Char('w'), K::Char('v'), K::End], "beta");
    check(
        &[K::Char('v'), K::Char('b'), K::Home, K::Char('G')],
        "λ雪 end",
    );
    check(&[K::End, K::Left, K::Right], "λ雪 end");
    key(&mut u, K::Home, Mod::NONE);
    key(&mut u, K::Right, Mod::SHIFT);
    key(&mut u, K::Right, Mod::SHIFT);
    key(&mut u, K::Enter, Mod::NONE);
    assert_eq!(copied(&mut u), "λ雪");
    key(&mut u, K::Esc, Mod::NONE);
    assert!(u.selection.is_none());
}

#[test]
fn scrollback_retains_whole_recent_lines_under_both_limits() {
    let mut log = Scrollback::default();
    log.push(
        &(0..5002)
            .map(|i| Line::from(i.to_string()))
            .collect::<Vec<_>>(),
    );
    assert_eq!(log.lines.len(), 5000);
    assert_eq!(log.lines.front().unwrap(), "2");
    let large = "λ".repeat(524_289);
    log.push(&[Line::from(large.clone())]);
    assert_eq!(log.lines.len(), 1);
    assert_eq!(log.bytes, large.len());
    log.push(&[Line::from("new")]);
    assert_eq!(log.lines, ["new"]);
    assert_eq!(log.bytes, 3);
}
