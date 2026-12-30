use super::*;

struct Recommend;
#[async_trait::async_trait]
impl Model for Recommend {
    async fn complete(&self, r: Request<'_>) -> Result<Reply> {
        let review = r.tools.iter().any(|t| t.name == "recommend");
        if !review {
            assert!(r.system.contains("review") && r.system.contains("follow-up"));
            assert!(r.system.split_whitespace().count() <= 125);
        }
        let acted = r
            .messages
            .iter()
            .any(|m| matches!(m,Message::User(s) if s.contains("add coverage")));
        Ok(match (review, acted) {
            (false, false) => say("implemented"),
            (true, false) => call(
                "recommend",
                json!({"action":"add coverage","reason":"untested behavior"}),
            ),
            (false, true) => say("tested"),
            (true, true) => call("stop", json!({"status":"complete","reason":"verified"})),
        })
    }
}
#[tokio::test]
async fn persistent_reviews_executes_and_stops() {
    let d = tempfile::tempdir().unwrap();
    let mut a = agent(&d);
    a.model = Arc::new(Recommend);
    let mut s = Session::default();
    let out = a.run(&mut s, "implement", Mode::Persistent).await.unwrap();
    assert!(out.contains("tested") && out.contains("verified"));
    assert_eq!(s.messages.len(), 4);
}

#[tokio::test]
async fn pending_chat_skips_persistent_review_without_cutting_off_tool_work() -> Result<()> {
    struct Writer;
    #[async_trait::async_trait]
    impl Model for Writer {
        async fn complete(&self, r: Request<'_>) -> Result<Reply> {
            assert_eq!(r.agent, "lead", "a pending turn should skip review");
            Ok(match r.messages.last().unwrap() {
                Message::User(_) => call("write", json!({"path":"result","content":"written"})),
                Message::Results(results) if !results[0].error => say("work finished"),
                _ => panic!("unexpected exchange"),
            })
        }
    }
    let d = tempfile::tempdir()?;
    let mut a = agent(&d);
    a.access = Access::Write;
    a.model = Arc::new(Writer);
    let (_queued, signal) = tokio::sync::watch::channel(true);
    a.yield_to_queue(signal);
    let mut s = Session::default();
    let answer = a.run(&mut s, "implement", Mode::Persistent).await?;
    assert_eq!(answer, "work finished");
    assert_eq!(std::fs::read_to_string(d.path().join("result"))?, "written");
    assert_eq!(s.messages.len(), 4);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn tab_during_review_preserves_the_answer_and_suppresses_automatic_work() -> Result<()> {
    struct QueuedDuringReview {
        signal: tokio::sync::watch::Sender<bool>,
        stalled: bool,
    }
    #[async_trait::async_trait]
    impl Model for QueuedDuringReview {
        async fn complete(&self, r: Request<'_>) -> Result<Reply> {
            if r.agent == "review" {
                self.signal.send_replace(true);
                if self.stalled {
                    return std::future::pending().await;
                }
            }
            Recommend.complete(r).await
        }
    }
    for stalled in [true, false] {
        let d = tempfile::tempdir()?;
        let mut a = agent(&d);
        let (signal, queued) = tokio::sync::watch::channel(false);
        a.yield_to_queue(queued);
        a.model = Arc::new(QueuedDuringReview { signal, stalled });
        let mut s = Session::default();
        let answer = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            a.run(&mut s, "implement", Mode::Persistent),
        )
        .await??;
        assert_eq!(answer, "implemented");
        assert_eq!(s.messages.len(), 2);
        assert!(matches!(&s.messages[1], Message::Assistant(r) if r.text == answer));
    }
    Ok(())
}

