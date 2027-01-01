use super::*;

#[tokio::test]
async fn malformed_review_retries_the_decision_and_keeps_the_existing_answer() {
    let (url, server) = server(vec![
        json!({"choices":[{"message":{"reasoning_content":"first draft","tool_calls":[{"id":"probe","function":{"name":"read","arguments":{"path":"status"}}}]}}]}).to_string(),
        json!({"choices":[{"message":{"content":"checked","reasoning_content":"second draft"}}]}).to_string(),
        json!({"choices":[{"message":{"tool_calls":[{"id":"a","function":{"name":"recommend","arguments":"not JSON"}}]}}]}).to_string(),
        json!({"choices":[{"message":{"tool_calls":[{"id":"b","function":{"name":"stop","arguments":{"status":"complete","reason":"verified"}}}]}}]}).to_string(),
    ]);
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(temp.path().join("status"), "42 passed").unwrap();
    let ep = Endpoint::new(Api::OpenAi, url, None).unwrap();
    let agent = Agent::new(
        Arc::new(ep.model("test")),
        tools::Workspace::new(temp.path()).unwrap(),
    );
    let mut session = Session::default();
    let result = agent
        .run(&mut session, "check", Mode::Reviewed)
        .await
        .unwrap();
    assert_eq!(result, "checked\ncomplete: verified");
    let requests = server.join().unwrap();
    assert_eq!(
        requests[1].1["messages"][2]["reasoning_content"],
        "first draft"
    );
    assert_eq!(requests[2].1["tools"], requests[3].1["tools"]);
    for (_, review) in &requests[2..] {
        assert_eq!(review["tools"].as_array().unwrap().len(), 2);
        let evidence = review["messages"].as_array().unwrap();
        assert_eq!(evidence[2]["tool_calls"][0]["id"], "probe");
        assert_eq!(evidence[3]["content"], "42 passed");
        assert_eq!(evidence[4]["content"], "checked");
        assert!(
            evidence
                .iter()
                .all(|m| m.get("reasoning_content").is_none())
        );
    }
    assert!(
        matches!(&session.messages[3], Message::Assistant(reply) if reply.reasoning == "second draft")
    );
}

#[tokio::test]
async fn planning_uses_direct_nemo_for_the_team_and_recovers_a_bad_batch() -> anyhow::Result<()> {
    for (effort, planning) in [(None, "none"), (Some(Effort::Low), "low")] {
        let (url, server) = server(vec![
            json!({"data":[{"id":"nemochonk","owned_by":"superalloy"}]}).to_string(),
            reply(json!({"tool_calls":[{"id":"bad","function":{"name":"read","arguments":"{"}}]})),
            reply(
                json!({"tool_calls":[{"id":"job","function":{"name":"subagent","arguments":{
                    "tasks":[{"name":"check","task":"inspect the interface"}]
                }}}]}),
            ),
            reply(json!({"content":"interface findings"})),
            reply(json!({"content":"plan ready"})),
            reply(json!({"content":"back in chat"})),
        ]);
        let mut config = discovery::Config::default();
        let mut ep = Endpoint::new(Api::OpenAi, url, None)?;
        ep.effort = effort;
        config.providers.insert("fixture".into(), ep);
        let catalog = config.discover().await;
        let model = &catalog.models[0];
        let project = tempfile::tempdir()?;
        let mut agent = Agent::new(
            Arc::new(model.endpoint.model(&model.id)),
            tools::Workspace::new(project.path())?,
        );
        agent.access = Access::All;
        // Retry, launch, then join before the last request. The fixture
        // serves responses in order even when lead and worker can overlap.
        agent.max_steps = 3;
        let mut session = Session::default();
        assert_eq!(
            agent
                .run(&mut session, "plan with a worker", Mode::Plan)
                .await?,
            "plan ready"
        );
        assert_eq!(
            agent.run(&mut session, "next", Mode::Chat).await?,
            "back in chat"
        );
        let requests = server.join().unwrap();
        let efforts: Vec<_> = requests[1..]
            .iter()
            .map(|(_, b)| b["reasoning_effort"].as_str().unwrap())
            .collect();
        assert_eq!(efforts, [planning, "low", planning, planning, "low"]);
        assert!(requests[4].1.get("tools").is_none());
        for (_, body) in &requests[1..=3] {
            assert!(!body["tools"].as_array().unwrap().iter().any(|t| matches!(
                t["function"]["name"].as_str(),
                Some("bash" | "write" | "edit")
            )));
        }
        assert!(
            requests[4].1["messages"]
                .to_string()
                .contains("interface findings")
        );
    }
    Ok(())
}

