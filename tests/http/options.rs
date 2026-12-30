use super::*;

#[tokio::test]
async fn one_step_tool_selection_and_token_cap_do_not_leak_into_future_steps() {
    for api in [Api::OpenAi, Api::Anthropic] {
        let (first, last) = if api == Api::OpenAi {
            (
                json!({"choices":[{"message":{"tool_calls":[{"id":"n","function":{"name":"lookup","arguments":"{}"}}]}}]}),
                json!({"choices":[{"message":{"content":"done"}}]}),
            )
        } else {
            (
                json!({"content":[{"type":"tool_use","id":"n","name":"lookup","input":{}}]}),
                json!({"content":[{"type":"text","text":"done"}]}),
            )
        };
        let (url, h) = server(vec![first.to_string(), last.to_string()]);
        let endpoint = Endpoint::new(api, url, None).unwrap();
        let mut driver = sdk::Driver::new(Arc::new(endpoint.model("m")), "research");
        driver
            .tools
            .register(Tool::new("lookup", "Find", json!({}), &[]), |_| async {
                Ok("found".into())
            })
            .unwrap();
        driver.user("query").unwrap();
        driver
            .step_with(StepOptions {
                require_tool: true,
                max_tokens: Some(384),
                ..Default::default()
            })
            .await
            .unwrap();
        driver
            .results(driver.tools.execute(driver.pending()).await)
            .unwrap();
        driver.step().await.unwrap();
        let req = h.join().unwrap();
        let choice = if api == Api::OpenAi {
            json!({"type":"function","function":{"name":"lookup"}})
        } else {
            json!({"type":"tool","name":"lookup"})
        };
        assert_eq!(req[0].1["tool_choice"], choice);
        assert_eq!(req[0].1["max_tokens"], 384);
        assert!(req[1].1.get("tool_choice").is_none());
        assert_eq!(req[1].1["max_tokens"], 8192);
    }
}
#[tokio::test]
async fn unsupported_tool_choice_is_downgraded_before_any_output() {
    let (url,h)=status_server(vec![
        (400,json!({"error":{"message":"tool_choice is unsupported"}}).to_string()),
        (200,json!({"choices":[{"message":{"tool_calls":[{"id":"a","function":{"name":"lookup","arguments":"{}"}}]}}]}).to_string()),
    ]);
    let mut endpoint = Endpoint::new(Api::OpenAi, url, None).unwrap();
    endpoint.set_max_tokens(256);
    let mut driver = sdk::Driver::new(Arc::new(endpoint.model("m")), "research");
    driver
        .tools
        .register(Tool::new("lookup", "Find", json!({}), &[]), |_| async {
            Ok("found".into())
        })
        .unwrap();
    driver.user("query").unwrap();
    let reply = driver
        .step_with(StepOptions {
            require_tool: true,
            max_tokens: Some(2048),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(reply.calls.len(), 1);
    let req = h.join().unwrap();
    assert_eq!(req[0].1["max_tokens"], 256);
    assert!(req[0].1.get("tool_choice").is_some());
    assert!(req[1].1.get("tool_choice").is_none());
    assert_eq!(req[0].1["messages"], req[1].1["messages"]);
}
