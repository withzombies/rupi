use super::*;

#[test]
fn reasoning_effort_is_transport_specific_and_superalloy_discovers_vision() {
    let nemo = "mistralai/mistral5-nemochonk-nano-95b-a7b";
    for (api, effort, model, expected) in [
        ("openai", None, nemo, Some("low")),
        ("openai", Some("none"), nemo, Some("none")),
        ("openai", Some("high"), nemo, Some("high")),
        ("openai", Some("default"), nemo, None),
        ("openai", None, "other", None),
        ("anthropic", Some("low"), "other", Some("low")),
        ("anthropic", Some("none"), "other", None),
    ] {
        let (base,h)=server(vec![
            json!({"data":[{"id":model,"owned_by":"superalloy","superalloy":{"input_modalities":["text","image"]}}]}).to_string(),
            json!({"choices":[{"message":{"content":"done"}}],"content":[{"type":"text","text":"done"}]}).to_string(),
        ]);
        let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_rupi"));
        cmd.args(["--base-url", &base, "--api", api, "-p", "hi"]);
        if let Some(level) = effort {
            cmd.args(["--effort", level]);
        }
        let result = cmd.output().unwrap();
        assert!(result.status.success(), "{:?}", result);
        let req = h.join().unwrap();
        let v = &req[1].1;
        assert_eq!(
            v["reasoning_effort"].as_str(),
            if api == "openai" { expected } else { None }
        );
        assert_eq!(
            v["output_config"]["effort"].as_str(),
            if api == "anthropic" { expected } else { None }
        );
        if expected.is_none() {
            assert!(v.get("reasoning_effort").is_none());
        }
        if api == "anthropic" && effort == Some("none") {
            assert_eq!(v["thinking"], json!({"type":"disabled"}));
        }
    }
    let (base, h) = server(vec![
        json!({"data":[{"id":nemo,"superalloy":{"input_modalities":["text","image"]}}]})
            .to_string(),
    ]);
    let result = std::process::Command::new(env!("CARGO_BIN_EXE_rupi"))
        .args(["--base-url", &base, "--models"])
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&result.stdout).contains("vision"));
    h.join().unwrap();
}

#[tokio::test]
async fn superalloy_takes_a_shortcut_only_for_automatic_named_tool_choice() {
    for (effort, first, next, reject) in [
        (None, Some("none"), Some("low"), false),
        (None, Some("none"), Some("low"), true),
        (Some(Effort::Low), Some("low"), Some("low"), false),
        (Some(Effort::Default), None, None, false),
    ] {
        let mut replies = vec![
            (200, json!({"data":[{"id":"nemochonk","owned_by":"superalloy"}]}).to_string()),
            (200, json!({"choices":[{"message":{"tool_calls":[{"id":"a","function":{"name":"assign","arguments":"{}"}}]}}]}).to_string()),
            (200, json!({"choices":[{"message":{"content":"finished"}}]}).to_string()),
        ];
        if reject {
            replies.insert(1, (422, "unsupported reasoning_effort none".into()));
        }
        let (url, h) = status_server(replies);
        let mut config = discovery::Config::default();
        let mut endpoint = Endpoint::new(Api::OpenAi, url, None).unwrap();
        endpoint.effort = effort;
        config.providers.insert("custom".into(), endpoint);
        let catalog = config.discover().await;
        let c = &catalog.models[0];
        let mut driver = sdk::Driver::new(Arc::new(c.endpoint.model(&c.id)), "lead");
        driver
            .tools
            .register(Tool::new("assign", "assign", json!({}), &[]), |_| async {
                Ok("assigned".into())
            })
            .unwrap();
        driver.user("ask").unwrap();
        driver
            .step_with(StepOptions {
                require_tool: true,
                max_tokens: Some(2048),
                ..Default::default()
            })
            .await
            .unwrap();
        driver
            .results(driver.tools.execute(driver.pending()).await)
            .unwrap();
        driver.step().await.unwrap();
        let req = h.join().unwrap();
        assert_eq!(req[1].1["reasoning_effort"].as_str(), first);
        assert_eq!(req[2].1["reasoning_effort"].as_str(), next);
        if reject {
            assert_eq!(req[1].1["tool_choice"], req[2].1["tool_choice"]);
            assert_eq!(req[3].1["reasoning_effort"], "low");
        }
    }
}

