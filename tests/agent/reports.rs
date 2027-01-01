use super::*;

#[tokio::test]
async fn final_swarm_report_sees_successful_edits_across_assignments() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut a = agent(&dir);
    a.workers = 2;
    a.max_steps = 3;
    a.access = Access::Write;
    a.model = respond(|r| {
        if r.agent != "lead" {
            if r.messages.len() == 1 {
                return Ok(calls([
                    (
                        "write",
                        json!({"path":format!("{}.cpp", r.agent), "content":"code"}),
                    ),
                    (
                        "edit",
                        json!({"path":"absent.cpp","oldText":"none","newText":"x"}),
                    ),
                ]));
            }
            return Ok(say("My assignment is done. I left the other file alone."));
        }
        if r.tools.len() == 1 && r.tools[0].name == "subagent" {
            return Ok(call(
                "subagent",
                json!({"tasks":[
                    {"name":"fee", "task":"fix the boundary"},
                    {"name":"test", "task":"add the regression"}
                ]}),
            ));
        }
        if !r.tools.is_empty() {
            return Ok(call("board", json!({"wait":5})));
        }
        let Some(Message::User(instruction)) = r.messages.last() else {
            panic!()
        };
        assert!(instruction.contains("whole turn"), "{instruction}");
        for file in ["fee.cpp", "test.cpp"] {
            assert_eq!(instruction.matches(file).count(), 1, "{instruction}");
        }
        assert!(!instruction.contains("absent.cpp"));
        Ok(say(
            "Fixed the fee and added the regression. Checks remain.",
        ))
    });
    let mut session = Session::default();
    a.run(
        &mut session,
        "fix the fee and add a test",
        Mode::PersistentSwarm,
    )
    .await?;
    assert!(
        !session
            .messages
            .iter()
            .any(|m| matches!(m, Message::User(s) if s.contains("whole turn")))
    );
    Ok(())
}

struct IncompleteWorker(Mode);
#[async_trait::async_trait]
impl Model for IncompleteWorker {
    async fn complete(&self, r: Request<'_>) -> Result<Reply> {
        let step = r
            .messages
            .iter()
            .filter(|m| matches!(m, Message::Assistant(_)))
            .count();
        if r.agent == "lead" {
            if step == 0 {
                let delegate = r.tools.iter().find(|t| t.name == "subagent").unwrap();
                let name = &delegate.schema["properties"]["tasks"]["items"]["properties"]["name"];
                // Direct workers exit on completion. Only a swarm can resume an idle name.
                assert_eq!(
                    name["description"].as_str().unwrap().contains("idle"),
                    self.0.is_swarm()
                );
                return Ok(call(
                    "subagent",
                    json!({"tasks":[{"name":"dev","task":"implement"}]}),
                ));
            }
            if format!("{:?}", r.messages).contains("FAILED:") {
                return Ok(say("I can check the partial work"));
            }
            if r.tools.iter().any(|tool| tool.name == "wait_for_workers") {
                return Ok(call("wait_for_workers", json!({})));
            }
            return Ok(call("board", json!({"wait":2})));
        }
        Ok(match step {
            0 => call("write", json!({"path":"$TMPDIR/scratch","content":"local"})),
            1 => {
                assert!(r.messages.iter().any(|m| matches!(m, Message::Results(rs)
                    if rs[0].error && rs[0].content.contains("active project"))));
                call("write", json!({"path":"backend.cpp","content":"partial"}))
            }
            2 => call(
                "edit",
                json!({"path":"backend.cpp","oldText":"partial","newText":"finished"}),
            ),
            3 => call("bash", json!({"command":"test -s backend.cpp"})),
            _ => {
                assert!(r.tools.is_empty());
                // Some local models still emit a tool call on the report-only step.
                call("write", json!({"path":"should-not-run","content":"late"}))
            }
        })
    }
}
#[tokio::test]
async fn partial_work_reaches_the_lead_even_if_the_worker_ignores_the_report_step() {
    for mode in [Mode::Swarm, Mode::Chat] {
        let dir = tempfile::tempdir().unwrap();
        let mut a = agent(&dir);
        a.model = Arc::new(IncompleteWorker(mode));
        a.workers = 1;
        a.max_steps = 5;
        a.access = Access::All;
        let mut s = Session::default();
        a.run(&mut s, "work", mode).await.unwrap();
        let report = if mode == Mode::Swarm {
            assert_eq!(s.posts.len(), 2);
            assert!(s.posts[0].message.contains("backend.cpp"));
            s.posts[1].message.clone()
        } else {
            batch_reports(&s.messages)
        };
        assert!(report.contains("FAILED:"), "{report}");
        assert_eq!(report.matches("backend.cpp").count(), 2, "{report}");
        assert!(
            report.contains("succeeded") && report.contains("test -s"),
            "{report}"
        );
        assert!(!report.contains("scratch") && !report.contains("should-not-run"));
        assert_eq!(
            std::fs::read_to_string(dir.path().join("backend.cpp")).unwrap(),
            "finished"
        );
        assert!(!dir.path().join("should-not-run").exists());
    }
}

