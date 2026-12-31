use super::*;
use std::time::Duration;

#[tokio::test]
async fn workflow_launch_keeps_dependencies_and_permissions_consistent() -> Result<()> {
    for (access, count) in [(Access::Write, 31), (Access::Read, 8), (Access::Write, 1)] {
        let d = tempfile::tempdir()?;
        std::fs::write(d.path().join("service.rs"), "fn service() {}")?;
        let mut a = agent(&d);
        a.workers = count;
        a.workflow = true;
        a.access = access;
        a.max_steps = 8;
        a.model = respond(move |r| {
            if r.agent != "lead" {
                assert!(!format!("{:?}", r.messages).contains("[Owned outputs]"));
                return Ok(say("checked"));
            }
            if r.tools.len() == 1 && r.tools[0].name == "subagent" {
                let Some(Message::User(hint)) = r.messages.last() else {
                    panic!()
                };
                let tool = &r.tools[0];
                let props = &tool.schema["properties"]["tasks"]["items"]["properties"];
                if access == Access::Read {
                    assert!(!tool.description.contains("inputs"));
                    assert!(props["inputs"].is_null() && props["outputs"].is_null());
                    assert!(!hint.contains("outputs"));
                } else if count > 1 {
                    assert!(hint.contains("31 workers") && hint.contains("outputs"));
                    assert!(hint.contains("inputs") && hint.contains("after"));
                    assert!(
                        hint.contains("unblocked") && hint.contains("own files"),
                        "{hint}"
                    );
                    assert!(
                        r.system.contains("while others investigate")
                            && r.system.contains("review-only")
                    );
                    assert!(r.system.contains("dependen") && !r.system.contains("serial tasks"));
                    assert!(!hint.contains("Use fewer workers when tasks depend"));
                } else {
                    assert!(hint.contains("one worker") && !hint.contains("inputs"));
                }
                return Ok(call(
                    "subagent",
                    json!({"tasks":[{"name":"smoke","task":"check"}]}),
                ));
            }
            if !format!("{:?}", r.messages).contains("Started smoke") {
                return Ok(call("read", json!({"path":"service.rs"})));
            }
            Ok(say("done"))
        });
        a.run(&mut Session::default(), "check the project", Mode::Swarm)
            .await?;
    }
    Ok(())
}

#[tokio::test]
async fn workflow_read_only_launch_rejects_hidden_file_claims() -> Result<()> {
    let d = tempfile::tempdir()?;
    let mut a = agent(&d);
    a.workflow = true;
    a.access = Access::Read;
    a.max_steps = 8;
    a.model = respond(|r| {
        assert_ne!(r.agent, "writer");
        if r.agent == "lead" && r.tools.len() == 1 && r.tools[0].name == "subagent" {
            if r.messages.len() == 1 {
                return Ok(call(
                    "subagent",
                    json!({"tasks":[{"name":"writer","task":"add","outputs":["lib.rs"]}]}),
                ));
            }
            assert!(format!("{:?}", r.messages).contains("read-only"));
            return Ok(call(
                "subagent",
                json!({"tasks":[{"name":"reader","task":"check"}]}),
            ));
        }
        Ok(say("done"))
    });
    a.run(&mut Session::default(), "inspect", Mode::Swarm)
        .await?;
    Ok(())
}

#[tokio::test]
async fn workflow_claim_is_effective_before_the_owners_first_write() -> Result<()> {
    let d = tempfile::tempdir()?;
    let mut a = agent(&d);
    a.workflow = true;
    a.workers = 2;
    a.access = Access::Write;
    a.max_steps = 10;
    a.model = respond(|r| {
        let h = format!("{:?}", r.messages);
        match r.agent {
            "lead" if !h.contains("Started peer") => Ok(call(
                "subagent",
                json!({"tasks":[
                    {"name":"peer","task":"check inputs"},
                    {"name":"owner","task":"add module","outputs":["./module.rs"],"after":["peer"]}
                ]}),
            )),
            "peer" if !r.messages.iter().any(|m| matches!(m, Message::Results(_))) => {
                Ok(call("write", json!({"path":"module.rs","content":"wrong"})))
            }
            "peer" => {
                assert!(h.contains("owned by owner"), "{h}");
                Ok(say("checked"))
            }
            "owner" if !h.contains("Wrote") => {
                Ok(call("write", json!({"path":"module.rs","content":"right"})))
            }
            "owner" => Ok(say("implemented")),
            "lead" => Ok(say("done")),
            _ => panic!(),
        }
    });
    a.run(&mut Session::default(), "build", Mode::Swarm).await?;
    assert_eq!(
        std::fs::read_to_string(d.path().join("module.rs"))?,
        "right"
    );
    Ok(())
}

