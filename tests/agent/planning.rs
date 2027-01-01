use super::*;
use std::sync::{
    Mutex,
    atomic::{AtomicUsize, Ordering},
};

#[derive(Default)]
struct Output(Mutex<String>);
impl Observer for Output {
    fn event(&self, who: &str, event: Event<'_>) {
        if who == "lead"
            && let Event::Delta(s) = event
        {
            self.0.lock().unwrap().push_str(s);
        }
    }
}

#[tokio::test]
async fn only_the_once_reviewed_plan_is_shown_and_available_for_approval() -> Result<()> {
    let root = tempfile::tempdir()?;
    std::fs::write(root.path().join("contract"), "preserve empty keys")?;
    let mut a = agent(&root);
    a.access = Access::All;
    a.max_steps = 3;
    let output = Arc::new(Output::default());
    a.observer = output.clone();
    let n = AtomicUsize::new(0);
    a.model = respond(move |r| {
        assert!(
            !r.tools
                .iter()
                .any(|t| matches!(t.name.as_str(), "edit" | "write" | "bash"))
        );
        match n.fetch_add(1, Ordering::SeqCst) {
            0 => {
                for part in [
                    "dependencies",
                    "parallel",
                    "acceptance",
                    "assumptions",
                    "each requested outcome",
                    "gaps",
                    "independently testable",
                ] {
                    assert!(r.system.contains(part), "missing {part}: {}", r.system);
                }
                Ok(call("read", json!({"path":"contract"})))
            }
            1 => {
                (r.delta)("rough draft");
                let mut draft = say("rough draft");
                draft.reasoning = "private notes".into();
                Ok(draft)
            }
            2 => {
                assert!(r.tools.is_empty() && !r.options.require_tool);
                let text = format!("{:?}", r.messages);
                for part in ["support keys", "preserve empty keys", "rough draft"] {
                    assert!(text.contains(part));
                }
                assert!(!text.contains("private notes"));
                let Some(Message::User(review)) = r.messages.last() else {
                    panic!("expected review instructions");
                };
                for part in [
                    "self-review",
                    "complete",
                    "missing",
                    "end-to-end",
                    "handoff",
                    "blocked",
                    "after unblocking",
                ] {
                    assert!(review.contains(part), "missing {part}: {review}");
                }
                (r.delta)("1. Add the empty key regression. 2. Update the parser.");
                Ok(say(
                    "1. Add the empty key regression. 2. Update the parser.",
                ))
            }
            _ => panic!("more than one self-review"),
        }
    });
    let mut s = Session::default();
    let plan = a.run(&mut s, "support keys", Mode::Plan).await?;
    assert!(plan.starts_with("1. Add the empty key regression."));
    assert_eq!(*output.0.lock().unwrap(), plan);
    let saved = format!("{:?}", s.messages);
    assert!(!saved.contains("rough draft") && !saved.contains("self-review"));
    assert_eq!(saved.matches(&plan).count(), 1);
    Ok(())
}

#[tokio::test]
async fn a_failed_or_invalid_self_review_cannot_run_tools_or_discard_the_plan() -> Result<()> {
    for failure in ["call", "error", "empty"] {
        let root = tempfile::tempdir()?;
        let mut a = agent(&root);
        a.access = Access::All;
        let n = Arc::new(AtomicUsize::new(0));
        let calls = n.clone();
        a.model = respond(move |r| {
            if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                return Ok(say("draft with verification"));
            }
            assert!(r.tools.is_empty());
            match failure {
                "call" => Ok(call("write", json!({"path":"forbidden","content":"no"}))),
                "empty" => Ok(say("  ")),
                _ => anyhow::bail!("review unavailable"),
            }
        });
        let mut s = Session::default();
        let answer = a.run(&mut s, "design", Mode::Plan).await?;
        assert_eq!(n.load(Ordering::SeqCst), 2);
        assert!(answer.contains("draft with verification") && answer.contains("unreviewed"));
        assert!(!root.path().join("forbidden").exists());
        assert!(
            matches!(s.messages.last(), Some(Message::Assistant(r)) if r.text==answer && r.calls.is_empty())
        );
    }
    Ok(())
}

#[tokio::test]
async fn plan_review_respects_both_limits() -> Result<()> {
    for (steps, requests) in [(1, None), (8, Some(1))] {
        let root = tempfile::tempdir()?;
        let mut a = agent(&root);
        a.max_steps = steps;
        a.max_requests = requests;
        let n = AtomicUsize::new(0);
        a.model = respond(move |_| {
            assert_eq!(n.fetch_add(1, Ordering::SeqCst), 0);
            Ok(say("budgeted plan"))
        });
        let output = Arc::new(Output::default());
        a.observer = output.clone();
        assert_eq!(
            a.run(&mut Session::default(), "design", Mode::Plan).await?,
            "budgeted plan"
        );
        assert_eq!(*output.0.lock().unwrap(), "budgeted plan");
    }
    Ok(())
}
#[tokio::test]
async fn final_review_does_not_accept_input_it_cannot_process() -> Result<()> {
    for (steps, requests) in [(2, None), (8, Some(2))] {
        let root = tempfile::tempdir()?;
        let mut a = agent(&root);
        a.max_steps = steps;
        a.max_requests = requests;
        let inbox = LeadInbox::default();
        let input = inbox.sender();
        a.model = respond(move |r| {
            if r.tools.is_empty() {
                assert!(input.send("late amendment").is_err());
                return Ok(say("verified plan"));
            }
            Ok(say("draft"))
        });
        let answer = a
            .run_with_inbox(
                &mut Session::default(),
                "design",
                vec![],
                Mode::Plan,
                std::future::ready(vec![]),
                inbox,
            )
            .await?;
        assert_eq!(answer, "verified plan");
    }
    Ok(())
}

#[tokio::test]
async fn a_correction_during_self_review_replaces_the_pending_proposal() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut a = agent(&root);
    let inbox = LeadInbox::default();
    let input = inbox.sender();
    let n = AtomicUsize::new(0);
    a.model = respond(move |r| match n.fetch_add(1, Ordering::SeqCst) {
        0 => Ok(say("replace the parser")),
        1 => {
            assert!(r.tools.is_empty());
            input.send("keep the existing parser")?;
            Ok(say("stale proposal"))
        }
        2 => {
            let text = format!("{:?}", r.messages);
            assert!(text.contains("keep the existing parser"));
            assert!(!text.contains("stale proposal") && !text.contains("replace the parser"));
            Ok(say("test the existing parser"))
        }
        3 => {
            assert!(r.tools.is_empty());
            Ok(say("Add boundary tests to the existing parser."))
        }
        _ => panic!("review loop"),
    });
    let output = Arc::new(Output::default());
    a.observer = output.clone();
    let mut session = Session::default();
    let result = a
        .run_with_inbox(
            &mut session,
            "improve parsing",
            vec![],
            Mode::Plan,
            std::future::ready(vec![]),
            inbox,
        )
        .await?;
    assert_eq!(result, "Add boundary tests to the existing parser.");
    assert_eq!(*output.0.lock().unwrap(), result);
    assert!(!format!("{:?}", session.messages).contains("stale proposal"));
    Ok(())
}