struct ReviewRetry {
    reviews: std::sync::atomic::AtomicUsize,
    truncate: bool,
}
#[async_trait::async_trait]
impl Model for ReviewRetry {
    async fn complete(&self, r: Request<'_>) -> Result<Reply> {
        if r.agent == "review" {
            let n = self
                .reviews
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            assert_eq!(
                r.tools.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(),
                ["recommend", "stop"]
            );
            if n == 0 {
                if self.truncate {
                    return Err(http::OutputLimit(2048).into());
                }
                return Ok(call(
                    "write",
                    json!({"path":"reviewer-must-not-write","content":"oops"}),
                ));
            }
            assert!(r.system.contains("Bash unavailable"));
            return Ok(if n == 1 {
                call(
                    "recommend",
                    json!({"action":"write the result","reason":"the file is still missing"}),
                )
            } else {
                call("stop", json!({"status":"complete","reason":"result saved"}))
            });
        }
        assert!(!r.tools.iter().any(|tool| tool.name == "bash"));
        Ok(match r.messages.last().unwrap() {
            Message::Results(_) => say("saved"),
            Message::User(text) if text.contains("Automatic follow-up") => {
                call("write", json!({"path":"result","content":"finished"}))
            }
            _ => say("diagnosis"),
        })
    }
}
#[tokio::test]
async fn persistent_retries_only_the_review_then_executes_its_recommendation_once() {
    for truncate in [false, true] {
        let d = tempfile::tempdir().unwrap();
        let mut a = agent(&d);
        a.model = Arc::new(ReviewRetry {
            reviews: Default::default(),
            truncate,
        });
        a.access = Access::Write;
        let mut s = Session::default();
        let out = a
            .run(&mut s, "save the result", Mode::Persistent)
            .await
            .unwrap();
        assert!(out.contains("complete") && out.contains("result saved"));
        assert!(!d.path().join("reviewer-must-not-write").exists());
        assert_eq!(
            std::fs::read_to_string(d.path().join("result")).unwrap(),
            "finished"
        );
        assert_eq!(
            s.messages
                .iter()
                .filter(|m| matches!(m, Message::Results(_)))
                .count(),
            1
        );
    }
}
struct Repeat;
#[async_trait::async_trait]
impl Model for Repeat {
    async fn complete(&self, r: Request<'_>) -> Result<Reply> {
        if r.agent == "review" {
            Ok(call(
                "recommend",
                json!({"action":"check output","reason":"verification"}),
            ))
        } else {
            Ok(say("checked"))
        }
    }
}
#[tokio::test]
async fn persistent_does_not_repeat_the_same_action() {
    let d = tempfile::tempdir().unwrap();
    let mut a = agent(&d);
    a.model = Arc::new(Repeat);
    a.max_steps = 3;
    let output = a
        .run(&mut Session::default(), "verify", Mode::Persistent)
        .await
        .unwrap();
    assert!(output.contains("repeated recommendation"));
}
#[tokio::test]
async fn persistent_keeps_the_answer_and_identifies_unstarted_work_at_the_step_limit() {
    let d = tempfile::tempdir().unwrap();
    let mut a = agent(&d);
    a.model = Arc::new(Repeat);
    for budget in [2, 1] {
        a.max_steps = budget;
        let mut session = Session::default();
        let out = a
            .run(&mut session, "verify", Mode::Persistent)
            .await
            .unwrap();
        assert!(
            out.contains("checked") && out.contains("step limit") && out.contains("check output"),
            "{out}"
        );
        assert_eq!(session.messages.len(), 2);
        assert!(
            matches!(session.messages.last(),Some(Message::Assistant(r)) if r.text == out),
            "a resumed conversation must include the recommendation"
        );
    }
}

#[tokio::test]
async fn persistent_uses_its_last_step_to_report_instead_of_starting_another_tool() {
    struct Budget;
    #[async_trait::async_trait]
    impl Model for Budget {
        async fn complete(&self, r: Request<'_>) -> Result<Reply> {
            if r.agent == "review" {
                return Ok(call(
                    "recommend",
                    json!({"action":"run the test","reason":"not verified"}),
                ));
            }
            if r.messages.len() == 1 {
                return Ok(call("write", json!({"path":"one","content":"ready"})));
            }
            if r.tools.is_empty() {
                return Ok(say("Wrote one. Tests still pending."));
            }
            Ok(call(
                "update_plan",
                json!({"plan":[{"step":"test","status":"in_progress"}]}),
            ))
        }
    }
    let d = tempfile::tempdir().unwrap();
    let mut a = agent(&d);
    a.max_steps = 2;
    a.access = Access::Write;
    a.model = Arc::new(Budget);
    let mut session = Session::default();
    let out = a
        .run(&mut session, "build", Mode::Persistent)
        .await
        .unwrap();
    assert!(
        out.contains("Wrote one") && out.contains("Next recommendation: run the test"),
        "{out}"
    );
    assert!(session.todos.is_empty());
    assert_eq!(
        std::fs::read_to_string(d.path().join("one")).unwrap(),
        "ready"
    );
}

#[tokio::test]
async fn review_outcome_is_saved_on_the_existing_answer_and_reasoning_stays_with_the_lead()
-> Result<()> {
    struct Verdict(Value);
    #[async_trait::async_trait]
    impl Model for Verdict {
        async fn complete(&self, r: Request<'_>) -> Result<Reply> {
            if r.agent == "review" {
                assert!(
                    r.messages
                        .iter()
                        .any(|m| matches!(m,Message::Assistant(reply)
                    if reply.text == "findings" && reply.reasoning.is_empty()))
                );
                return Ok(call("stop", self.0.clone()));
            }
            assert_eq!(r.messages.len(), 1, "lead work was replayed");
            Ok(Reply {
                reasoning: "lead only".into(),
                ..say("findings")
            })
        }
    }
    let dir = tempfile::tempdir()?;
    let mut a = agent(&dir);
    for (decision, status) in [
        (
            json!({"status":"blocked","reason":"  permission required  "}),
            Some("blocked: permission required"),
        ),
        (json!({"status":"probably","reason":"maybe"}), None),
        (json!({"status":"complete","reason":"  "}), None),
    ] {
        a.model = Arc::new(Verdict(decision));
        let mut session = Session::default();
        let result = a.run(&mut session, "check", Mode::Persistent).await;
        let answer = if let Some(status) = status {
            let answer = result?;
            assert_eq!(answer, format!("findings\n{status}"));
            answer
        } else {
            let error = result.unwrap_err();
            let partial = error
                .downcast_ref::<PartialAnswer>()
                .expect("partial answer");
            assert_eq!(
                partial.answer,
                "findings\n[unreviewed · persistent review failed]"
            );
            partial.answer.clone()
        };
        assert!(
            matches!(&session.messages[..], [_, Message::Assistant(reply)]
            if reply.text == answer && reply.reasoning == "lead only")
        );
    }
    Ok(())
}
