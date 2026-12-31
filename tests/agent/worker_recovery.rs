use super::*;

#[tokio::test]
async fn a_failed_file_worker_leaves_changes_but_cannot_supply_context() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut a = agent(&dir);
    a.access = Access::Write;
    a.workers = 1;
    a.max_steps = 12;
    a.model = respond(|r| {
        let history = format!("{:?}", r.messages);
        match r.agent {
            "author" if history.contains("Wrote") => anyhow::bail!("lost connection"),
            "author" => Ok(call(
                "write",
                json!({"path":"lib.rs","content":"first pass"}),
            )),
            "fresh" => {
                assert!(!history.contains("first pass"));
                Ok(say("taking over"))
            }
            "lead" if r.messages.len() == 1 => Ok(call(
                "subagent",
                json!({"tasks":[{"name":"author","task":"draft"}]}),
            )),
            "lead" if history.contains("Report: taking over") => Ok(say("done")),
            "lead"
                if history.contains("FAILED: lost connection")
                    && !history.contains("Started fresh.") =>
            {
                assert!(!history.contains("author edited"));
                // Some local providers return a single task without the array.
                Ok(call(
                    "subagent",
                    json!({"name":"fresh","task":"continue","reuse_for":"lib.rs"}),
                ))
            }
            "lead" => Ok(call("board", json!({"wait":5}))),
            _ => unreachable!(),
        }
    });
    let result = a
        .run(&mut Session::default(), "take over", Mode::Swarm)
        .await?;
    assert_eq!(result, "done");
    assert_eq!(
        std::fs::read_to_string(dir.path().join("lib.rs"))?,
        "first pass"
    );
    Ok(())
}

#[tokio::test]
async fn exhausted_editor_allows_a_fresh_worker_without_renewing_its_own_budget() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut a = agent(&dir);
    a.access = Access::Write;
    a.workers = 1;
    a.max_steps = 10;
    a.model = respond(|r| {
        let history = format!("{:?}", r.messages);
        Ok(match r.agent {
            "author" if r.tools.is_empty() => say("out of steps"),
            "author" if history.contains("Wrote") => call("ls", json!({})),
            "author" => call("write", json!({"path":"lib.rs","content":"first pass"})),
            "fresh" => {
                assert!(!history.contains("first pass"));
                say("taking over")
            }
            "lead" if r.messages.len() == 1 => call(
                "subagent",
                json!({"tasks":[{"name":"author","task":"draft"}]}),
            ),
            "lead" if history.contains("Report: taking over") => say("done"),
            "lead"
                if history.contains("Report: out of steps")
                    && !history.contains("Started fresh.") =>
            {
                assert!(!history.contains("author edited"));
                assert!(!history.contains("Idle: [author]"));
                if !history.contains("exhausted its step limit") {
                    call(
                        "subagent",
                        json!({"tasks":[{"name":"author","task":"again"}]}),
                    )
                } else {
                    call(
                        "subagent",
                        json!({"name":"fresh","task":"continue","reuse_for":"lib.rs"}),
                    )
                }
            }
            "lead" => call("board", json!({"wait":5})),
            _ => unreachable!(),
        })
    });
    let answer = a
        .run(&mut Session::default(), "take over", Mode::Swarm)
        .await?;
    assert_eq!(answer, "done");
    Ok(())
}