#[tokio::test]
async fn workflow_releases_tests_on_write_and_integrates_both_reports() -> Result<()> {
    #[derive(Default)]
    struct ModelPair(tokio::sync::Notify);
    #[async_trait::async_trait]
    impl Model for ModelPair {
        async fn complete(&self, r: Request<'_>) -> Result<Reply> {
            let h = format!("{:?}", r.messages);
            match r.agent {
                "api" if h.contains("Wrote") => {
                    self.0.notified().await;
                    Ok(say("api complete"))
                }
                "api" => Ok(call(
                    "write",
                    json!({"path":"api.rs","content":"pub fn add() {}"}),
                )),
                "test" => {
                    assert!(h.contains("api.rs changed") || h.contains("[Inputs]"));
                    self.0.notify_one();
                    Ok(say("test complete"))
                }
                "join" => {
                    assert!(h.contains("api complete") && h.contains("test complete"));
                    Ok(say("compiled"))
                }
                "lead" if !h.contains("Started api") => {
                    let tool = r.tools.iter().find(|t| t.name == "subagent").unwrap();
                    let props = &tool.schema["properties"]["tasks"]["items"]["properties"];
                    assert!(props["inputs"].is_object() && props["after"].is_object());
                    Ok(call(
                        "subagent",
                        json!({"tasks":[
                            {"name":"join","task":"check","after":["api","test"]},
                            {"name":"test","task":"cover","inputs":["api.rs"]},
                            {"name":"api","task":"create","outputs":["api.rs"]}
                        ]}),
                    ))
                }
                "lead" if h.contains("Report: compiled") => Ok(say("done")),
                "lead" => Ok(call("board", json!({"wait":5}))),
                _ => panic!("unexpected worker"),
            }
        }
    }
    let d = tempfile::tempdir()?;
    let mut a = agent(&d);
    a.workflow = true;
    a.workers = 3;
    a.max_steps = 24;
    a.access = Access::Write;
    a.model = Arc::new(ModelPair::default());
    let result = tokio::time::timeout(
        Duration::from_secs(4),
        a.run(&mut Session::default(), "build", Mode::Swarm),
    )
    .await??;
    assert_eq!(result, "done");
    Ok(())
}

#[tokio::test]
async fn workflow_propagates_missing_files_without_stranding_the_lead() -> Result<()> {
    let d = tempfile::tempdir()?;
    let mut a = agent(&d);
    a.workflow = true;
    a.workers = 4;
    a.max_steps = 24;
    a.access = Access::Write;
    a.model = respond(|r| {
        let h = format!("{:?}", r.messages);
        match r.agent {
            "api" => Ok(say("nothing changed")),
            "peer" => Ok(say("unrelated finished")),
            "lead" if !h.contains("Started api") => Ok(call(
                "subagent",
                json!({"tasks":[
                    {"name":"api","task":"create","outputs":["api.rs"]},
                    {"name":"test","task":"cover","inputs":["api.rs"]},
                    {"name":"docs","task":"explain","after":["test"]},
                    {"name":"peer","task":"review"}
                ]}),
            )),
            "lead" if h.contains("Skipped test, docs") && h.contains("unrelated finished") => {
                Ok(say("done"))
            }
            "lead" => Ok(call("board", json!({"wait":5}))),
            _ => panic!("unexpected worker"),
        }
    });
    let result = tokio::time::timeout(
        Duration::from_secs(4),
        a.run(&mut Session::default(), "build", Mode::Swarm),
    )
    .await??;
    assert_eq!(result, "done");
    Ok(())
}