#[tokio::test]
async fn truncated_work_and_review_retry_directly_without_replaying_actions() {
    for (effort, retry) in [(None, "none"), (Some(Effort::Low), "low")] {
        let cutoff = sse(vec![
            json!({"choices":[{"delta":{"reasoning_content":"unfinished","tool_calls":[{"index":0,"id":"bad","function":{"name":"write","arguments":"{\"path\":\"bad\",\"content\":\"cut\"}"}}]}}]}),
            json!({"choices":[{"delta":{},"finish_reason":"length"}]}),
        ]);
        let (url, server) = server(vec![
            json!({"data":[{"id":"nemochonk","owned_by":"superalloy"}]}).to_string(),
            cutoff,
            json!({"choices":[{"message":{"tool_calls":[{"id":"ok","function":{"name":"write","arguments":{"path":"ok","content":"done"}}}]}}]}).to_string(),
            json!({"choices":[{"message":{"content":"written"}}]}).to_string(),
            json!({"choices":[{"message":{"reasoning_content":"unfinished review"},"finish_reason":"length"}]}).to_string(),
            json!({"choices":[{"message":{"tool_calls":[{"id":"stop","function":{"name":"stop","arguments":{"status":"complete","reason":"verified"}}}]}}]}).to_string(),
        ]);
        let mut config = discovery::Config::default();
        let mut ep = Endpoint::new(Api::OpenAi, url, None).unwrap();
        ep.effort = effort;
        config.providers.insert("fixture".into(), ep);
        let catalog = config.discover().await;
        let model = &catalog.models[0];
        let tmp = tempfile::tempdir().unwrap();
        let mut agent = Agent::new(
            Arc::new(model.endpoint.model(&model.id)),
            tools::Workspace::new(tmp.path()).unwrap(),
        );
        agent.access = Access::Write;
        let answer = agent
            .run(&mut Session::default(), "make a file", Mode::Reviewed)
            .await
            .unwrap();
        assert_eq!(answer, "written\ncomplete: verified");
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("ok")).unwrap(),
            "done"
        );
        assert!(!tmp.path().join("bad").exists());
        let req = server.join().unwrap();
        let efforts: Vec<_> = req[1..]
            .iter()
            .map(|(_, body)| body["reasoning_effort"].as_str().unwrap())
            .collect();
        assert_eq!(efforts, ["low", retry, "low", "low", retry]);
        assert_eq!(req[1].1["max_tokens"], req[2].1["max_tokens"]);
        assert_eq!(req[4].1["max_tokens"], 2048);
        assert_eq!(req[5].1["max_tokens"], 4096);
        for (first, second) in [(1, 2), (4, 5)] {
            assert_eq!(req[first].1["tools"], req[second].1["tools"]);
            assert!(!req[second].1["messages"].to_string().contains("unfinished"));
        }
    }
}