struct WorkerBudget;
#[async_trait::async_trait]
impl Model for WorkerBudget {
    async fn complete(&self, r: Request<'_>) -> Result<Reply> {
        if r.agent == "lead" {
            return Ok(if r.messages.len() == 1 {
                call(
                    "subagent",
                    json!({"tasks":[{"name":"slow","task":"probe"}]}),
                )
            } else if format!("{:?}", r.messages).contains("checks pending") {
                say("received partial report")
            } else {
                call("board", json!({"wait":5}))
            });
        }
        let steps = r
            .messages
            .iter()
            .filter(|m| matches!(m, Message::Assistant(_)))
            .count();
        if steps < 3 {
            return Ok(call("ls", json!({})));
        }
        assert!(r.tools.is_empty(), "save the final step for reporting");
        assert!(r.system.contains("last step"));
        Ok(say("checks pending"))
    }
}
#[tokio::test]
async fn a_worker_can_report_partial_progress_before_its_step_limit() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = agent(&dir);
    a.model = Arc::new(WorkerBudget);
    a.workers = 1;
    a.max_steps = 4;
    let answer = a
        .run(&mut Session::default(), "probe", Mode::Swarm)
        .await
        .unwrap();
    assert_eq!(answer, "received partial report");
}

#[tokio::test]
async fn final_writer_report_keeps_calls_and_checks_but_excerpts_long_reads() -> Result<()> {
    struct Writer;
    #[async_trait::async_trait]
    impl Model for Writer {
        async fn complete(&self, r: Request<'_>) -> Result<Reply> {
            if r.agent == "lead" {
                return Ok(if r.messages.len() == 1 {
                    call(
                        "subagent",
                        json!({"tasks":[{"name":"writer","task":"write numbers"}]}),
                    )
                } else {
                    if !batch_reports(r.messages).contains("report with evidence") {
                        assert!(r.tools.iter().any(|t| t.name == "wait_for_workers"));
                        return Ok(call("wait_for_workers", json!({})));
                    }
                    say("done")
                });
            }
            let body = format!("first line\n{}\nlast line", "零壹".repeat(7900));
            match r.messages.len() {
                1 => {
                    let mut write = call("write", json!({"path":"numbers","content":body}));
                    write.reasoning = "private".repeat(12000);
                    return Ok(write);
                }
                3 => return Ok(call("read", json!({"path":"numbers"}))),
                5 => {
                    let Message::Results(results) = &r.messages[4] else {
                        panic!()
                    };
                    // The full write is already visible. Reporting must still
                    // excerpt the actual read, not this model-only confirmation.
                    assert!(results[0].content.contains("match the earlier write"));
                    assert!(results[0].content.len() < 128);
                    let Message::Assistant(write) = &r.messages[1] else {
                        panic!()
                    };
                    assert_eq!(write.calls[0].args["content"], body);
                    assert!(!write.reasoning.is_empty());
                    return Ok(call(
                        "bash",
                        json!({"command":"test -s numbers && echo checked-123"}),
                    ));
                }
                _ => (),
            }
            assert!(r.tools.is_empty());
            let Message::Assistant(write) = &r.messages[1] else {
                panic!()
            };
            assert_eq!(write.calls[0].args["content"], body);
            assert!(write.reasoning.is_empty());
            let Message::Results(read) = &r.messages[4] else {
                panic!()
            };
            let preview: Value = serde_json::from_str(&read[0].content)?;
            assert_eq!(preview["result_bytes"], body.len());
            assert!(
                preview["report_preview_start"]
                    .as_str()
                    .unwrap()
                    .starts_with("first line")
            );
            assert!(
                preview["report_preview_end"]
                    .as_str()
                    .unwrap()
                    .ends_with("last line")
            );
            assert!(
                matches!(&r.messages[6],Message::Results(results) if results[0].content.contains("checked-123"))
            );
            Ok(say("report with evidence"))
        }
    }
    let d = tempfile::tempdir()?;
    let mut a = agent(&d);
    a.model = Arc::new(Writer);
    a.access = Access::All;
    a.max_steps = 4;
    a.run(&mut Session::default(), "try it", Mode::Chat).await?;
    assert_eq!(
        std::fs::read_to_string(d.path().join("numbers"))?,
        format!("first line\n{}\nlast line", "零壹".repeat(7900))
    );
    Ok(())
}

