//! Reproduce an early stop after useful work, with two independent blockers.
use super::*;

fn blocked() -> Reply {
    call(
        "finish_persistent",
        json!({
            "status":"blocked",
            "summary":"All local tests passed.",
            "evidence":"Linux tooling is unavailable. A shutdown policy needs a decision.",
            "alternatives":"The host has no Linux VM. Detaching threads is unsafe."
        }),
    )
}

fn checklist() -> Reply {
    let mut plan = (1..=8)
        .map(|n| json!({"step":format!("Fix {n}"), "status":"completed"}))
        .collect::<Vec<_>>();
    plan.extend([
        json!({"step":"Verify on Linux", "status":"pending"}),
        json!({"step":"Choose shutdown policy", "status":"pending"}),
    ]);
    call("update_plan", json!({"plan":plan}))
}

fn results<'a>(r: &Request<'a>) -> Vec<&'a ToolResult> {
    r.messages
        .iter()
        .filter_map(|m| match m {
            Message::Results(rs) => rs.first(),
            _ => None,
        })
        .collect()
}

fn user_limit() -> Reply {
    call(
        "finish_persistent",
        json!({
            "status":"user_limit","limit":"stop after verification",
            "summary":"Verification done","evidence":"Reviewed the result"
        }),
    )
}

#[tokio::test]
async fn a_persistent_swarm_keeps_choosing_independent_tasks_and_uses_worker_edits() -> Result<()> {
    // At two requests per assignment the same idle worker crosses the
    // default 48-step allowance during this open-ended turn.
    const ROUNDS: usize = 26;
    let root = tempfile::tempdir()?;
    let mut a = agent(&root);
    a.workers = 1;
    a.access = Access::Write;
    a.model = respond(|r| {
        let steps = results(&r);
        if r.agent == "dev" {
            return Ok(
                if matches!(r.messages.last(), Some(Message::User(s)) if s.starts_with("Improve")) {
                    let n = steps.len();
                    call(
                        "write",
                        json!({"path":format!("case-{n}"), "content":n.to_string()}),
                    )
                } else {
                    say("fixed")
                },
            );
        }
        let launches = steps.iter().filter(|s| s.name == "subagent").count();
        let reports = format!("{:?}", r.messages).matches("Report: fixed").count();
        if let Some(last) = steps.last() {
            assert!(!last.error, "after {reports} reports: {last:?}");
        }
        assert!(steps.len() <= ROUNDS * 5, "lead stopped making progress");
        if launches == 0 || steps.last().is_some_and(|r| r.name == "finish_persistent") {
            assert!(r.tools.iter().any(|t| t.name == "subagent"));
            if launches > 0 {
                let next = steps.last().unwrap();
                assert!(
                    !next.error && next.content.contains("idle workers"),
                    "{next:?}"
                );
                assert!(
                    next.content.contains("one owner")
                        && next.content.contains("run the test")
                        && next.content.contains("review-only"),
                    "{next:?}"
                );
                assert!(r.tools.iter().any(|t| t.name == "edit"));
            }
            return Ok(call(
                "subagent",
                json!({"tasks":[{
                    "name":"dev", "task":format!("Improve case {launches}")
                }]}),
            ));
        }
        Ok(if reports < launches {
            call("board", json!({"wait":5}))
        } else if reports == ROUNDS {
            user_limit()
        } else {
            blocked()
        })
    });
    let mut s = Session::default();
    let result = a
        .run(
            &mut s,
            "improve and stop after verification",
            Mode::PersistentSwarm,
        )
        .await?;
    assert!(result.starts_with("Verification done"), "{result}");
    assert_eq!(std::fs::read_dir(root.path())?.count(), ROUNDS);
    assert_eq!(
        s.posts
            .iter()
            .filter(|p| p.message == "Report: fixed")
            .count(),
        ROUNDS
    );
    Ok(())
}

