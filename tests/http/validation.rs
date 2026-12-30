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
