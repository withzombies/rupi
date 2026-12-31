use super::*;
use std::time::Duration;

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