#[tokio::test]
async fn a_read_only_swarm_suggests_investigations_without_delegating_edits() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut a = agent(&root);
    a.workers = 1;
    a.access = Access::Read;
    a.max_steps = 14;
    a.model = respond(|r| {
        if r.agent != "lead" {
            return Ok(say("Linux unavailable"));
        }
        let steps = results(&r);
        if steps.is_empty() {
            return Ok(call(
                "subagent",
                json!({"tasks":[{"name":"host","task":"check"}]}),
            ));
        }
        if !format!("{:?}", r.messages).contains("Report: Linux unavailable") {
            return Ok(call("board", json!({"wait":5})));
        }
        let last = steps.last().unwrap();
        Ok(match last.name.as_str() {
            "finish_persistent" => {
                assert!(last.content.contains("read-only"), "{last:?}");
                assert!(
                    !last.content.contains("implement") && !last.content.contains("edit"),
                    "{last:?}"
                );
                assert!(!r.tools.iter().any(|t| t.name == "write"));
                user_limit()
            }
            "update_plan" => blocked(),
            _ => checklist(),
        })
    });
    let answer = a
        .run(
            &mut Session::default(),
            "review only and stop after verification",
            Mode::PersistentSwarm,
        )
        .await?;
    assert!(answer.starts_with("Verification done"), "{answer}");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn the_idle_reminder_respects_a_newly_selected_swarm_task() -> Result<()> {
    let root = tempfile::tempdir()?;
    for selected in [true, false] {
        let mut a = agent(&root);
        a.workers = 1;
        a.access = Access::Write;
        a.max_steps = 24;
        a.model = respond(move |r| {
            if r.agent != "lead" {
                return Ok(say("checked"));
            }
            let steps = results(&r);
            if steps.is_empty() {
                return Ok(call(
                    "subagent",
                    json!({"tasks":[{"name":"dev","task":"check"}]}),
                ));
            }
            if !format!("{:?}", r.messages).contains("Report: checked") {
                return Ok(call("board", json!({"wait":5})));
            }
            assert!(!steps.last().unwrap().error);
            let plans = steps.iter().filter(|s| s.name == "update_plan").count();
            let regroup = r.tools.iter().any(|t| t.name == "continue_solo");
            Ok(match plans {
                0 if steps.last().unwrap().name != "ls" => call("ls", json!({})),
                0 => checklist(),
                1 if !regroup => say("Local checks passed."),
                1 if !selected => checklist(),
                1 => {
                    let mut plan = checklist();
                    plan.calls[0].args["plan"]
                        .as_array_mut()
                        .unwrap()
                        .push(json!({"step":"Exercise startup timeout", "status":"in_progress"}));
                    plan
                }
                _ => {
                    assert!(regroup && r.tools.iter().any(|t| t.name == "subagent"));
                    let reminder = r
                        .messages
                        .iter()
                        .rev()
                        .take_while(|m| !matches!(m, Message::Results(_)))
                        .find_map(|m| match m {
                            Message::User(t) if t.starts_with("[Persistent follow-up]") => Some(t),
                            _ => None,
                        })
                        .expect("plan, report, plan must still trigger the third idle reminder");
                    assert_eq!(
                        reminder.contains("Choose a different"),
                        !selected,
                        "{reminder}"
                    );
                    assert_eq!(reminder.contains("in_progress"), selected, "{reminder}");
                    user_limit()
                }
            })
        });
        let answer = a
            .run(
                &mut Session::default(),
                "improve and stop after verification",
                Mode::PersistentSwarm,
            )
            .await?;
        assert!(answer.starts_with("Verification done"), "{answer}");
    }
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn open_checklist_triggers_distinct_next_tasks_before_a_genuine_blocker() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut a = agent(&root);
    a.max_steps = 20;
    a.access = Access::Write;
    a.model = respond(|r| {
        let steps = results(&r);
        assert!(steps.len() < 10, "no progress must eventually allow a stop");
        Ok(match steps.len() {
            0 => call("ls", json!({})),
            1 => checklist(),
            n if n % 2 == 0 => blocked(),
            _ => {
                let reply = steps.last().unwrap();
                assert_eq!(reply.name, "finish_persistent");
                assert!(!reply.error, "a follow-up isn't a failed check");
                assert!(
                    reply.content.contains("Verify on Linux")
                        && reply.content.contains("Choose shutdown policy"),
                    "{reply:?}"
                );
                assert!(
                    reply.content.contains("review-only")
                        && reply.content.contains("update_plan")
                        && reply.content.contains("completed")
                        && reply.content.contains("in_progress")
                        && reply.content.contains("pending"),
                    "{reply:?}"
                );
                assert!(!reply.content.contains("web_search"));
                assert!(!reply.content.contains("one owner"));
                call("ls", json!({}))
            }
        })
    });
    let mut session = Session::default();
    let answer = a
        .run(&mut session, "Improve this project", Mode::Persistent)
        .await?;
    assert!(answer.contains("Linux tooling is unavailable"), "{answer}");
    assert_eq!(
        session
            .todos
            .iter()
            .filter(|t| t.status == Status::Pending)
            .count(),
        2
    );
    let suggestions: Vec<_> = session
        .messages
        .iter()
        .filter_map(|m| match m {
            Message::Results(rs)
                if rs[0].name == "finish_persistent" && rs[0].content != answer =>
            {
                Some(&rs[0].content)
            }
            _ => None,
        })
        .collect();
    assert_eq!(suggestions.len(), 3);
    assert!(suggestions.iter().any(|s| s.contains("regression")));
    assert!(suggestions.iter().any(|s| s.contains("usability")));
    assert!(suggestions.iter().any(|s| s.contains("reliability")));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_single_source_read_is_enough_to_reconsider_even_without_a_plan() -> Result<()> {
    let root = tempfile::tempdir()?;
    std::fs::write(root.path().join("library.rs"), "fn price() {}")?;
    let mut a = agent(&root);
    a.access = Access::Write;
    a.max_steps = 8;
    a.model = respond(|r| {
        let steps = results(&r);
        Ok(match steps.len() {
            0 => call("read", json!({"path":"library.rs"})),
            1 => blocked(),
            _ => {
                let prompt = &steps[1].content;
                assert!(prompt.contains("regression"), "{prompt}");
                user_limit()
            }
        })
    });
    let answer = a
        .run(
            &mut Session::default(),
            "improve and stop after verification",
            Mode::Persistent,
        )
        .await?;
    assert!(answer.starts_with("Verification done"), "{answer}");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn rewriting_the_same_files_and_replanning_does_not_renew_the_search() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut a = agent(&root);
    a.access = Access::Write;
    a.max_steps = 28;
    a.model = respond(|r| {
        let steps = results(&r);
        Ok(match steps.len() % 4 {
            0 => call("write", json!({"path":"first", "content":"unchanged"})),
            1 => call("write", json!({"path":"second", "content":"unchanged"})),
            2 => checklist(),
            _ => blocked(),
        })
    });
    let mut s = Session::default();
    let answer = a
        .run(&mut s, "Improve the project", Mode::Persistent)
        .await?;
    assert!(answer.contains("Linux tooling is unavailable"), "{answer}");
    assert_eq!(
        s.messages
            .iter()
            .filter(|m| matches!(m, Message::Results(rs)
            if rs[0].name == "finish_persistent"))
            .count(),
        4,
        "one pass in each direction, then accept the blocker"
    );
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn meaningful_changes_renew_the_search_for_work_through_an_entire_night() -> Result<()> {
    // Simulate an hour of work per improvement without sleeping or burning a model call.
    struct Hourly(Arc<dyn Model>);
    #[async_trait::async_trait]
    impl Model for Hourly {
        async fn complete(&self, request: Request<'_>) -> Result<Reply> {
            let reply = self.0.complete(request).await?;
            if reply.calls[0].name == "write" {
                tokio::time::advance(std::time::Duration::from_secs(3600)).await;
            }
            Ok(reply)
        }
    }
    let root = tempfile::tempdir()?;
    let mut a = agent(&root);
    a.access = Access::Write;
    a.max_steps = 40;
    a.model = respond(|r| {
        let steps = results(&r);
        let changes = steps
            .iter()
            .filter(|s| s.name == "write" && !s.error)
            .count();
        Ok(match steps.last().map(|s| s.name.as_str()) {
            Some("write") if changes == 12 => call(
                "finish_persistent",
                json!({
                    "status":"user_limit","limit":"stop after twelve improvements",
                    "summary":"twelve verified","evidence":"saved each change"
                }),
            ),
            Some("write") => blocked(),
            _ => call(
                "write",
                json!({"path":"behavior.txt","content":changes.to_string()}),
            ),
        })
    });
    a.model = Arc::new(Hourly(a.model));
    let start = tokio::time::Instant::now();
    let mut session = Session::default();
    let answer = a
        .run(
            &mut session,
            "Improve this project and stop after twelve improvements",
            Mode::Persistent,
        )
        .await?;
    assert!(answer.contains("twelve verified"), "{answer}");
    assert_eq!(
        std::fs::read_to_string(root.path().join("behavior.txt"))?,
        "11"
    );
    assert!(start.elapsed().as_secs() >= 8 * 3600);
    Ok(())
}
