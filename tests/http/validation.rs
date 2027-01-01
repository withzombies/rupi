use super::*;

#[tokio::test]
async fn malformed_complete_batch_is_discarded_and_retried_once_before_any_write() {
    for recover in [true, false] {
        let temp = tempfile::tempdir().unwrap();
        let invalid = json!({"choices":[{"finish_reason":"tool_calls","message":{"tool_calls":[
            {"id":"one","function":{"name":"write","arguments":{"path":"must-not-run","content":"partial bundle"}}},
            {"id":"two","function":{"name":"edit","arguments":"{\"path\":"}}
        ]}}]});
        let second = if recover {
            json!({"choices":[{"message":{"content":"recovered"}}]})
        } else {
            invalid.clone()
        };
        let (url, server) = server(vec![invalid.to_string(), second.to_string()]);
        let ep = Endpoint::new(Api::OpenAi, url, None).unwrap();
        let mut agent = Agent::new(
            Arc::new(ep.model("test")),
            tools::Workspace::new(temp.path()).unwrap(),
        );
        agent.access = Access::Write;
        let result = agent
            .run(&mut Session::default(), "fix it", Mode::Chat)
            .await;
        assert!(!temp.path().join("must-not-run").exists());
        if recover {
            assert_eq!(result.unwrap(), "recovered");
        } else {
            assert!(
                result
                    .unwrap_err()
                    .to_string()
                    .contains("invalid arguments for edit")
            );
        }
        let requests = server.join().unwrap();
        let retry = requests[1].1["messages"].to_string();
        assert!(retry.contains("No tool") && !retry.contains("partial bundle"));
    }
}

#[tokio::test]
async fn merged_mistral_tool_names_discard_the_batch_and_request_a_single_call() {
    let first = sse(vec![
        json!({"choices":[{"delta":{"tool_calls":[
            {"index":0,"id":"a","function":{"name":"write","arguments":{"path":"unexpected","content":"invalid batch"}}},
            {"index":1,"id":"b","function":{"name":"git_diff -- file\"}[TOOL_"}}
        ]}}]}),
        json!({"choices":[{"delta":{"tool_calls":[
            {"index":1,"function":{"name":"CALLS]find","arguments":{"pattern":"*.rs"}}}
        ]},"finish_reason":"tool_calls"}]}),
    ]) + "data: [DONE]\n\n";
    let retry = json!({"choices":[{"message":{"tool_calls":[
        {"id":"one","function":{"name":"write","arguments":{"path":"example","content":"[TOOL_CALLS]"}}}
    ]}}]});
    let (url, server) = server(vec![
        first,
        retry.to_string(),
        json!({"choices":[{"message":{"content":"done"}}]}).to_string(),
    ]);
    let root = tempfile::tempdir().unwrap();
    let ep = Endpoint::new(Api::OpenAi, url, None).unwrap();
    let mut agent = Agent::new(
        Arc::new(ep.model("test")),
        tools::Workspace::new(root.path()).unwrap(),
    );
    agent.access = Access::Write;
    agent
        .run(&mut Session::default(), "write example", Mode::Chat)
        .await
        .unwrap();
    let requests = server.join().unwrap();
    assert!(!root.path().join("unexpected").exists());
    assert_eq!(
        std::fs::read_to_string(root.path().join("example")).unwrap(),
        "[TOOL_CALLS]"
    );
    let retry = requests[1].1["messages"].to_string();
    assert!(
        retry.contains("No tool") && retry.contains("one tool") && !retry.contains("[TOOL_CALLS]"),
        "{retry}"
    );
}

#[tokio::test]
async fn non_object_arguments_are_rejected_in_both_dialects() {
    for api in [Api::OpenAi, Api::Anthropic] {
        let response = match api {
            Api::OpenAi => json!({"choices":[{"message":{"tool_calls":[
                {"id":"bad","function":{"name":"ls","arguments":["src"]}}
            ]}}]}),
            Api::Anthropic => json!({"content":[
                {"type":"tool_use","name":"ls","id":"bad","input":["src"]}
            ]}),
        };
        let (url, server) = server(vec![response.to_string()]);
        let ep = Endpoint::new(api, url, None).unwrap();
        let mut driver = sdk::Driver::new(Arc::new(ep.model("test")), "");
        driver.user("list").unwrap();
        let error = driver.step().await.unwrap_err();
        assert!(error.to_string().contains("must be an object"));
        assert!(driver.pending().is_empty());
        assert_eq!(server.join().unwrap().len(), 1);
    }
}

