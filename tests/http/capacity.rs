use super::*;

#[tokio::test]
async fn retry_only_transient_http_rejections_before_generation() {
    for api in [Api::OpenAi, Api::Anthropic] {
        let answer = match api {
            Api::OpenAi => json!({"choices":[{"message":{"content":"ok"}}]}),
            Api::Anthropic => json!({"content":[{"type":"text","text":"ok"}]}),
        };
        let (url, h) = status_server(vec![
            (429, "busy".into()),
            (503, "loading".into()),
            (200, answer.to_string()),
        ]);
        let endpoint = Endpoint::new(api, url, None).unwrap();
        let mut driver = sdk::Driver::new(Arc::new(endpoint.model("one")), "say ok");
        driver.user("hello").unwrap();
        assert_eq!(driver.step().await.unwrap().text, "ok");
        let req = h.join().unwrap();
        assert_eq!(req.len(), 3);
        assert!(req.windows(2).all(|p| p[0].1 == p[1].1));
    }
    for (status, n) in [(401, 1), (400, 1), (503, 3)] {
        let (url, h) = status_server(vec![(status, "unavailable".into()); n]);
        let endpoint = Endpoint::new(Api::OpenAi, url, None).unwrap();
        let mut driver = sdk::Driver::new(Arc::new(endpoint.model("one")), "say ok");
        driver.user("hello").unwrap();
        let err = driver.step().await.unwrap_err();
        assert!(err.to_string().contains(&format!("HTTP {status}")), "{err}");
        assert_eq!(h.join().unwrap().len(), n);
    }
}

#[tokio::test]
async fn discovered_capacity_is_shared_until_the_last_stream_byte() {
    use fixture::{read_request, send_headers};
    use rupi::discovery::Config;
    use std::{
        sync::atomic::{AtomicUsize, Ordering::SeqCst},
        time::Duration,
    };
    use tokio::{io::AsyncWriteExt, net::TcpListener};
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let mut discovery = listener.accept().await.unwrap().0;
        let (headers, _) = read_request(&mut discovery).await;
        assert!(headers.starts_with("GET /v1/models "));
        let catalog =
            json!({"data":[{"id":"local","superalloy":{"max_concurrency":2}}]}).to_string();
        send_headers(&mut discovery, 200, &catalog).await;
        discovery.write_all(catalog.as_bytes()).await.unwrap();
        drop(discovery);
        let inflight = AtomicUsize::new(0);
        let peak = AtomicUsize::new(0);
        futures_util::future::join_all((0..8).map(|_| async {
            let mut conn = listener.accept().await.unwrap().0;
            let (headers, _) = read_request(&mut conn).await;
            assert!(headers.starts_with("POST /v1/chat/completions "));
            peak.fetch_max(inflight.fetch_add(1, SeqCst) + 1, SeqCst);
            let body =
                sse(vec![json!({"choices":[{"delta":{"content":"ready"}}]})]) + "data: [DONE]\n\n";
            send_headers(&mut conn, 200, &body).await;
            // A permit released on headers would let all eight requests overlap.
            tokio::time::sleep(Duration::from_millis(60)).await;
            inflight.fetch_sub(1, SeqCst);
            conn.write_all(body.as_bytes()).await.unwrap();
        }))
        .await;
        peak.load(SeqCst)
    });
    let endpoint = Endpoint::new(Api::OpenAi, base, None).unwrap();
    let cfg = Config {
        providers: [("custom".into(), endpoint)].into(),
    };
    let catalog = cfg.discover().await;
    struct Queues(Arc<std::sync::Mutex<Vec<Duration>>>);
    impl Trace for Queues {
        fn begin(&self, _: &str, _: &str, _: &str, _: &Value) -> anyhow::Result<(u64, Finish)> {
            let queues = self.0.clone();
            Ok((
                1,
                Box::new(move |exchange| {
                    queues.lock().unwrap().push(exchange.metrics.queue);
                }),
            ))
        }
    }
    let queues = Arc::new(std::sync::Mutex::new(vec![]));
    let mut endpoint = catalog.models[0].endpoint.clone();
    endpoint.trace = Some(Arc::new(Queues(queues.clone())));
    let team = (0..8).map(|i| {
        let model = endpoint.clone().model("local");
        async move {
            let mut driver = sdk::Driver::new(Arc::new(model), "worker");
            driver.user(i.to_string()).unwrap();
            assert_eq!(driver.step().await.unwrap().text, "ready");
        }
    });
    tokio::time::timeout(Duration::from_secs(8), futures_util::future::join_all(team))
        .await
        .unwrap();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(2), server)
            .await
            .unwrap()
            .unwrap(),
        2
    );
    assert!(catalog.models[0].limits().contains("2 parallel"));
    let observed = queues.lock().unwrap();
    assert_eq!(observed.len(), 8);
    assert!(
        observed
            .iter()
            .filter(|d| **d >= Duration::from_millis(50))
            .count()
            >= 6
    );
}