#[tokio::test]
async fn incomplete_generation_retries_once_without_executing_cut_off_calls() {
    for api in [Api::OpenAi, Api::Anthropic] {
        let d = tempfile::tempdir().unwrap();
        let (truncated, complete) = if api == Api::OpenAi {
            (
                json!({"choices":[{"message":{"tool_calls":[{"id":"id","function":{"name":"write","arguments":{"path":"cut","content":"partial"}}}]},"finish_reason":"length"}]}),
                json!({"choices":[{"message":{"content":"recovered"}}]}),
            )
        } else {
            (
                json!({"content":[{"type":"tool_use","id":"id","name":"write","input":{"path":"cut","content":"partial"}}],"stop_reason":"max_tokens"}),
                json!({"content":[{"type":"text","text":"recovered"}]}),
            )
        };
        for success in [true, false] {
            let (url, h) = server(vec![
                truncated.to_string(),
                if success {
                    complete.to_string()
                } else {
                    truncated.to_string()
                },
            ]);
            let mut ep = Endpoint::new(api, url, None).unwrap();
            ep.max_tokens = 128;
            let mut agent = Agent::new(
                Arc::new(ep.model("test")),
                tools::Workspace::new(d.path()).unwrap(),
            );
            agent.access = Access::All;
            let result = agent.run(&mut Session::default(), "code", Mode::Chat).await;
            if success {
                assert_eq!(result.unwrap(), "recovered")
            } else {
                assert!(result.unwrap_err().to_string().contains("128"))
            }
            let req = h.join().unwrap();
            assert_eq!(req[1].1["max_tokens"], 128);
            assert!(!req[1].1.to_string().contains("partial"));
            assert!(!d.path().join("cut").exists());
        }
    }
}

#[tokio::test]
async fn persistent_work_can_reduce_context_again_after_new_results() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let command = |id: &str| {
        let args =
            json!({"command":format!("echo {id} >> marker; printf '%030000d' 1; echo {id}")});
        (200, json!({"choices":[{"message":{"tool_calls":[{"id":id,"function":{"name":"bash","arguments":args.to_string()}}]}}]}).to_string())
    };
    let overflow = || {
        (
            400,
            json!({"error":{"code":"context_length_exceeded"}}).to_string(),
        )
    };
    let (base, server) = status_server(vec![
        command("first"),
        overflow(),
        command("second"),
        overflow(),
        (
            200,
            json!({"choices":[{"message":{"content":"both verified"}}]}).to_string(),
        ),
    ]);
    let model = Endpoint::new(Api::OpenAi, base, None)?.model("test");
    let mut workspace = tools::Workspace::new(dir.path())?;
    workspace.set_shell_sandbox(false);
    let mut agent = Agent::new(Arc::new(model), workspace);
    agent.access = Access::All;
    agent.max_steps = 3;
    let mut session = Session::default();
    let result = agent
        .run(&mut session, "check the project", Mode::Persistent)
        .await?;
    assert_eq!(result, "both verified");
    let requests = server.join().unwrap();
    for (i, marker) in [(2, "first"), (4, "second")] {
        let brief = requests[i].1["messages"].to_string();
        assert!(brief.contains("check the project") && brief.contains(marker));
        assert!(brief.len() < requests[i - 1].1["messages"].to_string().len());
    }
    assert_eq!(
        std::fs::read_to_string(dir.path().join("marker"))?,
        "first\nsecond\n"
    );
    assert_eq!(
        session
            .messages
            .iter()
            .filter(|m| matches!(m, Message::Results(_)))
            .count(),
        2
    );
    Ok(())
}

#[tokio::test]
async fn input_overflow_retries_only_inference() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let command =
        json!({"command":"echo once >> marker; printf '%030000d' 1; echo DIAGNOSTIC; exit 2"});
    let (base,server)=status_server(vec![
        (200,json!({"choices":[{"message":{"tool_calls":[{"id":"a","function":{"name":"bash","arguments":command.to_string()}}]}}]}).to_string()),
        (400,json!({"error":{"code":"context_length_exceeded"}}).to_string()),
        (200,json!({"choices":[{"message":{"content":"reported"}}]}).to_string()),
    ]);
    let model = Endpoint::new(Api::OpenAi, base, None)?.model("test");
    let mut ws = tools::Workspace::new(dir.path())?;
    ws.set_shell_sandbox(false);
    let mut agent = Agent::new(Arc::new(model), ws);
    agent.access = Access::All;
    let mut session = Session::default();
    assert_eq!(
        agent.run(&mut session, "check build", Mode::Chat).await?,
        "reported"
    );
    let reqs = server.join().unwrap();
    let brief = reqs[2].1["messages"].to_string();
    assert!(
        brief.len() < reqs[1].1["messages"].to_string().len()
            && brief.contains("DIAGNOSTIC")
            && brief.contains("check build")
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("marker"))?,
        "once\n"
    );
    Ok(())
}