#[tokio::test]
async fn chat_delivers_reports_in_completion_order_before_accepting_a_final_answer() {
    struct Staggered(tokio::sync::Notify);
    #[async_trait::async_trait]
    impl Model for Staggered {
        async fn complete(&self, r: Request<'_>) -> Result<Reply> {
            match r.agent {
                "slow" => {
                    self.0.notified().await;
                    Ok(say("second result"))
                }
                "fast" => Ok(say("first result")),
                "lead" if r.messages.len() == 1 => Ok(call(
                    "subagent",
                    json!({"tasks":[{"name":"slow","task":"wait"},{"name":"fast","task":"check"}]}),
                )),
                "lead" => {
                    let history = format!("{:?}", r.messages);
                    if !history.contains("[fast] first result") {
                        return Ok(call("wait_for_workers", json!({})));
                    }
                    assert_eq!(history.matches("[fast] first result").count(), 1);
                    if history.contains("[slow] second result") {
                        assert_eq!(history.matches("[slow] second result").count(), 1);
                        return Ok(say("integrated"));
                    }
                    assert!(history.contains("Still running: slow"));
                    assert!(r.tools.iter().any(|t| t.name == "wait_for_workers"));
                    assert!(
                        r.system
                            .contains("before running checks that depend on their files")
                    );
                    self.0.notify_one();
                    Ok(say("premature answer"))
                }
                _ => unreachable!(),
            }
        }
    }
    let d = tempfile::tempdir().unwrap();
    let mut a = agent(&d);
    a.model = Arc::new(Staggered(Default::default()));
    let answer = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        a.run(&mut Session::default(), "check", Mode::Chat),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(answer, "integrated");
}

#[tokio::test]
async fn chat_lead_can_work_and_launch_again_before_any_worker_finishes() -> Result<()> {
    #[derive(Default)]
    struct Background {
        release: tokio::sync::Notify,
        initial: std::sync::OnceLock<Value>,
    }
    #[async_trait::async_trait]
    impl Model for Background {
        async fn complete(&self, r: Request<'_>) -> Result<Reply> {
            let has = |name: &str| r.tools.iter().any(|t| t.name == name);
            assert!(!has("post") && !has("board"));
            let history = format!("{:?}", r.messages);
            if r.agent != "lead" {
                assert!(!has("subagent") && has("write"));
                if r.agent == "first" && r.messages.len() == 1 {
                    self.release.notified().await;
                    return Ok(call(
                        "write",
                        json!({"path":"worker.txt","content":"worker"}),
                    ));
                }
                return Ok(say("verified"));
            }
            let prefix = prefix::prefix(&r);
            assert_eq!(self.initial.get_or_init(|| prefix.clone()), &prefix);
            let capacity = || {
                let tool = r.tools.iter().find(|t| t.name == "subagent").unwrap();
                let tasks = &tool.schema["properties"]["tasks"];
                assert_eq!(tasks["minItems"], 1);
                tasks["maxItems"].as_u64()
            };
            if r.messages.len() == 1 {
                assert_eq!(capacity(), Some(2));
                return Ok(call(
                    "subagent",
                    json!({"tasks":[{"name":"first","task":"write"}]}),
                ));
            }
            if !history.contains("lead.txt") {
                assert_eq!(capacity(), Some(2));
                assert!(history.contains("You can start 1 more worker."));
                assert!(history.contains("Started first"));
                assert!(!history.contains("board(wait") && !history.contains("via post"));
                return Ok(call("write", json!({"path":"lead.txt","content":"lead"})));
            }
            if !history.contains("second") {
                return Ok(call(
                    "subagent",
                    json!({"tasks":[{"name":"second","task":"check"}]}),
                ));
            }
            if !history.contains("[second] verified") {
                assert!(has("wait_for_workers"));
                return Ok(call("wait_for_workers", json!({})));
            }
            if !history.contains("[first] verified") {
                self.release.notify_one();
                return Ok(call("wait_for_workers", json!({})));
            }
            for name in ["first", "second"] {
                assert_eq!(history.matches(&format!("[{name}] verified")).count(), 1);
            }
            Ok(say("complete"))
        }
    }
    let d = tempfile::tempdir()?;
    let mut a = agent(&d);
    a.workers = 2;
    a.access = Access::Write;
    a.model = Arc::new(Background::default());
    let mut session = Session::default();
    let answer = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        a.run(&mut session, "work", Mode::Chat),
    )
    .await??;
    assert_eq!(answer, "complete");
    assert!(session.posts.is_empty());
    assert_eq!(std::fs::read_to_string(d.path().join("lead.txt"))?, "lead");
    assert_eq!(
        std::fs::read_to_string(d.path().join("worker.txt"))?,
        "worker"
    );
    Ok(())
}