#[derive(Default)]
struct RetryWorker(std::sync::Mutex<Vec<&'static str>>);
impl Observer for RetryWorker {
    fn event(&self, who: &str, event: Event<'_>) {
        if who == "dev" {
            let status = match event {
                Event::Start(_) => "started",
                Event::WorkerFailed(reason) => {
                    assert!(reason.contains("offline"));
                    "failed"
                }
                Event::Done => "idle",
                _ => return,
            };
            self.0.lock().unwrap().push(status);
        }
    }
}
#[async_trait::async_trait]
impl Model for RetryWorker {
    async fn complete(&self, r: Request<'_>) -> Result<Reply> {
        let history = format!("{:?}", r.messages);
        if r.agent == "dev" {
            if history.contains("first try") {
                anyhow::bail!("offline");
            }
            assert!(history.contains("second try"));
            return Ok(say("recovered"));
        }
        let assign = |task: &str| call("subagent", json!({"tasks":[{"name":"dev","task":task}]}));
        Ok(if r.messages.len() == 1 {
            assign("first try")
        } else if history.contains("Report: recovered") {
            say("integrated")
        } else if history.contains("FAILED: offline") && !history.contains("second try") {
            assign("second try")
        } else {
            call("board", json!({"wait":5}))
        })
    }
}
#[tokio::test]
async fn lead_recovers_an_idle_worker_after_a_failed_inference() {
    let dir = tempfile::tempdir().unwrap();
    let team = Arc::new(RetryWorker::default());
    let mut a = agent(&dir);
    a.model = team.clone();
    a.observer = team.clone();
    a.workers = 1;
    let answer = a
        .run(&mut Session::default(), "recover", Mode::Swarm)
        .await
        .unwrap();
    assert_eq!(answer, "integrated");
    assert_eq!(
        *team.0.lock().unwrap(),
        ["started", "failed", "idle", "started", "idle"]
    );
}

#[tokio::test]
async fn a_broken_final_swarm_reply_keeps_real_results_and_drops_the_unrun_call() -> Result<()> {
    struct NoReport(bool);
    #[async_trait::async_trait]
    impl Model for NoReport {
        async fn complete(&self, r: Request<'_>) -> Result<Reply> {
            let calls = r
                .messages
                .iter()
                .filter(|m| matches!(m, Message::Assistant(_)))
                .count();
            if r.agent != "lead" {
                return Ok(if calls == 0 {
                    call("write", json!({"path":"lib.cpp","content":"int f();"}))
                } else {
                    say("library ready")
                });
            }
            if calls == 0 {
                return Ok(call(
                    "subagent",
                    json!({"tasks":[{"name":"dev","task":"create library"}]}),
                ));
            }
            if calls == 1 {
                let mut reply = call("write", json!({"path":"app.cpp","content":"int main() {}"}));
                reply.calls.push(Call {
                    id: "check".into(),
                    name: "bash".into(),
                    args: json!({"command":"test -s app.cpp"}),
                });
                reply.calls.push(Call {
                    id: "task".into(),
                    name: "update_plan".into(),
                    args: json!({"plan":[{"step":"link executable","status":"pending"}]}),
                });
                return Ok(reply);
            }
            assert!(r.tools.is_empty());
            if self.0 {
                anyhow::bail!("server closed during final report");
            }
            Ok(call("write", json!({"path":"never.cpp","content":"late"})))
        }
    }
    for disconnect in [false, true] {
        let d = tempfile::tempdir()?;
        let mut a = agent(&d);
        a.model = Arc::new(NoReport(disconnect));
        a.workers = 1;
        a.access = Access::All;
        a.max_steps = 3;
        let mut s = Session::default();
        let err = a.run(&mut s, "develop", Mode::Swarm).await.unwrap_err();
        assert!(!d.path().join("never.cpp").exists());
        assert!(s.posts.iter().any(|p| p.message.contains("library ready")));
        let Some(Message::Assistant(last)) = s.messages.last() else {
            panic!("missing handoff after {err:#}")
        };
        assert_eq!(
            err.downcast_ref::<PartialAnswer>().unwrap().answer,
            last.text
        );
        for expected in [
            "incomplete",
            "lib.cpp",
            "app.cpp",
            "succeeded",
            "test -s app.cpp",
            "link executable",
        ] {
            assert!(
                last.text.contains(expected),
                "{expected} missing from {}",
                last.text
            );
        }
        assert!(!format!("{:?}", s.messages).contains("never.cpp"));
    }
    Ok(())
}

#[derive(Default)]
struct FinalChecks {
    started: tokio::sync::Notify,
    worker_prefix: std::sync::OnceLock<Value>,
}
#[async_trait::async_trait]
impl Model for FinalChecks {
    async fn complete(&self, r: Request<'_>) -> Result<Reply> {
        if r.agent != "lead" {
            if r.messages.iter().all(|m| !matches!(m, Message::Results(_))) {
                self.worker_prefix.set(prefix::prefix(&r)).unwrap();
                self.started.notify_one();
                tokio::time::sleep(std::time::Duration::from_secs(480)).await;
                return Ok(call(
                    "write",
                    json!({"path":"delayed","content":"worker finished"}),
                ));
            }
            assert!(
                self.worker_prefix.get() == Some(&prefix::prefix(&r)),
                "joining workers must not change their system prompt or tools"
            );
            let notices = r
                .messages
                .iter()
                .enumerate()
                .filter_map(|(i, m)| {
                    matches!(m, Message::User(text) if text.contains("The lead is waiting"))
                        .then_some(i)
                })
                .collect::<Vec<_>>();
            // The same notice stays after the write, even after the read.
            assert_eq!(notices, [3]);
            if !r
                .messages
                .iter()
                .any(|m| matches!(m, Message::Results(results) if results[0].name == "read"))
            {
                return Ok(call("read", json!({"path":"delayed"})));
            }
            return Ok(say("artifact ready"));
        }
        if r.messages.len() == 1 {
            return Ok(call(
                "subagent",
                json!({"tasks":[{"name":"writer","task":"make it"}]}),
            ));
        }
        if format!("{:?}", r.messages).contains("Report: artifact ready") {
            assert!(!r.tools.iter().any(|tool| tool.name == "subagent"));
            assert!(r.system.contains("report"));
            return Ok(say("received the final report"));
        }
        if self.worker_prefix.get().is_none() {
            self.started.notified().await;
        }
        Ok(call(
            "update_plan",
            json!({"plan":[{"step":"assemble","status":"in_progress"}]}),
        ))
    }
}
#[tokio::test(start_paused = true)]
async fn running_workers_keep_their_budget_when_the_lead_needs_to_finish() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = agent(&dir);
    a.workers = 1;
    a.max_steps = 4;
    a.access = Access::All;
    a.model = Arc::new(FinalChecks::default());
    let mut session = Session::default();
    let answer = a.run(&mut session, "deliver", Mode::Swarm).await.unwrap();
    assert_eq!(answer, "received the final report");
    assert_eq!(
        session
            .messages
            .iter()
            .filter(|m| matches!(m, Message::Assistant(_)))
            .count(),
        4
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("delayed")).unwrap(),
        "worker finished"
    );
}