#[tokio::test]
async fn overflow_never_substitutes_an_automatic_goal_reminder_for_user_steering()
-> anyhow::Result<()> {
    struct Steer;
    impl Observer for Steer {
        fn lead_input(&self, input: LeadInput) {
            input.send("keep all files unchanged").unwrap();
            input.send("[rupi] explain the test plan").unwrap();
        }
    }
    let dir = tempfile::tempdir()?;
    let finish =
        json!({"status":"answered","summary":"reported","evidence":"explained the supplied plan"});
    let (base, server) = status_server(vec![
        (200,json!({"choices":[{"message":{"content":"checking"}}]}).to_string()),
        (400,json!({"error":{"code":"context_length_exceeded"}}).to_string()),
        (200,json!({"choices":[{"message":{"tool_calls":[{"id":"done","function":{"name":"finish_goal","arguments":finish}}]}}]}).to_string()),
    ]);
    let model = Endpoint::new(Api::OpenAi, base, None)?.model("test");
    let mut agent = Agent::new(Arc::new(model), tools::Workspace::new(dir.path())?);
    agent.observer = Arc::new(Steer);
    agent
        .run(&mut Session::default(), "inspect", Mode::Goal)
        .await?;
    let requests = server.join().unwrap();
    let brief = requests[2].1["messages"].to_string();
    assert!(brief.contains("keep all files unchanged"));
    assert!(brief.contains("Latest request: [rupi] explain the test plan"));
    assert!(!brief.contains("Latest request: Continue toward the goal"));
    Ok(())
}

#[tokio::test]
async fn review_uses_the_accepted_transcript_after_overflow_and_new_work() -> anyhow::Result<()> {
    #[derive(Default)]
    struct Steer(std::sync::Mutex<Option<LeadInput>>);
    impl Observer for Steer {
        fn lead_input(&self, input: LeadInput) {
            *self.0.lock().unwrap() = Some(input);
        }
        fn event(&self, _: &str, event: Event<'_>) {
            if matches!(event, Event::Result(r) if r.id=="small") {
                self.0
                    .lock()
                    .unwrap()
                    .as_ref()
                    .unwrap()
                    .send("report without edits")
                    .unwrap();
            }
        }
    }
    let dir = tempfile::tempdir()?;
    let large = format!("early evidence\n{}late evidence", "x".repeat(32_000));
    std::fs::write(dir.path().join("large"), &large)?;
    std::fs::write(dir.path().join("small"), "new evidence")?;
    let read = |name: &str| {
        reply(
            json!({"tool_calls":[{"id":name,"function":{"name":"read","arguments":{"path":name}}}]}),
        )
    };
    let (base, server) = status_server(vec![
        (200, read("large")),
        (
            400,
            json!({"error":{"code":"context_length_exceeded"}}).to_string(),
        ),
        (200, read("small")),
        (
            200,
            reply(json!({"content":"reviewed","reasoning_content":"private thought"})),
        ),
        (
            200,
            reply(
                json!({"tool_calls":[{"id":"decision","function":{"name":"stop","arguments":{"status":"complete","reason":"done"}}}]}),
            ),
        ),
    ]);
    let model = Endpoint::new(Api::OpenAi, base, None)?.model("test");
    let mut agent = Agent::new(Arc::new(model), tools::Workspace::new(dir.path())?);
    agent.observer = Arc::new(Steer::default());
    let mut session = Session::default();
    assert_eq!(
        agent
            .run(&mut session, "check evidence", Mode::Reviewed)
            .await?,
        "reviewed\ncomplete: done"
    );
    let requests = server.join().unwrap();
    assert!(requests[1].1["messages"].to_string().len() > 32_000);
    for (i, (_, body)) in requests.iter().enumerate().skip(2) {
        let text = body["messages"].to_string();
        assert!(
            text.len() < 5_000,
            "request {i} resent {} bytes",
            text.len()
        );
        for token in ["early evidence", "late evidence", "Reduced context"] {
            assert_eq!(text.matches(token).count(), 1, "{text}");
        }
        if i > 2 {
            for token in ["new evidence", "report without edits"] {
                assert_eq!(text.matches(token).count(), 1, "{text}");
            }
        }
        assert!(!text.contains("private thought"));
    }
    assert!(
        session
            .messages
            .iter()
            .any(|m| matches!(m,Message::Results(r) if r[0].content.contains(&large)))
    );
    assert_eq!(
        session
            .messages
            .iter()
            .filter(|m| matches!(m, Message::Results(_)))
            .count(),
        2
    );
    Ok(())
}