#[tokio::test]
async fn worker_finishing_during_steering_reaches_the_very_next_request() -> Result<()> {
    #[derive(Default)]
    struct Steering {
        input: std::sync::Mutex<Option<LeadInput>>,
        release: Arc<tokio::sync::Notify>,
        done: Arc<tokio::sync::Notify>,
    }
    impl Observer for Steering {
        fn lead_input(&self, input: LeadInput) {
            *self.input.lock().unwrap() = Some(input);
        }
        fn event(&self, who: &str, event: Event<'_>) {
            if who == "qa" && matches!(event, Event::Done) {
                self.done.notify_one();
            }
        }
    }
    #[async_trait::async_trait]
    impl Model for Steering {
        async fn complete(&self, r: Request<'_>) -> Result<Reply> {
            if r.agent == "qa" {
                self.release.notified().await;
                return Ok(say("checks passed"));
            }
            if r.messages.len() == 1 {
                return Ok(call(
                    "subagent",
                    json!({"tasks":[{"name":"qa","task":"check"}]}),
                ));
            }
            if !r
                .messages
                .iter()
                .any(|m| matches!(m, Message::User(s) if s=="summarize"))
            {
                let release = self.release.clone();
                let done = self.done.clone();
                self.input
                    .lock()
                    .unwrap()
                    .as_ref()
                    .unwrap()
                    .send_with_context("summarize", async move {
                        release.notify_one();
                        done.notified().await;
                        vec![]
                    })?;
                return Ok(call("wait_for_workers", json!({})));
            }
            assert!(batch_reports(r.messages).contains("[qa] checks passed"));
            Ok(say("received both"))
        }
    }
    let dir = tempfile::tempdir()?;
    let mut a = agent(&dir);
    let model = Arc::new(Steering::default());
    a.observer = model.clone();
    a.model = model;
    let answer = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        a.run(&mut Session::default(), "check", Mode::Chat),
    )
    .await??;
    assert_eq!(answer, "received both");
    Ok(())
}

// Real time. A paused clock would outrun the commands.
#[tokio::test]
async fn a_worker_report_preserves_a_shell_timeout_even_after_a_later_check_succeeds() -> Result<()>
{
    for mode in [Mode::Chat, Mode::Swarm] {
        let root = tempfile::tempdir()?;
        let mut a = agent(&root);
        a.workspace.set_shell_sandbox(false);
        a.workers = 1;
        a.max_steps = 8;
        a.access = Access::All;
        a.model = respond(move |r| {
            if r.agent == "lead" {
                if r.messages.len() == 1 {
                    return Ok(call(
                        "subagent",
                        json!({"tasks":[{"name":"final-review","task":"check"}]}),
                    ));
                }
                let history = format!("{:?}", r.messages);
                if history.contains("suite looks good") {
                    assert_eq!(
                        history.matches("bash timed out after").count(),
                        1,
                        "{history}"
                    );
                    assert!(
                        history.contains("[Rupi observed") && !history.contains("PRIVATE"),
                        "{history}"
                    );
                    return Ok(say("received"));
                }
                return Ok(if mode == Mode::Chat {
                    call("wait_for_workers", json!({}))
                } else {
                    call("board", json!({"wait":120}))
                });
            }
            let reports = r
                .messages
                .iter()
                .filter(|m| matches!(m, Message::Results(_)))
                .count();
            if reports == 0 {
                let bash = r.tools.iter().find(|t| t.name == "bash").unwrap();
                assert!(bash.description.contains("Omit timeout"));
                return Ok(calls([
                    (
                        "bash",
                        json!({"command":"printf PRIVATE; sleep 30","timeout":1}),
                    ),
                    (
                        "bash",
                        json!({"command":"printf 'bash timed out after 99s'"}),
                    ),
                ]));
            }
            // A swarm join notice may follow the last tool exchange.
            let mut messages = r.messages;
            if let [prior @ .., Message::User(notice)] = messages {
                assert_eq!(mode, Mode::Swarm);
                assert!(notice.starts_with("[rupi] The lead is waiting"));
                messages = prior;
            }
            let Some(Message::Results(results)) = messages.last() else {
                panic!("missing worker results")
            };
            assert!(results[0].error && results[0].content.contains("timed out"));
            assert!(!results[1].error);
            Ok(say("suite looks good"))
        });
        let mut session = Session::default();
        session.jobs.retain_logs(true);
        let result = a.run(&mut session, "review", mode).await?;
        assert_eq!(result, "received");
    }
    Ok(())
}
