use super::*;

struct Manager(tokio::sync::Notify);
#[async_trait::async_trait]
impl Model for Manager {
    async fn complete(&self, r: Request<'_>) -> Result<Reply> {
        let has = |name| r.tools.iter().any(|t| t.name == name);
        let step = r
            .messages
            .iter()
            .filter(|m| matches!(m, Message::Assistant(_)))
            .count();
        let history = format!("{:?}", r.messages);
        if r.agent != "lead" {
            assert!(has("write") && has("bash"));
            if r.agent == "impl" {
                self.0.notified().await;
            }
            return Ok(say("ready"));
        }
        if step < 3 {
            assert_eq!(r.tools.len(), 1);
            assert_eq!(r.tools[0].name, "subagent");
            assert_eq!(r.tools[0].schema["properties"]["tasks"]["minItems"], 1);
            return Ok(match step {
                0 => call("write", json!({"path":"premature","content":"no"})),
                1 => call("subagent", json!({"tasks":[]})),
                _ => call(
                    "subagent",
                    json!({"tasks":[{"name":"impl","task":"implement"},{"name":"qa","task":"test"}]}),
                ),
            });
        }
        if step == 3 {
            assert!(has("board") && has("post") && has("subagent"));
            assert!(has("bash") && has("write") && has("read") && has("web_search"));
            assert!(r.system.contains("Coordinate") && r.system.contains("web_search"));
            assert!(r.system.contains("board(wait=120)") && r.system.contains("sleep"));
            assert!(history.contains("Started impl, qa"));
            return Ok(call("write", json!({"path":"lead","content":"own work"})));
        }
        if step == 4 {
            assert!(history.contains("Wrote 8 bytes"));
            self.0.notify_one();
            return Ok(call("board", json!({"wait":1})));
        }
        if !history.contains("impl → lead: Report:") || !history.contains("qa → lead: Report:")
        {
            return Ok(call("board", json!({"wait":1})));
        }
        assert!(has("bash") && has("write") && has("read"));
        Ok(if history.contains("Wrote 3 bytes") {
            say("integrated")
        } else {
            call("write", json!({"path":"result","content":"yes"}))
        })
    }
}
#[tokio::test]
async fn swarm_delegates_first_coordinates_while_busy_and_integrates_after_reports() {
    let d = tempfile::tempdir().unwrap();
    let mut a = agent(&d);
    a.model = Arc::new(Manager(Default::default()));
    a.search = Some(Arc::new(
        search::Exa::new("fake".into(), "http://127.0.0.1:1").unwrap(),
    ));
    a.access = Access::All;
    let mut session = Session::default();
    let answer = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        a.run(&mut session, "build", Mode::Swarm),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(answer, "integrated");
    assert_eq!(
        std::fs::read_to_string(d.path().join("result")).unwrap(),
        "yes"
    );
    assert!(!d.path().join("premature").exists());
    assert_eq!(
        std::fs::read_to_string(d.path().join("lead")).unwrap(),
        "own work"
    );
    assert_eq!(session.posts.len(), 2);
}

struct FullTeam(tokio::sync::Notify);
#[async_trait::async_trait]
impl Model for FullTeam {
    async fn complete(&self, r: Request<'_>) -> Result<Reply> {
        let history = format!("{:?}", r.messages);
        if r.agent != "lead" {
            if !history.contains("response was empty") {
                self.0.notified().await;
                return Ok(Reply::default());
            }
            assert!(!history.contains("Assistant("));
            return Ok(say("checked"));
        }
        if r.messages.len() == 1 {
            return Ok(call(
                "subagent",
                json!({"tasks":[{"name":"one","task":"review"}]}),
            ));
        }
        if history.contains("Report: checked") {
            assert!(r.tools.iter().any(|t| t.name == "subagent"));
            assert!(
                r.system.contains("Do your assigned work yourself"),
                "{}",
                r.system
            );
            return Ok(say("done"));
        }
        assert!(r.tools.iter().any(|t| t.name == "subagent"));
        assert!(history.contains("Worker slots available: 0"));
        assert!(r.tools.iter().any(|t| t.name == "write"));
        self.0.notify_one();
        Ok(call("board", json!({"wait":1})))
    }
}
#[tokio::test]
async fn lead_can_work_at_capacity_and_an_empty_worker_reply_is_recovered() {
    let d = tempfile::tempdir().unwrap();
    let mut a = agent(&d);
    a.workers = 1;
    a.access = Access::All;
    a.model = Arc::new(FullTeam(Default::default()));
    let s = a
        .run(&mut Session::default(), "team", Mode::Swarm)
        .await
        .unwrap();
    assert_eq!(s, "done");
}

#[tokio::test]
async fn swarm_does_not_launch_without_a_step_left_to_collect_workers() {
    struct ShortRun;
    #[async_trait::async_trait]
    impl Model for ShortRun {
        async fn complete(&self, r: Request<'_>) -> Result<Reply> {
            if r.agent != "lead" {
                return Ok(say("worker finished"));
            }
            if r.tools.is_empty() {
                assert!(format!("{:?}", r.messages).contains("worker finished"));
                return Ok(say("integrated"));
            }
            if !format!("{:?}", r.messages).contains("response was empty") {
                return Ok(Reply::default());
            }
            assert_eq!(r.tools.len(), 1);
            assert_eq!(r.tools[0].name, "subagent");
            Ok(call(
                "subagent",
                json!({"tasks":[{"name":"one","task":"inspect"}]}),
            ))
        }
    }
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("README.md"), "existing project").unwrap();
    let mut a = agent(&d);
    a.workers = 1;
    a.model = Arc::new(ShortRun);
    for steps in [1, 2] {
        a.max_steps = steps;
        let mut s = Session::default();
        let err = a.run(&mut s, "try", Mode::Swarm).await.unwrap_err();
        assert!(err.to_string().contains("launch"), "{err}");
        assert!(s.posts.is_empty());
    }
    a.max_steps = 3;
    assert_eq!(
        a.run(&mut Session::default(), "try", Mode::Swarm)
            .await
            .unwrap(),
        "integrated"
    );
}