#[tokio::test]
async fn each_read_in_a_batch_requires_its_own_path_and_can_be_corrected() {
    let reads = json!([
        {"id":"a","function":{"name":"read","arguments":{"path":"sample","limit":1}}},
        {"id":"b","function":{"name":"read","arguments":{"offset":2}}},
        {"id":"c","function":{"name":"read","arguments":{"path":null,"offset":3}}}
    ]);
    let (url, server) = server(vec![
        json!({"choices":[{"message":{"tool_calls":reads}}]}).to_string(),
        json!({"choices":[{"message":{"tool_calls":[
            {"id":"retry","function":{"name":"read","arguments":{"path":"sample","offset":2}}}
        ]}}]})
        .to_string(),
        json!({"choices":[{"message":{"content":"done"}}]}).to_string(),
    ]);
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(temp.path().join("sample"), "one\ntwo\nthree").unwrap();
    let ep = Endpoint::new(Api::OpenAi, url, None).unwrap();
    let agent = Agent::new(
        Arc::new(ep.model("test")),
        tools::Workspace::new(temp.path()).unwrap(),
    );
    let mut session = Session::default();
    agent
        .run(&mut session, "read sample", Mode::Chat)
        .await
        .unwrap();
    let requests = server.join().unwrap();
    let read = requests[0].1["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| &tool["function"])
        .find(|tool| tool["name"] == "read")
        .unwrap();
    assert_eq!(read["parameters"]["required"], json!(["path"]));
    let guidance = read["description"].as_str().unwrap();
    assert!(
        guidance.contains("path on every call") && guidance.contains("offset"),
        "{guidance}"
    );
    let Message::Results(results) = &session.messages[2] else {
        panic!()
    };
    assert!(!results[0].error);
    for r in &results[1..] {
        assert!(
            r.error && r.content.contains("path") && r.content.contains("every read"),
            "{r:?}"
        );
        assert!(!r.content.contains("two"));
        assert!(
            requests[1].1["messages"]
                .as_array()
                .unwrap()
                .iter()
                .any(|m| { m["tool_call_id"] == r.id && m["content"] == r.content })
        );
    }
    let Message::Results(retry) = &session.messages[4] else {
        panic!()
    };
    assert_eq!(retry[0].content, "two\nthree");
}

#[tokio::test]
async fn padded_read_keys_work_without_changing_literals_or_mutation_arguments() {
    let requests = json!([
        {"id":"a","function":{"name":"read","arguments":{"path":" sample "," offset":2,"limit":1}}},
        {"id":"b","function":{"name":"read","arguments":{" path":" sample ","offset":3,"limit ":1}}},
        {"id":"c","function":{"name":"write","arguments":{" path":"unintended","content":"no"}}},
        {"id":"d","function":{"name":"read","arguments":{" path":"other","path ":" sample "}}}
    ]);
    let (url, server) = server(vec![
        json!({"choices":[{"message":{"tool_calls":requests}}]}).to_string(),
        json!({"choices":[{"message":{"content":"done"}}]}).to_string(),
    ]);
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(temp.path().join(" sample "), "first\nsecond\nthird\nfourth").unwrap();
    let ep = Endpoint::new(Api::OpenAi, url, None).unwrap();
    let mut agent = Agent::new(
        Arc::new(ep.model("test")),
        tools::Workspace::new(temp.path()).unwrap(),
    );
    agent.access = Access::Write;
    let mut session = Session::default();
    agent
        .run(&mut session, "inspect", Mode::Chat)
        .await
        .unwrap();
    let Message::Results(results) = &session.messages[2] else {
        panic!()
    };
    assert_eq!(results[0].content, "second\n[continue with offset=3]");
    assert_eq!(results[1].content, "third\n[continue with offset=4]");
    assert!(results[2].error);
    assert!(results[3].error && results[3].content.contains("expected string path"));
    assert!(!temp.path().join("unintended").exists());
    let next = server.join().unwrap();
    let args = &next[1].1["messages"][2]["tool_calls"][0]["function"]["arguments"];
    assert_eq!(
        serde_json::from_str::<Value>(args.as_str().unwrap()).unwrap(),
        json!({"path":" sample ","offset":2,"limit":1})
    );
}

#[tokio::test]
async fn only_known_finish_reasons_complete_a_reply() -> anyhow::Result<()> {
    let write = json!({"tool_calls":[{"index":0,"id":"w","function":{"name":"write","arguments":"{\"path\":\"made\",\"content\":\"x\"}"}}]});
    for reason in [
        "insufficient_system_resource",
        "aborted",
        "abort",
        "repetition",
    ] {
        let dir = tempfile::tempdir()?;
        let stream = sse(vec![
            json!({"choices":[{"delta":write,"finish_reason":reason}]}),
        ]) + "data: [DONE]\n\n";
        let (base, server) = server(vec![stream]);
        let model = Endpoint::new(Api::OpenAi, base, None)?.model("test");
        let mut agent = Agent::new(Arc::new(model), tools::Workspace::new(dir.path())?);
        agent.access = Access::All;
        let result = agent
            .run(&mut Session::default(), "make it", Mode::Chat)
            .await;
        assert!(!dir.path().join("made").exists(), "{reason}");
        assert!(format!("{:#}", result.unwrap_err()).contains(reason));
        drop(server);
    }
    // An empty reason is not a finish. The stream ended early.
    let dir = tempfile::tempdir()?;
    let (base, server) = server(vec![sse(vec![
        json!({"choices":[{"delta":{"content":"half"},"finish_reason":""}]}),
    ])]);
    let model = Endpoint::new(Api::OpenAi, base, None)?.model("test");
    let agent = Agent::new(Arc::new(model), tools::Workspace::new(dir.path())?);
    let result = agent
        .run(&mut Session::default(), "explain", Mode::Chat)
        .await;
    assert!(format!("{:#}", result.unwrap_err()).contains("incomplete"));
    server.join().unwrap();
    Ok(())
}
