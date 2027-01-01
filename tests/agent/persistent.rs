//! Persistent work stays with the original lead across reports, waits and steering.
use super::*;
use std::time::Duration;

#[tokio::test(start_paused = true)]
async fn cannot_stop_on_success_or_an_invented_limit_and_stays_active_past_48_steps() -> Result<()>
{
    let d = tempfile::tempdir()?;
    let mut a = agent(&d);
    a.model = respond(|r| {
        assert_eq!(r.agent, "lead");
        assert!(r.tools.iter().any(|t| t.name == "finish_persistent"));
        let n = r
            .messages
            .iter()
            .filter(|m| matches!(m, Message::Results(_)))
            .count();
        if (1..=5).contains(&n) {
            assert!(
                matches!(r.messages.iter().rev().find(|m| matches!(m, Message::Results(_))),Some(Message::Results(rs)) if rs[0].error)
            );
        }
        Ok(match n {
            0 => call(
                "finish_persistent",
                json!({"status":"complete","summary":"Done","evidence":"Tests passed"}),
            ),
            1 => call(
                "finish_persistent",
                json!({"status":"user_limit","limit":"stop after one task","summary":"Done","evidence":"Tests passed"}),
            ),
            2 => call(
                "finish_persistent",
                json!({"status":"blocked","summary":"Done","evidence":"Tests passed"}),
            ),
            3 => call(
                "finish_persistent",
                json!({"status":"user_limit","limit":"stop","summary":"Done","evidence":"Found the word stop"}),
            ),
            4 => call(
                "finish_persistent",
                json!({"status":"blocked","summary":"No work","evidence":"No files found","alternatives":"Nothing to check"}),
            ),
            5..=48 => call("current_time", json!({})),
            49 => call("ls", json!({"path":"."})),
            50 => call(
                "finish_persistent",
                json!({"status":"blocked","summary":"Missing project","evidence":"Workspace empty","alternatives":"No files, task details or research question. Need a project path."}),
            ),
            _ => panic!("the lead must stop at an evidenced blocker"),
        })
    });
    let mut session = Session::default();
    let result = a
        .run(
            &mut session,
            "improve this project nonstop",
            Mode::Persistent,
        )
        .await?;
    assert!(
        result.contains("Workspace empty") && result.contains("project path"),
        "{result}"
    );
    assert!(session.messages.len() > 100);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn repeated_unchanged_tool_results_back_off_without_giving_up() -> Result<()> {
    let d = tempfile::tempdir()?;
    let mut a = agent(&d);
    a.max_steps = 8;
    a.model = respond(|r| {
        if r.tools.is_empty() {
            assert!(
                r.messages
                    .iter()
                    .any(|m| matches!(m, Message::User(s) if s.contains("repeating")))
            );
            return Ok(say("at limit"));
        }
        Ok(call("ls", json!({"path":"."})))
    });
    let start = tokio::time::Instant::now();
    let result = a
        .run(&mut Session::default(), "work", Mode::Persistent)
        .await?;
    assert_eq!(result, "at limit");
    assert!(start.elapsed() >= Duration::from_secs(1));
    Ok(())
}

#[tokio::test]
async fn obeys_a_stopping_condition_from_the_request() -> Result<()> {
    let d = tempfile::tempdir()?;
    let mut a = agent(&d);
    a.model = respond(|r| {
        assert_eq!(r.messages.len(), 1);
        Ok(call(
            "finish_persistent",
            json!({"status":"user_limit","limit":"stop at 3 PM","summary":"Checked","evidence":"It is 3 PM"}),
        ))
    });
    let result = a
        .run(
            &mut Session::default(),
            "monitor and stop at 3 PM",
            Mode::Persistent,
        )
        .await?;
    assert!(result.contains("3 PM"));
    Ok(())
}

#[tokio::test]
async fn persistent_swarm_keeps_the_board_and_only_the_lead_continues() -> Result<()> {
    let d = tempfile::tempdir()?;
    let mut a = agent(&d);
    a.workers = 1;
    a.max_steps = 4;
    a.model = respond(|r| {
        let has = |name| r.tools.iter().any(|t| t.name == name);
        if r.agent == "dev" {
            assert!(has("board") && !has("finish_persistent") && !has("sleep"));
            return Ok(say("inspection done"));
        }
        assert_eq!(r.agent, "lead");
        if has("subagent") && r.tools.len() == 1 {
            return Ok(call(
                "subagent",
                json!({"tasks":[{"name":"dev","task":"check"}]}),
            ));
        }
        // A worker can finish before the lead's inference, or while
        // the board tool is waiting for its reply.
        let received = r.messages.iter().any(|m| match m {
            Message::User(s) => s.contains("inspection done"),
            Message::Results(rs) => rs
                .iter()
                .any(|r| r.name == "board" && r.content.contains("inspection done")),
            _ => false,
        });
        if r.tools.is_empty() {
            assert!(received);
            return Ok(say("all results verified"));
        }
        assert!(has("board") && has("sleep") && has("finish_persistent"));
        Ok(if received {
            say("initial work complete")
        } else {
            call("board", json!({"wait":5}))
        })
    });
    let mut session = Session::default();
    let result = a.run(&mut session, "test", Mode::PersistentSwarm).await?;
    assert_eq!(result, "all results verified");
    assert!(session.posts.iter().any(|p| p.from == "dev"));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn persistent_swarm_full_waits_return_control_while_instant_polls_back_off() -> Result<()> {
    struct Staggered(u64);
    #[async_trait::async_trait]
    impl Model for Staggered {
        async fn complete(&self, r: Request<'_>) -> Result<Reply> {
            match r.agent {
                "parser" => return std::future::pending().await,
                "cli" => return Ok(say("cli-ready")),
                "lead" if r.messages.len() == 1 => {
                    return Ok(call(
                        "subagent",
                        json!({"tasks":[
                            {"name":"parser","task":"check parser"},
                            {"name":"cli","task":"check CLI"}
                        ]}),
                    ));
                }
                _ => (),
            }
            if !format!("{:?}", r.messages).contains("Report: cli-ready") {
                return Ok(call("board", json!({"wait":120})));
            }
            assert!(
                r.system.contains("Before waiting again") && r.system.contains("idle workers"),
                "{}",
                r.system
            );
            let empty = r
                .messages
                .iter()
                .filter(|m| {
                    matches!(m, Message::Results(v)
                if v[0].name == "board" && v[0].content.contains("No new posts"))
                })
                .count();
            if empty < 2 {
                return Ok(call("board", json!({"wait":self.0})));
            }
            let tool = r.tools.iter().find(|t| t.name == "subagent").unwrap();
            assert_eq!(tool.schema["properties"]["tasks"]["maxItems"], 2);
            let history = format!("{:?}", r.messages);
            assert!(history.contains("Worker slots available: 1"));
            assert!(history.contains("assign unowned work"));
            assert!(!history.contains("unowned code"));
            Ok(call(
                "finish_persistent",
                json!({
                    "status":"user_limit","limit":"stop after two empty checks",
                    "summary":"Checked twice.","evidence":"No new posts."
                }),
            ))
        }
    }

    for (wait, elapsed) in [(120, 240), (0, 120)] {
        let d = tempfile::tempdir()?;
        let mut a = agent(&d);
        a.workers = 2;
        a.max_steps = 9;
        a.model = Arc::new(Staggered(wait));
        let start = tokio::time::Instant::now();
        let response = a
            .run(
                &mut Session::default(),
                "inspect and stop after two empty checks",
                Mode::PersistentSwarm,
            )
            .await?;
        assert!(response.contains("Checked twice."));
        assert_eq!(start.elapsed().as_secs(), elapsed, "wait={wait}");
    }
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn temporary_assignment_tools_cannot_end_a_persistent_swarm_as_blocked() -> Result<()> {
    for access in [Access::Read, Access::Write] {
        let d = tempfile::tempdir()?;
        let mut a = agent(&d);
        a.workers = 1;
        a.max_steps = 14;
        a.access = access;
        a.model = respond(move |r| {
            let has = |name| r.tools.iter().any(|t| t.name == name);
            if r.agent == "dev" {
                return Ok(say("initial checks passed"));
            }
            if r.tools.len() == 1 && has("subagent") {
                return Ok(call(
                    "subagent",
                    json!({"tasks":[{"name":"dev","task":"inspect"}]}),
                ));
            }
            let last = r
                .messages
                .iter()
                .rev()
                .find_map(|m| match m {
                    Message::Results(rs) => rs.first(),
                    _ => None,
                })
                .unwrap();
            if has("continue_solo") {
                assert!(!has("read"));
                let finish = r
                    .tools
                    .iter()
                    .find(|t| t.name == "finish_persistent")
                    .unwrap();
                assert_eq!(
                    finish.schema["properties"]["status"]["enum"],
                    json!(["user_limit"])
                );
                assert!(r.system.contains("continue_solo") && r.system.contains("blocker"));
                assert_eq!(r.system.contains("unblocked"), access == Access::Write);
                if last.name != "read" {
                    // Replay a stale call from before reassignment.
                    return Ok(call("read", json!({"path":"missing"})));
                }
                assert!(
                    last.error
                        && last.content.contains("subagent")
                        && last.content.contains("continue_solo")
                        && last.content.contains("finish_persistent")
                        && last.content.contains("user_limit"),
                    "{last:?}"
                );
                return Ok(call(
                    "finish_persistent",
                    json!({
                        "status":"blocked", "summary":"Finished tests", "evidence":"Inspection tools unavailable",
                        "alternatives":"Cannot inspect the project in this mode."
                    }),
                ));
            }
            assert!(has("read") && !has("bash"));
            assert_eq!(has("write"), access == Access::Write);
            Ok(match last.name.as_str() {
                "finish_persistent" => {
                    assert!(has("subagent"));
                    assert!(
                        last.error && last.content.contains("assignment"),
                        "{last:?}"
                    );
                    call("ls", json!({"path":"."}))
                }
                "ls" => {
                    assert!(!last.error);
                    call(
                        "finish_persistent",
                        json!({
                            "status":"blocked", "summary":"Need source files", "evidence":"Project is empty",
                            "alternatives":"Worker checked too. Need the existing project to continue."
                        }),
                    )
                }
                _ if format!("{:?}", r.messages).contains("Report: initial checks passed") => {
                    say("Checked.")
                }
                _ => call("board", json!({"wait":5})),
            })
        });
        let mut session = Session::default();
        let answer = a
            .run(
                &mut session,
                "check the existing project",
                Mode::PersistentSwarm,
            )
            .await?;
        assert!(answer.contains("Project is empty"), "{answer}");
        assert_eq!(session.posts.len(), 1);
    }
    Ok(())
}

#[tokio::test]
async fn persistent_swarm_can_post_and_update_the_plan_without_leaving_reassignment() -> Result<()>
{
    let d = tempfile::tempdir()?;
    let mut a = agent(&d);
    a.workers = 1;
    a.max_steps = 10;
    a.access = Access::Read;
    a.model = respond(|r| {
        let has = |name| r.tools.iter().any(|t| t.name == name);
        assert!(!has("write"));
        if r.agent == "dev" {
            return Ok(say("inspection done"));
        }
        let coordinated: Vec<_> = r
            .messages
            .iter()
            .filter_map(|m| match m {
                Message::Results(rs) if matches!(rs[0].name.as_str(), "post" | "update_plan") => {
                    assert!(!rs[0].error, "{:?}", rs[0]);
                    Some(rs[0].name.as_str())
                }
                _ => None,
            })
            .collect();
        if !coordinated.is_empty() {
            assert!(has("continue_solo"), "coordination restarted solo work");
        }
        if has("continue_solo") {
            assert!(!r.system.contains("Before waiting again"));
            assert!(r.options.require_tool && has("subagent") && has("finish_persistent"));
            let (before_assignment, _) = r.system.split_once("subagent").unwrap();
            assert!(
                before_assignment.contains("user_limit")
                    && before_assignment.contains("finish_persistent"),
                "check the user's stopping point before assigning extra work: {}",
                r.system
            );
            assert!(has("post") && has("update_plan"));
            assert!(!has("read") && !has("board"));
            assert!(
                r.system.contains("inspect and report (read-only)"),
                "{}",
                r.system
            );
            assert!(r.messages.iter().any(
                |m| matches!(m, Message::User(s) if s.contains("Idle: [dev]")
                        && s.contains("finish_persistent") && s.contains("user_limit"))
            ));
            match coordinated.as_slice() {
                [] => return Ok(call("post", json!({"message":"Inspection verified."}))),
                ["post"] => {
                    return Ok(call(
                        "update_plan",
                        json!({"plan":[{"step":"Inspect","status":"completed"}]}),
                    ));
                }
                ["post", "update_plan"] => (),
                _ => panic!("unexpected coordination calls {coordinated:?}"),
            }
            return Ok(call(
                "finish_persistent",
                json!({
                    "status":"user_limit", "limit":"stop after inspection", "summary":"Inspected.",
                    "evidence":"The inspection is complete."
                }),
            ));
        }
        if r.tools.len() == 1 && has("subagent") {
            return Ok(call(
                "subagent",
                json!({"tasks":[{"name":"dev","task":"inspect"}]}),
            ));
        }
        assert!(has("board"));
        let reported = r.messages.iter().any(|m| match m {
            Message::User(s) => s.contains("inspection done"),
            Message::Results(rs) => rs.iter().any(|r| r.content.contains("inspection done")),
            _ => false,
        });
        Ok(if reported {
            say("Inspected.")
        } else {
            call("board", json!({"wait":5}))
        })
    });
    let mut session = Session::default();
    let answer = a
        .run(
            &mut session,
            "audit and stop after inspection",
            Mode::PersistentSwarm,
        )
        .await?;
    assert!(answer.contains("User limit reached: stop after inspection"));
    assert_eq!(session.posts.iter().filter(|p| p.from == "dev").count(), 1);
    assert!(
        session
            .posts
            .iter()
            .any(|p| p.from == "lead" && p.message == "Inspection verified.")
    );
    assert_eq!(session.todos.len(), 1);
    assert_eq!(session.todos[0].step, "Inspect");
    Ok(())
}

#[tokio::test]
async fn failed_requests_preserve_completed_work_and_reject_unadvertised_tools() -> Result<()> {
    for (limit, invalid) in [(2, true), (2, false), (usize::MAX, false)] {
        let d = tempfile::tempdir()?;
        let mut a = agent(&d);
        a.max_steps = limit;
        a.access = Access::Write;
        a.model = respond(move |r| {
            if r.messages.len() == 1 {
                return Ok(call(
                    "write",
                    json!({"path":"done.txt","content":"verified"}),
                ));
            }
            if !invalid {
                anyhow::bail!("provider offline");
            }
            assert!(r.tools.is_empty());
            Ok(call(
                "write",
                json!({"path":"unexpected.txt","content":"wrong"}),
            ))
        });
        let mut session = Session::default();
        let error = a
            .run(&mut session, "work", Mode::Persistent)
            .await
            .unwrap_err();
        assert!(d.path().join("done.txt").exists());
        assert!(!d.path().join("unexpected.txt").exists());
        let partial = error
            .downcast_ref::<PartialAnswer>()
            .expect("keep a handoff");
        assert!(partial.answer.contains("done.txt"), "{}", partial.answer);
        assert!(
            matches!(session.messages.last(), Some(Message::Assistant(r)) if r.text == partial.answer)
        );
        assert!(!format!("{:?}", session.messages).contains("unexpected.txt"));
        a.model = respond(|r| {
            let writes = r
                .messages
                .iter()
                .filter(|m| matches!(m, Message::Results(rs) if rs[0].name == "write"));
            assert_eq!(writes.count(), 1);
            Ok(say("resumed"))
        });
        assert_eq!(
            a.run(&mut session, "what was done?", Mode::Chat).await?,
            "resumed"
        );
    }
    Ok(())
}

#[tokio::test]
async fn a_progress_report_triggers_improvements_in_the_same_conversation() -> Result<()> {
    let d = tempfile::tempdir()?;
    let mut a = agent(&d);
    a.max_steps = 5;
    a.access = Access::Write;
    a.model = respond(|r| {
        assert_eq!(r.agent, "lead", "there is no decision-only review");
        if r.tools.is_empty() {
            assert!(r.system.contains("unfinished"));
            assert!(
                !matches!(r.messages.last(), Some(Message::User(s)) if s.contains("execute a concrete improvement")),
                "a report-only step cannot act on a new request"
            );
            return Ok(say("Verified two changes. More checks remain."));
        }
        assert!(r.system.contains("persistent") && r.system.contains("tests"));
        assert!(r.tools.iter().any(|t| t.name == "sleep"));
        let results = r
            .messages
            .iter()
            .filter(|m| matches!(m, Message::Results(_)))
            .count();
        Ok(match r.messages.last().unwrap() {
            Message::User(s) if results == 0 => {
                assert_eq!(s, "improve this project");
                call("write", json!({"path":"feature","content":"implemented"}))
            }
            Message::User(s) => {
                assert!(s.contains("Persistent") && s.contains("improve"), "{s}");
                assert!(
                    r.messages
                        .iter()
                        .any(|m| matches!(m, Message::Assistant(r) if r.text == "Implemented."))
                );
                call("write", json!({"path":"regression","content":"new test"}))
            }
            Message::Results(v) => {
                assert!(!v[0].error);
                say(if results == 1 {
                    "Implemented."
                } else {
                    "Tested."
                })
            }
            _ => unreachable!(),
        })
    });
    let mut session = Session::default();
    let answer = a
        .run(&mut session, "improve this project", Mode::Persistent)
        .await?;
    assert_eq!(answer, "Verified two changes. More checks remain.");
    assert!(d.path().join("feature").exists() && d.path().join("regression").exists());
    Ok(())
}

#[derive(Default)]
struct Input(std::sync::Mutex<Option<LeadInput>>);
impl Observer for Input {
    fn lead_input(&self, input: LeadInput) {
        *self.0.lock().unwrap() = Some(input);
    }
}

#[tokio::test(start_paused = true)]
async fn async_decision_allows_independent_work_and_wakes_the_lead_once() -> Result<()> {
    struct Delayed(bool);
    #[async_trait::async_trait]
    impl Observer for Delayed {
        fn can_ask(&self) -> bool {
            true
        }
        async fn ask(&self, _: &str, _: &str, _: &[String]) -> Option<String> {
            tokio::time::sleep(Duration::from_secs(if self.0 { 90 } else { 5 })).await;
            Some("Manual".into())
        }
    }
    for timeout in [false, true] {
        let d = tempfile::tempdir()?;
        let mut a = agent(&d);
        let start = tokio::time::Instant::now();
        a.access = Access::Write;
        a.max_steps = 4;
        a.observer = Arc::new(Delayed(timeout));
        let first = std::sync::OnceLock::new();
        a.model = respond(move |r| {
            let count = r
                .messages
                .iter()
                .filter(|m| matches!(m, Message::Results(_)))
                .count();
            Ok(match count {
                0 => {
                    first.set(prefix::prefix(&r)).unwrap();
                    assert!(r.tools.iter().any(|t| t.name == "ask_user_async"));
                    call(
                        "ask_user_async",
                        json!({"question":"Which?","options":["Manual","Default"],"recommended":2}),
                    )
                }
                1 => {
                    assert_eq!(start.elapsed().as_secs(), 0);
                    assert_eq!(first.get().unwrap(), &prefix::prefix(&r));
                    call("write", json!({"path":"independent","content":"ready"}))
                }
                2 => {
                    assert!(start.elapsed().as_secs() < 5);
                    call("sleep", json!({"duration_ms":120000,"next":"Check answer"}))
                }
                3 => {
                    let answers = r
                        .messages
                        .iter()
                        .filter_map(|m| match m {
                            Message::User(s) if s.contains("Which?") => Some(s),
                            _ => None,
                        })
                        .collect::<Vec<_>>();
                    assert_eq!(answers.len(), 1, "{answers:?}");
                    assert!(
                        answers[0].contains(if timeout { "Default" } else { "Manual" }),
                        "{answers:?}"
                    );
                    assert_eq!(answers[0].contains("automatic"), timeout);
                    say("received")
                }
                _ => panic!(),
            })
        });
        let report = a
            .run(&mut Session::default(), "continue", Mode::Persistent)
            .await?;
        assert_eq!(report, "received");
        assert!(d.path().join("independent").exists());
        assert_eq!(start.elapsed().as_secs(), if timeout { 60 } else { 5 });
    }
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn pending_questions_keep_the_work_prefix_but_cannot_open_duplicate_prompts() -> Result<()> {
    #[derive(Default)]
    struct Delayed(std::sync::Mutex<Vec<String>>);
    #[async_trait::async_trait]
    impl Observer for Delayed {
        fn can_ask(&self) -> bool {
            true
        }
        async fn ask(&self, _: &str, question: &str, _: &[String]) -> Option<String> {
            self.0.lock().unwrap().push(question.to_owned());
            tokio::time::sleep(Duration::from_secs(5)).await;
            Some("Local".into())
        }
    }
    let root = tempfile::tempdir()?;
    let mut a = agent(&root);
    let observer = Arc::new(Delayed::default());
    a.observer = observer.clone();
    a.max_steps = 6;
    let work = std::sync::OnceLock::new();
    a.model = respond(move |r| {
        let results = r
            .messages
            .iter()
            .filter_map(|m| match m {
                Message::Results(rs) => Some(rs),
                _ => None,
            })
            .collect::<Vec<_>>();
        if results.len() < 5 {
            let prefix = prefix::prefix(&r);
            assert_eq!(work.get_or_init(|| prefix.clone()), &prefix);
        }
        let args = |q| json!({"question":q,"options":["Local","Remote"],"recommended":1});
        let wait = || call("sleep", json!({"duration_ms":120000,"next":"Check answer"}));
        let answers = r
            .messages
            .iter()
            .filter(|m| matches!(m, Message::User(s) if s.starts_with("[Question response]")))
            .count();
        Ok(match results.len() {
            0 => calls([
                ("ask_user_async", args("First?")),
                ("ask_user", args("Duplicate?")),
            ]),
            1 => {
                assert!(!results[0][0].error && results[0][1].error);
                calls([
                    ("ask_user", args("Retry?")),
                    ("ask_user_async", args("Retry async?")),
                ])
            }
            2 => {
                assert!(
                    results[1]
                        .iter()
                        .all(|v| v.error && v.content.contains("already pending"))
                );
                assert_eq!(answers, 0);
                wait()
            }
            3 => {
                assert_eq!(answers, 1);
                call("ask_user_async", args("Second?"))
            }
            4 => {
                assert!(!results[3][0].error);
                wait()
            }
            5 => {
                assert_eq!(answers, 2);
                assert!(r.tools.is_empty());
                say("done")
            }
            _ => unreachable!(),
        })
    });
    a.run(&mut Session::default(), "work", Mode::Persistent)
        .await?;
    assert_eq!(*observer.0.lock().unwrap(), ["First?", "Second?"]);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_queued_question_does_not_poll_the_model_before_it_reaches_the_user() -> Result<()> {
    struct Frontend;
    #[async_trait::async_trait]
    impl Observer for Frontend {
        fn can_ask(&self) -> bool {
            true
        }
        async fn ask_with_recommendation(
            &self,
            _: &str,
            _: &str,
            options: &[String],
            recommendation: Option<Recommendation>,
        ) -> Option<String> {
            // A permission prompt already has the user's attention.
            tokio::time::sleep(Duration::from_secs(45)).await;
            let rec = recommendation.unwrap();
            tokio::time::sleep(rec.timeout.unwrap()).await;
            Some(rec.automatic_answer(&options[rec.index]))
        }
    }
    let d = tempfile::tempdir()?;
    let mut a = agent(&d);
    a.max_steps = 4;
    a.observer = Arc::new(Frontend);
    let start = tokio::time::Instant::now();
    a.model = respond(move |r| {
        Ok(match r.messages.last().unwrap() {
            Message::User(s) if s == "work" => call(
                "ask_user_async",
                json!({"question":"Choose","options":["Local","Remote"],"recommended":1}),
            ),
            Message::Results(_) => say("Waiting for the choice."),
            Message::User(s) if s.contains("[Question response]") => {
                assert!(s.contains("Local") && start.elapsed() == Duration::from_secs(105));
                say("received")
            }
            Message::User(_) if r.tools.is_empty() => say("done"),
            _ => panic!("unnecessary request at {:?}", start.elapsed()),
        })
    });
    a.run(&mut Session::default(), "work", Mode::Persistent)
        .await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn workers_wake_a_resting_lead_in_both_execution_modes() -> Result<()> {
    #[derive(Default)]
    struct Team(tokio::sync::Notify);
    impl Observer for Team {
        fn phase(&self, who: &str, phase: RunPhase) {
            if matches!(phase, RunPhase::Resting(_)) {
                assert_eq!(who, "lead");
                self.0.notify_one();
            }
        }
    }
    #[async_trait::async_trait]
    impl Model for Team {
        async fn complete(&self, r: Request<'_>) -> Result<Reply> {
            if r.agent == "worker" {
                self.0.notified().await;
                return Ok(say("test run complete"));
            }
            if r.tools.is_empty() {
                let reports = r
                    .messages
                    .iter()
                    .filter(|m| matches!(m, Message::User(s) if s.contains("test run complete")));
                assert_eq!(reports.count(), 1);
                assert!(r.messages.iter().any(
                    |m| matches!(m, Message::Results(rs) if rs[0].content.contains("team update"))
                ));
                return Ok(say("verified"));
            }
            if r.messages.iter().any(|m| matches!(m, Message::Results(_))) {
                if r.tools.iter().any(|t| t.name == "board") {
                    assert!(
                        r.system.contains("independent work") && !r.system.contains("Avoid sleep")
                    );
                }
                return Ok(call("sleep", json!({"duration_ms":120000})));
            }
            Ok(call(
                "subagent",
                json!({"tasks":[{"name":"worker","task":"run tests"}]}),
            ))
        }
    }
    for mode in [Mode::Persistent, Mode::PersistentSwarm] {
        let d = tempfile::tempdir()?;
        let mut a = agent(&d);
        let team = Arc::new(Team::default());
        a.model = team.clone();
        a.observer = team;
        a.workers = 1;
        a.max_steps = 3;
        let start = tokio::time::Instant::now();
        let answer = a.run(&mut Session::default(), "check", mode).await?;
        assert_eq!(answer, "verified");
        assert!(start.elapsed() < Duration::from_secs(1));
    }
    Ok(())
}

#[tokio::test]
async fn a_background_job_can_wake_the_lead_without_polling() -> Result<()> {
    struct Release(std::path::PathBuf);
    impl Observer for Release {
        fn phase(&self, _: &str, phase: RunPhase) {
            if matches!(phase, RunPhase::Resting(_)) {
                std::fs::write(&self.0, "").unwrap();
            }
        }
    }
    let d = tempfile::tempdir()?;
    let mut a = agent(&d);
    a.access = Access::All;
    a.max_steps = 3;
    a.observer = Arc::new(Release(d.path().join("release")));
    a.model = respond(|r| {
        if r.messages.len() == 1 {
            return Ok(call(
                "bash",
                json!({"command":"while [ ! -f release ]; do sleep 0.02; done; printf verified","background":true,"timeout":5}),
            ));
        }
        if !r.tools.is_empty() {
            return Ok(call("sleep", json!({"duration_ms":120000})));
        }
        let notices = r.messages.iter().filter(|m| matches!(m, Message::User(s) if s.starts_with("[Background Bash result") && s.contains("verified")));
        assert_eq!(notices.count(), 1);
        assert!(r.messages.iter().any(|m| matches!(m, Message::Results(rs) if rs[0].content.contains("background job completed"))));
        Ok(say("verified"))
    });
    let mut session = Session::default();
    let result = tokio::time::timeout(
        Duration::from_secs(6),
        a.run(&mut session, "check", Mode::Persistent),
    )
    .await??;
    assert_eq!(result, "verified");
    assert_eq!(session.jobs.notifications().len(), 1);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn rest_uses_no_inference_and_wakes_on_time_or_input() -> Result<()> {
    for steer in [false, true] {
        let d = tempfile::tempdir()?;
        let mut a = agent(&d);
        let input = Arc::new(Input::default());
        a.observer = input.clone();
        a.max_steps = 2;
        a.model = respond(move |r| {
            if r.messages.len() == 1 {
                let sleep = r.tools.iter().find(|t| t.name == "sleep").unwrap();
                assert_eq!(
                    sleep.schema["properties"]["duration_ms"]["maximum"],
                    43_200_000
                );
                return Ok(call(
                    "sleep",
                    json!({"duration_ms":60000,"next":"Check the build"}),
                ));
            }
            assert!(matches!(&r.messages[1],Message::Assistant(a) if a.calls[0].name == "sleep"));
            let Message::Results(results) = &r.messages[2] else {
                panic!()
            };
            assert!(!results[0].error, "{:?}", results[0]);
            assert!(
                results[0]
                    .content
                    .contains(if steer { "input" } else { "60000" }),
                "{:?}",
                results[0]
            );
            assert_eq!(
                r.messages
                    .iter()
                    .any(|m| matches!(m,Message::User(s) if s=="new information")),
                steer
            );
            Ok(say("woke up"))
        });
        let start = tokio::time::Instant::now();
        let mut session = Session::default();
        let task = a.run(&mut session, "monitor the build", Mode::Persistent);
        let correction = async {
            if steer {
                tokio::time::sleep(Duration::from_secs(3)).await;
                input
                    .0
                    .lock()
                    .unwrap()
                    .as_ref()
                    .unwrap()
                    .send("new information")
                    .unwrap();
            }
        };
        let (result, ()) = tokio::join!(task, correction);
        assert_eq!(result?, "woke up");
        assert_eq!(start.elapsed().as_secs(), if steer { 3 } else { 60 });
    }
    Ok(())
}

#[tokio::test]
async fn continue_keeps_the_stopping_condition_of_the_resumed_objective() -> Result<()> {
    let stop = || {
        call(
            "finish_persistent",
            json!({"status":"user_limit","limit":"stop after verification","summary":"Done","evidence":"Verified"}),
        )
    };
    // A new task must not inherit the limit of the one it replaced.
    for (second, stops) in [("continue", true), ("review the docs", false)] {
        let d = tempfile::tempdir()?;
        let mut a = agent(&d);
        a.max_steps = 2;
        a.model = respond(move |r| {
            Ok(if r.tools.is_empty() {
                say("at limit")
            } else {
                stop()
            })
        });
        let mut session = Session::default();
        session.begin_task(
            Mode::Persistent,
            "fix the parser and stop after verification",
        );
        session.messages.push(Message::User(
            "fix the parser and stop after verification".into(),
        ));
        session
            .messages
            .push(Message::Assistant(say("interrupted")));
        a.run(&mut session, second, Mode::Persistent).await?;
        assert_eq!(
            session.completion == Some(Completion::UserLimit),
            stops,
            "{second}"
        );
    }
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_user_limit_first_warns_about_workers_that_are_still_active() -> Result<()> {
    struct Team;
    #[async_trait::async_trait]
    impl Model for Team {
        async fn complete(&self, r: Request<'_>) -> Result<Reply> {
            if r.agent == "dev" {
                return std::future::pending().await;
            }
            if r.messages.len() == 1 {
                return Ok(call(
                    "subagent",
                    json!({"tasks":[{"name":"dev","task":"edit the parser"}]}),
                ));
            }
            Ok(call(
                "finish_persistent",
                json!({"status":"user_limit","limit":"stop after verification","summary":"Done","evidence":"Verified"}),
            ))
        }
    }
    let d = tempfile::tempdir()?;
    let mut a = agent(&d);
    a.workers = 1;
    a.max_steps = 6;
    a.model = Arc::new(Team);
    let mut session = Session::default();
    a.run(
        &mut session,
        "fix it and stop after verification",
        Mode::PersistentSwarm,
    )
    .await?;
    // A hung worker cannot hold the user's limit hostage.
    assert_eq!(session.completion, Some(Completion::UserLimit));
    let warned: Vec<_> = session
        .messages
        .iter()
        .filter_map(|m| match m {
            Message::Results(v) if v[0].content.contains("still active") => {
                Some(v[0].content.as_str())
            }
            _ => None,
        })
        .collect();
    assert_eq!(warned.len(), 1, "{warned:?}");
    assert!(warned[0].contains("dev"), "{warned:?}");
    Ok(())
}

type Attempts = Arc<std::sync::Mutex<Vec<(usize, bool)>>>;

/// Cut off every attempt after the first tool result until `failures` is
/// spent, then stop at the user's limit. Returns the sizes and direct flags.
fn cut_off(failures: usize) -> (Arc<dyn Model>, Attempts) {
    let seen = Arc::new(std::sync::Mutex::new(vec![]));
    let log = seen.clone();
    let model = respond(move |r| {
        let mut seen = log.lock().unwrap();
        let history = format!("{:?}", r.messages);
        seen.push((history.len(), r.options.direct_retry));
        if seen.len() == 1 {
            return Ok(call("read", json!({"path":"notes.txt"})));
        }
        // The task and its stopping condition survive every restart.
        assert!(history.contains("stop after verification"));
        if seen.len() <= failures + 1 {
            return Err(http::OutputLimit(32768).into());
        }
        Ok(call(
            "finish_persistent",
            json!({"status":"user_limit","limit":"stop after verification","summary":"Checked","evidence":"Verified"}),
        ))
    });
    (model, seen)
}

#[tokio::test(start_paused = true)]
async fn repeated_cutoffs_restart_from_a_short_context_without_ending_the_run() -> Result<()> {
    let d = tempfile::tempdir()?;
    std::fs::write(d.path().join("notes.txt"), "detail\n".repeat(2000))?;
    let mut a = agent(&d);
    let (model, seen) = cut_off(5);
    a.model = model;
    let start = tokio::time::Instant::now();
    let mut session = Session::default();
    let answer = a
        .run(
            &mut session,
            "check the notes and stop after verification",
            Mode::Persistent,
        )
        .await?;
    assert!(answer.contains("User limit reached"), "{answer}");
    // Four pauses follow the ordinary retry.
    assert!(start.elapsed() >= Duration::from_secs(2 + 4 + 8 + 16));
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 7);
    let direct = seen.iter().map(|(_, direct)| *direct).collect::<Vec<_>>();
    assert_eq!(direct, [false, false, true, true, true, true, true]);
    // The first retry keeps the context. Later ones use excerpts and do not
    // grow with each failure.
    assert!(seen[2].0 > 10_000, "{seen:?}");
    for (size, _) in &seen[3..] {
        assert!(*size < 4_000, "{seen:?}");
    }
    // The saved transcript still has the complete result.
    let saved = format!("{:?}", session.messages);
    assert!(saved.len() > 10_000 && !saved.contains("interrupted"));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn repeated_cutoffs_respect_idle_and_request_limits_and_bounded_modes() -> Result<()> {
    for (mode, idle, requests, expected, attempts) in [
        (Mode::Persistent, Some(2), None, "no new evidence", 4),
        (
            Mode::Persistent,
            None,
            Some(5),
            "32768-token request limit",
            5,
        ),
        (Mode::Chat, None, None, "32768-token request limit", 3),
    ] {
        let d = tempfile::tempdir()?;
        std::fs::write(d.path().join("notes.txt"), "detail")?;
        let mut a = agent(&d);
        a.max_idle_steps = idle;
        a.max_requests = requests;
        let (model, seen) = cut_off(usize::MAX - 1);
        a.model = model;
        let error = a
            .run(
                &mut Session::default(),
                "check the notes and stop after verification",
                mode,
            )
            .await
            .unwrap_err();
        assert!(
            format!("{error:#}").contains(expected),
            "{mode:?} {error:#}"
        );
        assert_eq!(seen.lock().unwrap().len(), attempts, "{mode:?}");
    }
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_persistent_swarm_keeps_trying_to_launch_after_repeated_cutoffs() -> Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let d = tempfile::tempdir()?;
    let mut a = agent(&d);
    let lead = AtomicUsize::new(0);
    a.model = respond(move |r| {
        if r.agent != "lead" {
            return Ok(say("worker finished"));
        }
        let n = lead.fetch_add(1, Ordering::SeqCst);
        if n < 4 {
            assert_eq!(r.tools[0].name, "subagent");
            if n > 1 {
                let Some(Message::User(hint)) = r.messages.last() else {
                    panic!("missing retry instruction")
                };
                assert!(
                    hint.contains("tasks array") && hint.contains("Worker slots"),
                    "{hint}"
                );
            }
            return Err(http::OutputLimit(32768).into());
        }
        if !format!("{:?}", r.messages).contains("Started ") {
            return Ok(call(
                "subagent",
                json!({"tasks":[{"name":"api","task":"check the api"}]}),
            ));
        }
        if !format!("{:?}", r.messages).contains("worker finished") {
            return Ok(call("board", json!({"wait":30})));
        }
        Ok(call(
            "finish_persistent",
            json!({"status":"user_limit","limit":"stop after verification","summary":"Checked","evidence":"Verified"}),
        ))
    });
    let mut session = Session::default();
    let answer = a
        .run(
            &mut session,
            "check the api and stop after verification",
            Mode::PersistentSwarm,
        )
        .await?;
    assert!(answer.contains("User limit reached"), "{answer}");
    assert!(!session.posts.is_empty());
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_reasoning_loop_over_a_long_context_restarts_before_it_can_repeat() -> Result<()> {
    let limit = || anyhow::Error::from(http::OutputLimit(32768));
    let looped = || anyhow::Error::from(http::ReasoningOnly).context(http::OutputLimit(32768));
    // Only a lead stuck in reasoning over a long conversation loses context.
    for (mode, reasoning, bytes, restarts) in [
        (Mode::Persistent, true, 300_000, true),
        (Mode::Persistent, false, 300_000, false),
        (Mode::Persistent, true, 100_000, false),
        (Mode::Chat, true, 300_000, false),
    ] {
        let d = tempfile::tempdir()?;
        std::fs::write(d.path().join("notes.txt"), "detail")?;
        let mut a = agent(&d);
        let seen = Attempts::default();
        let log = seen.clone();
        a.model = respond(move |r| {
            let mut seen = log.lock().unwrap();
            let history = format!("{:?}", r.messages);
            assert!(history.contains("stop after verification"));
            seen.push((history.len(), r.options.direct_retry));
            // Loop, recover for one step, loop again, then recover and stop.
            match seen.len() {
                1 | 3 => Err(if reasoning { looped() } else { limit() }),
                2 => Ok(call("read", json!({"path":"notes.txt"}))),
                _ if mode == Mode::Chat => Ok(say("Checked")),
                _ => Ok(call(
                    "finish_persistent",
                    json!({"status":"user_limit","limit":"stop after verification","summary":"Checked","evidence":"Verified"}),
                )),
            }
        });
        let mut session = Session {
            messages: vec![
                Message::User("x".repeat(bytes)),
                Message::Assistant(say("noted")),
            ],
            ..Default::default()
        };
        let start = tokio::time::Instant::now();
        a.run(
            &mut session,
            "check the notes and stop after verification",
            mode,
        )
        .await?;
        let seen = seen.lock().unwrap();
        // Reasoning is off for each retry and back on after a usable reply.
        let direct = seen.iter().map(|(_, direct)| *direct).collect::<Vec<_>>();
        assert_eq!(direct, [false, true, false, true], "{mode:?}");
        assert!(seen[0].0 > bytes);
        for (size, _) in &seen[1..] {
            assert_eq!(*size < 4_000, restarts, "{mode:?} {reasoning} {seen:?}");
        }
        assert!(start.elapsed() < Duration::from_secs(1));
        assert!(format!("{:?}", session.messages).len() > bytes);
    }
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn persistent_work_outlives_a_model_server_outage() -> Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    for mode in [Mode::Persistent, Mode::Chat] {
        let d = tempfile::tempdir()?;
        let mut a = agent(&d);
        a.max_steps = 20;
        let attempts = Arc::new(AtomicUsize::new(0));
        let seen = attempts.clone();
        a.model = respond(move |r| {
            if r.messages.len() == 1 {
                return Ok(call("ls", json!({"path":"."})));
            }
            if seen.fetch_add(1, SeqCst) < 10 {
                return Err(http::Unavailable("provider: executor_poisoned".into()).into());
            }
            assert_eq!(r.messages.len(), 3, "a retry repeats the same conversation");
            Ok(call(
                "finish_persistent",
                json!({"status":"user_limit","limit":"stop after one check","summary":"Checked","evidence":"Listed"}),
            ))
        });
        let start = tokio::time::Instant::now();
        let result = a
            .run(
                &mut Session::default(),
                "look around and stop after one check",
                mode,
            )
            .await;
        if mode == Mode::Chat {
            assert!(result.unwrap_err().to_string().contains("poisoned"));
            assert_eq!(attempts.load(SeqCst), 1);
            continue;
        }
        assert!(result?.contains("Checked"));
        assert!(start.elapsed() >= Duration::from_secs(60 * 5));
    }
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn an_outage_still_respects_the_idle_limit() -> Result<()> {
    let d = tempfile::tempdir()?;
    let mut a = agent(&d);
    a.max_idle_steps = Some(4);
    a.model = respond(|_| Err(http::Unavailable("connection refused".into()).into()));
    let error = a
        .run(&mut Session::default(), "work", Mode::Persistent)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("4 steps"), "{error:#}");
    Ok(())
}