#[tokio::test]
async fn reasoning_without_an_answer_retries_directly_once_on_automatic_nemo_only() {
    let nemo = "nemochonk";
    let thought_only = "internal-only";
    for (id, effort, thought, reject, ordinary, retry) in [
        (nemo, None, thought_only, false, Some("low"), Some("none")),
        (nemo, None, thought_only, true, Some("low"), Some("none")),
        (nemo, None, "", false, Some("low"), Some("low")),
        (
            nemo,
            Some(Effort::Low),
            thought_only,
            false,
            Some("low"),
            Some("low"),
        ),
        (nemo, Some(Effort::Default), thought_only, false, None, None),
        ("other", None, thought_only, false, None, None),
    ] {
        let mut responses = vec![
            (
                200,
                json!({"data":[{"id":id,"owned_by":"superalloy"}]}).to_string(),
            ),
            (
                200,
                sse(vec![
                    json!({"choices":[{"delta":{"reasoning_content":thought}}]}),
                    json!({"choices":[{"delta":{},"finish_reason":"stop"}]}),
                ]) + "data: [DONE]\n\n",
            ),
            (
                200,
                json!({"choices":[{"message":{"tool_calls":[{"id":"w","function":{
                    "name":"write","arguments":{"path":"result","content":"done"}
                }}]}}]})
                .to_string(),
            ),
            (
                200,
                json!({"choices":[{"message":{"content":"written"}}]}).to_string(),
            ),
        ];
        if reject {
            responses.insert(2, (400, "unsupported reasoning_effort none".into()));
        }
        let (base, server) = status_server(responses);
        let mut config = discovery::Config::default();
        let mut ep = Endpoint::new(Api::OpenAi, base, None).unwrap();
        ep.effort = effort;
        config.providers.insert("fixture".into(), ep);
        let catalog = config.discover().await;
        let choice = &catalog.models[0];
        let d = tempfile::tempdir().unwrap();
        let mut agent = Agent::new(
            Arc::new(choice.endpoint.model(&choice.id)),
            tools::Workspace::new(d.path()).unwrap(),
        );
        agent.access = Access::Write;
        let answer = agent
            .run(&mut Session::default(), "make a file", Mode::Chat)
            .await
            .unwrap();
        assert_eq!(answer, "written");
        assert_eq!(
            std::fs::read_to_string(d.path().join("result")).unwrap(),
            "done"
        );
        let requests = server.join().unwrap();
        let body = |i: usize| &requests[i].1;
        assert_eq!(body(1)["reasoning_effort"].as_str(), ordinary);
        assert_eq!(body(2)["reasoning_effort"].as_str(), retry);
        assert_eq!(body(2)["max_tokens"], body(1)["max_tokens"]);
        assert_eq!(body(2)["tools"], body(1)["tools"]);
        assert!(body(2).get("tool_choice").is_none());
        assert!(!body(2).to_string().contains("internal-only"));
        if reject {
            assert_eq!(body(3)["reasoning_effort"], "low");
            assert_eq!(body(3)["messages"], body(2)["messages"]);
        }
        assert_eq!(
            requests.last().unwrap().1["reasoning_effort"].as_str(),
            ordinary
        );
    }
}

#[tokio::test]
async fn anthropic_thinking_returns_unchanged_with_tool_results() -> anyhow::Result<()> {
    let content = json!([
        {"type":"thinking","thinking":"look first","signature":"sig-1"},
        {"type":"redacted_thinking","data":"opaque"},
        {"type":"text","text":"Checking."},
        {"type":"thinking","thinking":"then list","signature":"sig-2"},
        {"type":"tool_use","id":"t","name":"ls","input":{"path":"."}}
    ]);
    let stream = sse(vec![
        json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":"","signature":""}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"look "}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"first"}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"sig-1"}}),
        json!({"type":"content_block_start","index":1,"content_block":{"type":"redacted_thinking","data":"opaque"}}),
        json!({"type":"content_block_start","index":2,"content_block":{"type":"text","text":""}}),
        json!({"type":"content_block_delta","index":2,"delta":{"type":"text_delta","text":"Checking."}}),
        json!({"type":"content_block_start","index":3,"content_block":{"type":"thinking","thinking":"then list","signature":""}}),
        json!({"type":"content_block_delta","index":3,"delta":{"type":"signature_delta","signature":"sig-2"}}),
        json!({"type":"content_block_start","index":4,"content_block":{"type":"tool_use","id":"t","name":"ls","input":{}}}),
        json!({"type":"content_block_delta","index":4,"delta":{"type":"input_json_delta","partial_json":"{\"path\":\".\"}"}}),
        json!({"type":"message_delta","delta":{"stop_reason":"tool_use"}}),
        json!({"type":"message_stop"}),
    ]);
    let done = json!({"content":[{"type":"text","text":"done"}],"stop_reason":"end_turn"});
    for first in [stream, json!({"content":content}).to_string()] {
        let dir = tempfile::tempdir()?;
        let (base, server) = server(vec![first, done.to_string(), done.to_string()]);
        let endpoint = Endpoint::new(Api::Anthropic, base, None)?;
        let workspace = tools::Workspace::new(dir.path())?;
        let mut session = Session::default();
        let mut agent = Agent::new(Arc::new(endpoint.model("m")), workspace);
        agent.run(&mut session, "list", Mode::Chat).await?;
        // A signature belongs to the model that wrote it.
        agent.model = Arc::new(endpoint.model("other"));
        agent.run(&mut session, "again", Mode::Chat).await?;
        let requests = server.join().unwrap();
        assert_eq!(requests[1].1["messages"][1]["content"], content);
        let switched = &requests[2].1["messages"][1]["content"];
        assert_eq!(*switched, json!([content[2], content[4]]));
    }
    Ok(())
}