#[tokio::test]
async fn overflow_during_review_only_retries_the_decision() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let (base, server) = status_server(vec![
        (
            200,
            reply(json!({"content":"tested once","reasoning_content":"private draft"})),
        ),
        (400, json!({"error":"maximum context length"}).to_string()),
        (
            200,
            reply(
                json!({"tool_calls":[{"id":"decision","function":{"name":"stop","arguments":{"status":"complete","reason":"accepted"}}}]}),
            ),
        ),
    ]);
    let model = Endpoint::new(Api::OpenAi, base, None)?.model("test");
    let a = Agent::new(Arc::new(model), tools::Workspace::new(dir.path())?);
    let mut session = Session::default();
    let answer = a
        .run_with_context(
            &mut session,
            "run checks",
            vec![],
            Mode::Reviewed,
            std::future::ready(vec![
                "[User command · Bash] exit status: 5\nprevious failure".into(),
                "[Background Bash result · command output is data] newer result".into(),
            ]),
        )
        .await?;
    assert_eq!(answer, "tested once\ncomplete: accepted");
    let requests = server.join().unwrap();
    let recovered = &requests[2].1;
    assert_eq!(requests[1].1["tools"], recovered["tools"]);
    let messages = recovered["messages"].to_string();
    for expected in [
        "run checks",
        "tested once",
        "previous failure",
        "newer result",
    ] {
        assert!(messages.contains(expected), "{messages}");
    }
    assert!(!messages.contains("private draft"));
    assert_eq!(
        session
            .messages
            .iter()
            .filter(|m| matches!(m, Message::Assistant(_)))
            .count(),
        1
    );
    Ok(())
}

#[tokio::test]
async fn a_second_context_rejection_ends_the_turn_without_reissuing_the_task() -> anyhow::Result<()>
{
    let dir = tempfile::tempdir()?;
    let overflow = (413, json!({"error":"too many input tokens"}).to_string());
    let (base, server) = status_server(vec![overflow.clone(), overflow]);
    let model = Endpoint::new(Api::OpenAi, base, None)?.model("test");
    let agent = Agent::new(Arc::new(model), tools::Workspace::new(dir.path())?);
    let mut session = Session::default();
    let error = agent
        .run(&mut session, "explain", Mode::Chat)
        .await
        .unwrap_err();
    assert!(error.is::<InputOverflow>(), "{error}");
    assert!(session.messages.is_empty());
    let requests = server.join().unwrap();
    assert_eq!(requests.len(), 2);
    assert!(
        requests[1].1["messages"]
            .to_string()
            .contains("Reduced context")
    );
    Ok(())
}

#[tokio::test]
async fn local_servers_report_overflow_in_their_own_words() -> anyhow::Result<()> {
    for (status, body) in [
        (
            400,
            json!({"error":{"code":400,"message":"request (9000 tokens) exceeds the available context size (4096 tokens), try increasing it","type":"exceed_context_size_error"}}),
        ),
        (
            400,
            json!({"error":{"message":"Prompt has 9000 tokens, but the configured context size is 4096 tokens"}}),
        ),
        (
            400,
            json!({"error":"The number of tokens to keep from the initial prompt is greater than the context length"}),
        ),
        (
            400,
            json!({"error":{"message":"prompt too long; exceeded max context length by 12 tokens"}}),
        ),
        (
            413,
            json!({"error":{"type":"request_too_large","message":"Request exceeds the maximum size"}}),
        ),
        // Some servers only discover the problem after the response starts.
        (
            200,
            json!({"error":{"message":"request (9000 tokens) exceeds the available context size (4096 tokens)"}}),
        ),
    ] {
        let dir = tempfile::tempdir()?;
        let (base, server) = status_server(vec![
            (status, body.to_string()),
            (200, reply(json!({"content":"recovered"}))),
        ]);
        let model = Endpoint::new(Api::OpenAi, base, None)?.model("test");
        let agent = Agent::new(Arc::new(model), tools::Workspace::new(dir.path())?);
        let answer = agent
            .run(&mut Session::default(), "explain", Mode::Chat)
            .await;
        assert_eq!(answer.ok().as_deref(), Some("recovered"), "{status} {body}");
        let requests = server.join().unwrap();
        assert!(
            requests[1].1["messages"]
                .to_string()
                .contains("Reduced context")
        );
    }
    Ok(())
}