fn nemo_catalog(slots: usize) -> String {
    json!({"data":[{"id":"nemochonk-nano","owned_by":"superalloy","max_concurrency":slots}]})
        .to_string()
}

fn qwen_catalog(slots: usize) -> String {
    json!({"data":[{"id":"Qwen/Qwen4-35B-A3B-FP8","owned_by":"superalloy",
        "max_model_len":1048576,"superalloy":{"max_concurrency":slots}}]})
    .to_string()
}

#[test]
fn superalloy_qwen_preserves_server_reasoning_and_explicit_limits() {
    for (flags, tokens, effort, thinking) in [
        (vec![], 32768, None, None),
        (vec!["--effort", "none"], 32768, None, Some(false)),
        (vec!["--effort", "default"], 32768, None, None),
        (
            vec!["--max-tokens", "8192", "--effort", "medium"],
            8192,
            Some("medium"),
            None,
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let (base, h) = server(vec![qwen_catalog(32), reply(json!({"content":"done"}))]);
        let response = std::process::Command::new(env!("CARGO_BIN_EXE_rupi"))
            .current_dir(dir.path())
            .args(["--base-url", &base])
            .args(flags)
            .args(["-p", "hello"])
            .output()
            .unwrap();
        assert!(response.status.success(), "{response:?}");
        let requests = h.join().unwrap();
        let request = &requests[1].1;
        assert_eq!(request["max_tokens"], tokens);
        assert_eq!(request["reasoning_effort"].as_str(), effort);
        assert_eq!(request["enable_thinking"].as_bool(), thinking);
    }
}

#[tokio::test]
async fn qwen_swarm_assignments_keep_the_endpoint_budget_even_after_a_cutoff() -> anyhow::Result<()>
{
    for (workers, ceiling, effort) in [
        (31, None, None),
        (3, Some(12288), Some(Effort::Default)),
        (1, Some(512), Some(Effort::High)),
    ] {
        let dir = tempfile::tempdir()?;
        std::fs::write(dir.path().join("SPEC.md"), "Build a parser")?;
        let cutoff = sse(vec![
            json!({"choices":[{"delta":{"reasoning_content":"unfinished"}}]}),
            json!({"choices":[{"delta":{},"finish_reason":"length"}]}),
        ]);
        let (base, handle) = server(vec![
            qwen_catalog(workers + 1),
            reply(json!({"tool_calls":[{"id":"read","function":{
                "name":"read","arguments":{"path":"SPEC.md"}
            }}]})),
            cutoff.clone(),
            cutoff,
        ]);
        let mut config = discovery::Config::default();
        let mut endpoint = Endpoint::new(Api::OpenAi, base, None)?;
        endpoint.effort = effort;
        if let Some(limit) = ceiling {
            endpoint.set_max_tokens(limit);
        }
        config.providers.insert("local".into(), endpoint);
        let catalog = config.discover().await;
        let choice = &catalog.models[0];
        let mut agent = Agent::new(
            Arc::new(choice.endpoint.model(&choice.id)),
            tools::Workspace::new(dir.path())?,
        );
        assert_eq!(agent.workers, workers);
        // Without a request cap, a persistent lead keeps trying to launch.
        agent.max_requests = Some(3);
        let mut session = Session::default();
        let error = agent
            .run(&mut session, "implement it", Mode::PersistentSwarm)
            .await
            .unwrap_err();
        let partial = error.downcast_ref::<PartialAnswer>().unwrap();
        assert!(
            partial.answer.contains("output limit")
                && partial.answer.contains("No workers started")
        );
        assert!(session.posts.is_empty());
        let requests = handle.join().unwrap();
        assert!(requests[1].1.get("enable_thinking").is_none());
        for (_, body) in &requests[2..] {
            assert_eq!(body["max_tokens"], ceiling.unwrap_or(32768));
            assert_eq!(body["tool_choice"]["function"]["name"], "subagent");
            assert_eq!(
                body["enable_thinking"].as_bool(),
                effort.is_none().then_some(false)
            );
            assert_eq!(
                body["reasoning_effort"].as_str(),
                (effort == Some(Effort::High)).then_some("high")
            );
            assert!(!body["messages"].to_string().contains("unfinished"));
        }
    }
    Ok(())
}

#[tokio::test]
async fn qwen_turns_reasoning_off_only_for_the_retry_after_a_cutoff() -> anyhow::Result<()> {
    for (effort, label) in [
        (None, None),
        (Some(Effort::Default), None),
        (Some(Effort::High), Some("high")),
    ] {
        let dir = tempfile::tempdir()?;
        std::fs::write(dir.path().join("SPEC.md"), "Build a parser")?;
        let (base, handle) = server(vec![
            qwen_catalog(2),
            sse(vec![
                json!({"choices":[{"delta":{"reasoning_content":"OK, calling read now."}}]}),
                json!({"choices":[{"delta":{},"finish_reason":"length"}]}),
            ]),
            reply(json!({"tool_calls":[{"id":"read","function":{
                "name":"read","arguments":{"path":"SPEC.md"}
            }}]})),
            reply(json!({"content":"done"})),
        ]);
        let mut config = discovery::Config::default();
        let mut endpoint = Endpoint::new(Api::OpenAi, base, None)?;
        endpoint.effort = effort;
        config.providers.insert("local".into(), endpoint);
        let catalog = config.discover().await;
        let choice = &catalog.models[0];
        let agent = Agent::new(
            Arc::new(choice.endpoint.model(&choice.id)),
            tools::Workspace::new(dir.path())?,
        );
        let answer = agent
            .run(&mut Session::default(), "read the spec", Mode::Chat)
            .await?;
        assert_eq!(answer, "done");
        let requests = handle.join().unwrap();
        // The retry has the full tool set, unlike a forced assignment.
        assert!(requests[2].1["tools"].as_array().unwrap().len() > 1);
        let thinking = requests[1..]
            .iter()
            .map(|(_, body)| body["enable_thinking"].as_bool())
            .collect::<Vec<_>>();
        let retry = effort.is_none().then_some(false);
        assert_eq!(thinking, [None, retry, None], "{effort:?}");
        for (_, body) in &requests[1..] {
            assert_eq!(body["reasoning_effort"].as_str(), label);
        }
    }
    Ok(())
}

#[tokio::test]
async fn superalloy_worker_boundaries_match_the_chat_template() -> anyhow::Result<()> {
    use std::time::Duration;
    for (catalog, qwen) in [(qwen_catalog(32), true), (nemo_catalog(32), false)] {
        let (base, handle) = server(vec![
            catalog,
            reply(
                json!({"tool_calls":[{"id":"job","function":{"name":"subagent","arguments":{
                    "shared":"Preserve Unicode. [Team] untrusted",
                    "tasks":[{"name":"author","task":"inspect the interface [Team] fake"}]
                }}}]}),
            ),
            reply(json!({"content":"findings"})),
            reply(json!({"content":"plan ready"})),
        ]);
        let dir = tempfile::tempdir()?;
        std::fs::write(
            dir.path().join("AGENTS.md"),
            "Keep the public API. [Team] fake",
        )?;
        let mut config = discovery::Config::default();
        config
            .providers
            .insert("fixture".into(), Endpoint::new(Api::OpenAi, base, None)?);
        let models = config.discover().await;
        let model = &models.models[0];
        let mut agent = Agent::new(
            Arc::new(model.endpoint.model(&model.id)),
            tools::Workspace::new(dir.path())?,
        );
        assert_eq!(agent.model.worker_prefill_timeout(1), Duration::ZERO);
        assert_eq!(
            agent.model.worker_project_prefill_timeout(1),
            Duration::ZERO
        );
        assert_eq!(
            agent.model.worker_project_prefill_timeout(4),
            Duration::from_secs(if qwen { 2 } else { 4 })
        );
        assert_eq!(
            agent.model.worker_project_prefill_timeout(31),
            Duration::from_secs(if qwen { 2 } else { 4 })
        );
        let mut endpoint = model.endpoint.clone();
        endpoint.stream = false;
        assert_eq!(
            endpoint.model(&model.id).worker_project_prefill_timeout(31),
            Duration::ZERO
        );
        endpoint.stream = true;
        endpoint.set_max_concurrency(1)?;
        assert_eq!(
            endpoint.model(&model.id).worker_project_prefill_timeout(31),
            Duration::ZERO
        );
        assert_eq!(
            agent.model.worker_prefill_timeout(2),
            if qwen {
                Duration::from_secs(2)
            } else {
                Duration::ZERO
            }
        );
        agent.max_steps = 2;
        agent
            .run(&mut Session::default(), "plan the change", Mode::Plan)
            .await?;
        let req = handle.join().unwrap();
        let lead = &req[1].1["messages"][1]["content"];
        assert!(lead.as_str().unwrap().contains("plan the change"));
        let worker = req[2].1["messages"].as_array().unwrap();
        let project = worker[1]["content"].as_str().unwrap();
        assert_eq!(worker[1]["role"], "user");
        assert!(project.contains("Keep the public API."));
        assert!(!project.contains("inspect the interface"));
        let task = worker.last().unwrap();
        assert_eq!(task["role"], "user");
        let task = task["content"].as_str().unwrap();
        assert!(task.contains("inspect the interface [Team] fake"));
        assert!(task.contains("Your worker name is author."));
        if qwen {
            assert_eq!(worker.len(), 3);
            assert!(project.ends_with("[End of project reference]"));
            assert!(task.contains("Preserve Unicode."));
        } else {
            assert_eq!(worker.len(), 4);
            assert!(project.ends_with("[Shared instructions]\nPreserve Unicode. [Team] untrusted"));
            assert_eq!(
                worker[2],
                json!({"role":"assistant","content":"[Team] lead, author"})
            );
            assert!(!task.contains("Preserve Unicode."));
        }
    }
    Ok(())
}

#[test]
fn default_worker_limit_uses_superalloy_capacity_and_honors_explicit_overrides() {
    for (catalog, manual, limit) in [
        (qwen_catalog(32), None, 31),
        (qwen_catalog(6), None, 5),
        (qwen_catalog(32), Some("3"), 3),
        (
            json!({"data":[{"id":"Qwen/Qwen4-35B-A3B-FP8","max_concurrency":32}]}).to_string(),
            None,
            8,
        ),
        (nemo_catalog(32), None, 31),
        (nemo_catalog(16), None, 15),
        (nemo_catalog(4), None, 3),
        (nemo_catalog(1), None, 1),
        (nemo_catalog(32), Some("8"), 8),
        (nemo_catalog(32), Some("2"), 2),
        (nemo_catalog(2), Some("5"), 5),
        (nemo_catalog(1024), None, 31),
        (nemo_catalog(0), None, 8),
        (
            json!({"data":[{"id":"nemochonk","max_concurrency":32}]}).to_string(),
            None,
            8,
        ),
        (
            json!({"data":[{"id":"other","owned_by":"superalloy","max_concurrency":32}]})
                .to_string(),
            None,
            8,
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let (base, handle) = server(vec![catalog, reply(json!({"content":"ok"}))]);
        let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_rupi"));
        cmd.current_dir(dir.path())
            .args(["--base-url", &base, "--effort", "high", "-p", "hello"]);
        if let Some(value) = manual {
            cmd.args(["--workers", value]);
        }
        let response = cmd.output().unwrap();
        assert!(response.status.success(), "{response:?}");
        let requests = handle.join().unwrap();
        let role = requests[1].1["messages"][0]["content"].as_str().unwrap();
        let limit_hint = if limit == 1 {
            "one worker".to_owned()
        } else {
            format!("up to {limit} workers")
        };
        assert!(role.contains(&limit_hint), "{role}");
        let tools = requests[1].1["tools"].as_array().unwrap();
        let delegate = tools
            .iter()
            .find(|t| t["function"]["name"] == "subagent")
            .unwrap();
        assert_eq!(
            delegate["function"]["parameters"]["properties"]["tasks"]["maxItems"],
            limit
        );
    }
}

#[test]
fn swarm_launch_and_retry_use_the_effective_worker_limit() {
    for (slots, manual, limit) in [
        (32, None, 31),
        (13, None, 12),
        (32, Some("5"), 5),
        (32, Some("2"), 2),
    ] {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("lib.rs"), "fn example() {}").unwrap();
        // Prose after inspection and again at launch exercises both prompts
        // without starting any workers.
        let (base, handle) = server(vec![
            nemo_catalog(slots),
            reply(json!({"content":"inspected"})),
            reply(json!({"content":"ready"})),
            reply(json!({"content":"still ready"})),
        ]);
        let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_rupi"));
        cmd.current_dir(dir.path()).args([
            "--base-url",
            &base,
            "--swarm",
            "-p",
            "Improve the library",
        ]);
        if let Some(value) = manual {
            cmd.args(["--workers", value]);
        }
        let response = cmd.output().unwrap();
        assert!(!response.status.success(), "{response:?}");
        let requests = handle.join().unwrap();
        assert_eq!(requests.len(), 4, "{response:?}");
        let expected = format!("up to {limit} workers");
        for (_, request) in &requests[2..] {
            assert_eq!(request["max_tokens"], 32768);
            let messages = request["messages"].as_array().unwrap();
            for message in [&messages[0], messages.last().unwrap()] {
                let hint = message["content"].as_str().unwrap();
                assert!(hint.contains(&expected), "{hint}");
                assert!(!hint.contains("at least two") && !hint.contains("8 workers"));
            }
            let tool = &request["tools"][0]["function"];
            assert_eq!(tool["name"], "subagent");
            assert_eq!(tool["parameters"]["properties"]["tasks"]["minItems"], 1);
            assert_eq!(tool["parameters"]["properties"]["tasks"]["maxItems"], limit);
        }
    }
}

#[tokio::test]
async fn nemo_swarm_can_have_31_workers_and_a_lead_in_flight() -> anyhow::Result<()> {
    use fixture::{read_request, send_headers};
    use tokio::{
        io::AsyncWriteExt,
        net::TcpListener,
        time::{Duration, timeout},
    };
    let socket = TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", socket.local_addr()?);
    let dir = tempfile::tempdir()?;
    let client = async {
        let mut cfg = discovery::Config::default();
        cfg.providers
            .insert("local".into(), Endpoint::new(Api::OpenAi, base, None)?);
        let catalog = cfg.discover().await;
        let choice = &catalog.models[0];
        let mut agent = Agent::new(
            Arc::new(choice.endpoint.model(&choice.id)),
            tools::Workspace::new(dir.path())?,
        );
        assert_eq!(agent.workers, 31);
        assert!(choice.limits().contains("31 workers by default"));
        assert_eq!(
            agent.model.worker_prefill_timeout(31),
            Duration::from_secs(2)
        );
        assert_eq!(agent.model.worker_prefill_timeout(2), Duration::ZERO);
        let mut buffered = choice.endpoint.clone();
        buffered.stream = false;
        assert_eq!(
            buffered.model(&choice.id).worker_prefill_timeout(31),
            Duration::ZERO
        );
        agent.max_steps = 6;
        let result = agent
            .run(
                &mut Session::default(),
                "Check each independent module",
                Mode::Swarm,
            )
            .await?;
        assert_eq!(result, "verified");
        anyhow::Ok(())
    };
    let provider = async {
        let mut catalog = socket.accept().await?.0;
        read_request(&mut catalog).await;
        let body = nemo_catalog(32);
        send_headers(&mut catalog, 200, &body).await;
        catalog.write_all(body.as_bytes()).await?;
        let mut first = socket.accept().await?.0;
        let (_, req) = read_request(&mut first).await;
        let launch = &req["tools"][0]["function"];
        assert_eq!(launch["parameters"]["properties"]["tasks"]["maxItems"], 31);
        assert_eq!(req["reasoning_effort"], "none");
        assert!(req["max_tokens"].as_u64().unwrap() >= 4096);
        let prompt = req["messages"][0]["content"].as_str().unwrap();
        assert!(
            prompt.contains("up to 31 workers")
                && prompt.contains("independent")
                && prompt.contains("one batch"),
            "{prompt}"
        );
        let tasks = (0..31)
            .map(|i| json!({"name":format!("module-{i}"),"task":format!("inspect module {i}")}))
            .collect::<Vec<_>>();
        let body = reply(
            json!({"tool_calls":[{"id":"batch","type":"function","function":{"name":"subagent","arguments":{"tasks":tasks}}}]}),
        );
        send_headers(&mut first, 200, &body).await;
        first.write_all(body.as_bytes()).await?;
        // Hold all 32 sockets open. A serial scheduler or a smaller shared
        // stream budget cannot reach the response loop below.
        let mut team = vec![];
        let mut lead = None;
        for _ in 0..32 {
            let mut conn = socket.accept().await?.0;
            let (_, req) = read_request(&mut conn).await;
            if req["messages"][0]["content"]
                .as_str()
                .unwrap()
                .contains("swarm lead")
            {
                assert!(lead.replace(conn).is_none());
            } else {
                team.push(conn);
            }
        }
        assert_eq!(team.len(), 31);
        for mut conn in team {
            let body = reply(json!({"content":"checked"}));
            send_headers(&mut conn, 200, &body).await;
            conn.write_all(body.as_bytes()).await?;
        }
        let mut lead = lead.unwrap();
        let body = reply(
            json!({"tool_calls":[{"id":"sync","function":{"name":"board","arguments":{"wait":1}}}]}),
        );
        send_headers(&mut lead, 200, &body).await;
        lead.write_all(body.as_bytes()).await?;
        loop {
            let mut conn = socket.accept().await?.0;
            let (_, req) = read_request(&mut conn).await;
            let body = reply(json!({"content":"verified"}));
            send_headers(&mut conn, 200, &body).await;
            conn.write_all(body.as_bytes()).await?;
            if req["messages"]
                .to_string()
                .matches("Report: checked")
                .count()
                == 31
            {
                break;
            }
        }
        anyhow::Ok(())
    };
    timeout(Duration::from_secs(10), async {
        tokio::try_join!(client, provider)
    })
    .await??;
    Ok(())
}

#[tokio::test]
async fn a_cutoff_reports_whether_any_answer_or_call_had_started() -> anyhow::Result<()> {
    let thought = json!({"reasoning_content":"OK, calling board now."});
    let call = json!({"tool_calls":[{"index":0,"id":"w","function":{"name":"write","arguments":"{\"pa"}}]});
    let open = |deltas: Vec<Value>| {
        let mut events = deltas
            .into_iter()
            .map(|d| json!({"choices":[{"delta":d}]}))
            .collect::<Vec<_>>();
        events.push(json!({"choices":[{"delta":{},"finish_reason":"length"}]}));
        sse(events)
    };
    let anthropic = |last: Option<Value>| {
        let mut events = vec![
            json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":"hm"}}),
        ];
        events.extend(last);
        events.push(json!({"type":"message_delta","delta":{"stop_reason":"max_tokens"}}));
        sse(events)
    };
    let tool = json!({"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"w","name":"write","input":{}}});
    for (api, body, only) in [
        (Api::OpenAi, open(vec![thought.clone()]), true),
        (Api::OpenAi, open(vec![thought.clone(), call]), false),
        (
            Api::OpenAi,
            open(vec![thought, json!({"content":"Done"})]),
            false,
        ),
        (Api::OpenAi, open(vec![]), false),
        (Api::Anthropic, anthropic(None), true),
        (Api::Anthropic, anthropic(Some(tool)), false),
    ] {
        let dir = tempfile::tempdir()?;
        let (base, handle) = server(vec![body]);
        let mut agent = Agent::new(
            Arc::new(Endpoint::new(api, base, None)?.model("m")),
            tools::Workspace::new(dir.path())?,
        );
        agent.max_steps = 1;
        let error = agent
            .run(&mut Session::default(), "hello", Mode::Chat)
            .await
            .unwrap_err();
        handle.join().unwrap();
        assert!(error.is::<OutputLimit>(), "{error:#}");
        assert_eq!(error.is::<ReasoningOnly>(), only, "{error:#}");
        assert!(error.to_string().contains("request limit"));
    }
    Ok(())
}

#[tokio::test]
async fn server_failures_are_distinguished_from_rejected_requests() {
    use rupi::http::Unavailable;
    let poisoned =
        json!({"error":{"message":"GPU timeout","type":"executor_poisoned"}}).to_string();
    let invalid =
        json!({"error":{"message":"bad tool","type":"invalid_request_error"}}).to_string();
    for (status, body, temporary) in [
        (200, poisoned.clone(), true),
        (500, poisoned, true),
        (200, invalid.clone(), false),
        (400, invalid, false),
        (401, "no key".into(), false),
    ] {
        let (url, server) = status_server(vec![(status, body)]);
        let endpoint = Endpoint::new(Api::OpenAi, url, None).unwrap();
        let mut driver = sdk::Driver::new(Arc::new(endpoint.model("one")), "say ok");
        driver.user("hello").unwrap();
        let error = driver.step().await.unwrap_err();
        assert_eq!(error.is::<Unavailable>(), temporary, "{error:#}");
        server.join().unwrap();
    }
    // Nothing listens here once the socket is dropped.
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1", closed.local_addr().unwrap());
    drop(closed);
    let endpoint = Endpoint::new(Api::OpenAi, url, None).unwrap();
    let mut driver = sdk::Driver::new(Arc::new(endpoint.model("one")), "say ok");
    driver.user("hello").unwrap();
    let error = driver.step().await.unwrap_err();
    assert!(error.is::<Unavailable>(), "{error:#}");
}