#[tokio::test]
async fn invalid_shared_guidance_rejects_the_batch_before_launch() -> Result<()> {
    let d = tempfile::tempdir()?;
    for bad in [json!(["a", "b"]), json!("  "), json!(null)] {
        let mut a = agent(&d);
        a.model = respond(move |r| {
            assert_eq!(r.agent, "lead");
            if r.messages.len() == 1 {
                return Ok(call(
                    "subagent",
                    json!({"shared":bad, "tasks":[{"name":"audit","task":"inspect"}]}),
                ));
            }
            Ok(say(&batch_reports(r.messages)))
        });
        let answer = a
            .run(&mut Session::default(), "inspect", Mode::Chat)
            .await?;
        assert!(answer.contains("shared"), "{answer}");
    }
    Ok(())
}

#[tokio::test]
async fn one_named_task_can_start_a_swarm_with_capacity_to_spare() -> Result<()> {
    struct Single;
    #[async_trait::async_trait]
    impl Model for Single {
        async fn complete(&self, r: Request<'_>) -> Result<Reply> {
            if r.agent != "lead" {
                assert_eq!(r.agent, "backend-review");
                assert!(
                    matches!(&r.messages[0], Message::User(text) if text.contains("preserve API") && text.contains("Check the event interface"))
                );
                return Ok(say("checked"));
            }
            if !r.options.require_tool && r.messages.len() > 1 {
                return Ok(say(&batch_reports(r.messages)));
            }
            let schema = &r
                .tools
                .iter()
                .find(|t| t.name == "subagent")
                .unwrap()
                .schema;
            assert_eq!(schema["required"], json!(["tasks"]));
            let mut args = json!({"name":"backend-review", "task":"Check the event interface","shared":"preserve API"});
            if matches!(&r.messages[0], Message::User(s) if s == "ambiguous") {
                args["other"] = json!(true);
            }
            Ok(call("subagent", args))
        }
    }
    let d = tempfile::tempdir()?;
    let mut a = agent(&d);
    a.model = Arc::new(Single);
    let mut session = Session::default();
    let answer = a.run(&mut session, "inspect", Mode::Chat).await?;
    assert!(answer.contains("[backend-review] checked"), "{answer}");
    let Message::Assistant(reply) = &session.messages[1] else {
        panic!()
    };
    assert_eq!(reply.calls[0].args["tasks"][0]["name"], "backend-review");
    assert_eq!(reply.calls[0].args["shared"], "preserve API");
    assert!(reply.calls[0].args["tasks"][0].get("shared").is_none());
    let rejected = a
        .run(&mut Session::default(), "ambiguous", Mode::Chat)
        .await?;
    assert!(rejected.contains("tasks array"), "{rejected}");
    let mut swarm = Session::default();
    a.workers = 13;
    let response = a.run(&mut swarm, "inspect", Mode::Swarm).await?;
    assert!(response.contains("Started backend-review"), "{response}");
    assert!(
        response.contains("You can start 12 more workers"),
        "{response}"
    );
    assert!(
        swarm
            .posts
            .iter()
            .any(|p| p.from == "backend-review" && p.message.contains("checked"))
    );
    Ok(())
}

#[tokio::test]
async fn rejected_assignments_explain_the_schema_and_cannot_consume_the_swarm_budget() -> Result<()>
{
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct Assign {
        attempts: AtomicUsize,
        recover: bool,
    }
    #[async_trait::async_trait]
    impl Model for Assign {
        async fn complete(&self, r: Request<'_>) -> Result<Reply> {
            if r.agent != "lead" {
                assert!(self.recover);
                assert!(matches!(r.agent, "one" | "two-parts"));
                return Ok(say("done"));
            }
            if let Some(Message::Results(v)) = r.messages.last()
                && v[0].error
            {
                let hint = &v[0].content;
                assert!(
                    hint.contains("tasks") && hint.contains("name") && hint.contains("task"),
                    "{hint}"
                );
            }
            match self.attempts.fetch_add(1, Ordering::SeqCst) {
                0 => Ok(call(
                    "subagent",
                    json!({"workers":[{"name":"one","task":"read"}]}),
                )),
                1 => {
                    let second = if self.recover { "two parts" } else { "one" };
                    Ok(call(
                        "subagent",
                        json!({"tasks":[
                            {"name":"one","task":"read"}, {"name":second,"task":"check"}
                        ]}),
                    ))
                }
                _ => Ok(say("integrated")),
            }
        }
    }
    let d = tempfile::tempdir()?;
    for (mode, recover) in [
        (Mode::Chat, true),
        (Mode::Swarm, true),
        (Mode::Swarm, false),
    ] {
        let mut a = agent(&d);
        let model = Arc::new(Assign {
            attempts: 0.into(),
            recover,
        });
        a.model = model.clone();
        let mut session = Session::default();
        let result = a.run(&mut session, "investigate", mode).await;
        if recover {
            assert_eq!(result?, "integrated");
            assert!(session.messages.iter().any(|m| matches!(m,
                Message::Results(v) if v[0].name == "subagent" && !v[0].error && v[0].content.contains("Started one, two-parts.")
            )));
        } else {
            let err = result.unwrap_err().to_string();
            assert!(err.contains("launch") && err.contains("unique"), "{err}");
            assert_eq!(model.attempts.load(Ordering::SeqCst), 2);
            assert!(session.posts.is_empty());
        }
    }
    Ok(())
}