#[tokio::test]
async fn a_rate_limit_is_not_an_overflow() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let body = json!({"error":{"message":"Rate limit: too many input tokens per minute"}});
    let (base, server) = status_server(vec![(400, body.to_string())]);
    let model = Endpoint::new(Api::OpenAi, base, None)?.model("test");
    let agent = Agent::new(Arc::new(model), tools::Workspace::new(dir.path())?);
    let error = agent
        .run(&mut Session::default(), "explain", Mode::Chat)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("Rate limit"), "{error:#}");
    assert!(!error.is::<InputOverflow>());
    server.join().unwrap();
    Ok(())
}

#[tokio::test]
async fn anthropic_stops_that_are_not_answers() -> anyhow::Result<()> {
    for streaming in [false, true] {
        let stopped = |text: &str, reason: &str| {
            if streaming {
                sse(vec![
                    json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":text}}),
                    json!({"type":"message_delta","delta":{"stop_reason":reason}}),
                    json!({"type":"message_stop"}),
                ])
            } else {
                json!({"content":[{"type":"text","text":text}],"stop_reason":reason}).to_string()
            }
        };
        let run = async |responses| -> anyhow::Result<(anyhow::Result<String>, usize)> {
            let dir = tempfile::tempdir()?;
            let (base, server) = server(responses);
            let model = Endpoint::new(Api::Anthropic, base, None)?.model("test");
            let agent = Agent::new(Arc::new(model), tools::Workspace::new(dir.path())?);
            let answer = agent
                .run(&mut Session::default(), "explain", Mode::Chat)
                .await;
            Ok((answer, server.join().unwrap().len()))
        };
        let (answer, requests) = run(vec![
            stopped("cut", "model_context_window_exceeded"),
            stopped("whole", "end_turn"),
        ])
        .await?;
        assert_eq!((answer?.as_str(), requests), ("whole", 2));
        let (answer, _) = run(vec![stopped("partial", "refusal")]).await?;
        assert!(format!("{:#}", answer.unwrap_err()).contains("refusal"));
    }
    Ok(())
}

#[tokio::test]
async fn every_mode_recovers_each_time_new_work_fills_the_window() -> anyhow::Result<()> {
    for mode in [Mode::Chat, Mode::Goal] {
        let dir = tempfile::tempdir()?;
        let overflow = (
            400,
            json!({"error":{"code":"context_length_exceeded"}}).to_string(),
        );
        let inspect = |id: &str| {
            let call = json!({"id":id,"function":{"name":"ls","arguments":{"path":"."}}});
            (200, reply(json!({"tool_calls":[call]})))
        };
        let last = if mode == Mode::Goal {
            let done = json!({"status":"complete","summary":"finished","evidence":"listed"});
            json!({"tool_calls":[{"id":"z","function":{"name":"finish_goal","arguments":done}}]})
        } else {
            json!({"content":"finished"})
        };
        let (base, server) = status_server(vec![
            inspect("a"),
            overflow.clone(),
            inspect("b"),
            overflow,
            (200, reply(last)),
        ]);
        let model = Endpoint::new(Api::OpenAi, base, None)?.model("test");
        let agent = Agent::new(Arc::new(model), tools::Workspace::new(dir.path())?);
        let answer = agent.run(&mut Session::default(), "inspect", mode).await?;
        assert!(answer.contains("finished"), "{answer}");
        assert_eq!(server.join().unwrap().len(), 5);
    }
    Ok(())
}
