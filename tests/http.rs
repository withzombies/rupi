use rupi::{http::*, *};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    sync::Arc,
};
fn read_request(conn: &mut std::net::TcpStream) -> (String, Value) {
    let mut reader = BufReader::new(conn);
    let mut headers = String::new();
    let mut n = 0;
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        if line.trim().is_empty() {
            break;
        }
        if let Some(s) = line.to_lowercase().strip_prefix("content-length:") {
            n = s.trim().parse().unwrap()
        }
        headers.push_str(&line);
    }
    let mut buf = vec![0; n];
    reader.read_exact(&mut buf).unwrap();
    (headers, serde_json::from_slice(&buf).unwrap_or(Value::Null))
}
fn server(responses: Vec<String>) -> (String, std::thread::JoinHandle<Vec<(String, Value)>>) {
    status_server(responses.into_iter().map(|r| (200, r)).collect())
}
fn status_server(
    responses: Vec<(u16, String)>,
) -> (String, std::thread::JoinHandle<Vec<(String, Value)>>) {
    let socket = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}/v1", socket.local_addr().unwrap());
    let thread = std::thread::spawn(move || {
        let mut requests = vec![];
        for (status, body) in responses {
            let (mut conn, _) = socket.accept().unwrap();
            requests.push(read_request(&mut conn));
            let mime = if body.starts_with("data:") {
                "text/event-stream"
            } else {
                "application/json"
            };
            write!(conn,"HTTP/1.1 {status} Test\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
        }
        requests
    });
    (base, thread)
}
fn sse(values: Vec<Value>) -> String {
    values.iter().map(|v| format!("data: {v}\n\n")).collect()
}
#[tokio::test]
async fn both_dialects_stream_fragments_and_replay_results() {
    for api in [Api::OpenAi, Api::Anthropic] {
        let (first, last) = match api {
            Api::OpenAi => (
                sse(vec![
                    json!({"choices":[{"delta":{"reasoning_content":"think","tool_calls":[{"index":0,"id":"t","function":{"name":"ls","arguments":"{"}}]}}]}),
                    json!({"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"}"}}]},"finish_reason":"tool_calls"}]}),
                ]) + "data: [DONE]\n\n",
                json!({"choices":[{"message":{"content":"done"}}]}),
            ),
            Api::Anthropic => (
                sse(vec![
                    json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"t","name":"ls","input":{}}}),
                    json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{}"}}),
                    json!({"type":"message_stop"}),
                ]),
                json!({"content":[{"type":"text","text":"done"}]}),
            ),
        };
        let (base, handle) = server(vec![
            json!({"data":[{"id":"m"}]}).to_string(),
            first,
            last.to_string(),
        ]);
        let endpoint = Endpoint::new(api, base, Some("test".into())).unwrap();
        assert_eq!(endpoint.models().await.unwrap(), ["m"]);
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("here"), "").unwrap();
        let mut a = Agent::new(
            Arc::new(endpoint.model("m")),
            tools::Workspace::new(d.path()).unwrap(),
        );
        a.max_steps = 2;
        assert_eq!(
            a.run(&mut Session::default(), "list", Mode::Chat)
                .await
                .unwrap(),
            "done"
        );
        let req = handle.join().unwrap();
        let (headers, v) = &req[2];
        assert_eq!(v["model"], "m");
        match api {
            Api::OpenAi => {
                assert!(headers.contains("/v1/chat/completions"));
                assert!(headers.contains("Bearer test"));
                assert_eq!(v["messages"][2]["reasoning_content"], "think");
                assert_eq!(v["messages"][3]["content"], "here");
                assert_eq!(v["messages"][3]["tool_call_id"], "t")
            }
            Api::Anthropic => {
                assert!(headers.contains("x-api-key: test"));
                assert!(headers.contains("/v1/messages"));
                assert_eq!(v["messages"][2]["content"][0]["content"], "here");
                assert_eq!(v["messages"][2]["content"][0]["tool_use_id"], "t")
            }
        }
    }
}
#[tokio::test]
async fn discovery_uses_only_advertised_models_and_prioritizes_resident_models() {
    use rupi::discovery::*;
    let (base, h) = server(vec![
        json!({"data":[{"id":"cold"},{"id":"warm"}]}).to_string(),
        json!({"models":[{"name":"warm"}]}).to_string(),
    ]);
    let config = Config {
        providers: [(
            "ollama".into(),
            Endpoint::new(Api::OpenAi, base, None).unwrap(),
        )]
        .into(),
    };
    let list = config.discover().await;
    assert_eq!(
        list.models.iter().map(|m| m.label()).collect::<Vec<_>>(),
        ["ollama/warm", "ollama/cold"]
    );
    assert!(list.models[0].loaded);
    h.join().unwrap();
}
#[tokio::test]
async fn exa_limits_query_and_preserves_sources() {
    use rupi::search::*;
    let (base, h) = server(vec![
        json!({"results":[{"title":"Docs","url":"https://example.org","highlights":["example"]}]})
            .to_string(),
    ]);
    let exa = Exa::new("test".into(), &base).unwrap();
    let out = exa.search("example", 10).await.unwrap();
    assert!(out.contains("https://example.org") && out.contains("example"));
    let req = h.join().unwrap();
    assert!(req[0].0.contains("x-api-key: test"));
    assert_eq!(req[0].1["numResults"], 10);
    assert!(exa.search("  ", 2).await.is_err());
}
#[tokio::test]
async fn research_clients_receive_typed_sources_and_model_keeps_later_citations() {
    use rupi::search::{Exa, Search};
    let reply = json!({"results":[
        {"title":"First","url":"https://example.org/first","publishedDate":"2026-01-02",
         "highlights":["α".repeat(30000)],"text":"unrequested full text"},
        {"url":"https://example.org/second","title":null},
        {"url":"https://example.org/extra"}
    ]})
    .to_string();
    let (base, server) = server(vec![reply.clone(), reply]);
    let client = Exa::new("example-key".into(), &base).unwrap();
    let hits = client.search_hits("evidence", 2).await.unwrap();
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].title.as_deref(), Some("First"));
    assert_eq!(hits[0].published_date.as_deref(), Some("2026-01-02"));
    assert_eq!(hits[0].highlights[0].chars().count(), 30000);
    assert_eq!(hits[1].url, "https://example.org/second");
    assert!(hits[1].highlights.is_empty() && hits[1].published_date.is_none());
    let text = client.search("evidence", 2).await.unwrap();
    assert!(text.len() <= 50 * 1024);
    assert!(!text.contains("unrequested") && !text.contains("/extra"));
    let citations: Vec<Value> = text
        .lines()
        .skip(1)
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    assert_eq!(citations.len(), 2);
    assert_eq!(citations[1]["url"], hits[1].url);
    let requests = server.join().unwrap();
    assert_eq!(requests[0].1, requests[1].1);
}
#[test]
fn cli_ignores_disk_and_env_and_checks_model_before_inference() {
    let d = tempfile::tempdir().unwrap();
    std::fs::create_dir(d.path().join(".rupi")).unwrap();
    std::fs::write(d.path().join(".rupi/models.json"), "invalid").unwrap();
    let (url, h) = server(vec![
        json!({"data":[{"id":"actual","context_length":32768}]}).to_string(),
    ]);
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_rupi"))
        .env("HOME", d.path())
        .env("RUPI_MODEL", "wrong")
        .env("OPENAI_API_KEY", "unused")
        .args(["--base-url", &url, "--model", "absent", "-p", "hi"])
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&output.stderr).contains("unknown model"));
    let req = h.join().unwrap();
    assert!(req[0].0.starts_with("GET /v1/models "));
    assert!(!req[0].0.contains("unused"));
}

#[tokio::test]
async fn anthropic_paginates_and_respects_advertised_limits() {
    let (base,h)=server(vec![
json!({"data":[{"id":"alpha","max_input_tokens":32000,"max_output_tokens":1200}],"has_more":true,"last_id":"alpha"}).to_string(),
json!({"data":[{"id":"beta","context_window":4096}],"has_more":false}).to_string()
]);
    let config = discovery::Config {
        providers: [(
            "test".into(),
            Endpoint::new(Api::Anthropic, base, None).unwrap(),
        )]
        .into(),
    };
    let list = config.discover().await;
    assert_eq!(list.select("alpha").unwrap().endpoint.max_tokens, 1200);
    assert_eq!(list.select("test/beta").unwrap().endpoint.max_tokens, 2048);
    assert!(h.join().unwrap()[1].0.contains("after_id=alpha"));
}
#[test]
fn print_mode_executes_only_advertised_tools() {
    for access in ["read", "write"] {
        let dir = tempfile::tempdir().unwrap();
        let (url,h)=server(vec![
json!({"data":[{"id":"small"}]}).to_string(),
json!({"choices":[{"message":{"tool_calls":[{"id":"a","function":{"name":"write","arguments":{"path":"out","content":"hello"}}}]}}]}).to_string(),
json!({"choices":[{"message":{"content":"ok"}}]}).to_string()
]);
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_rupi"))
            .current_dir(dir.path())
            .args([
                "--base-url",
                &url,
                "--access",
                access,
                "--no-stream",
                "-p",
                "hi",
            ])
            .output()
            .unwrap();
        assert!(output.status.success(), "{:?}", output);
        assert_eq!(output.stdout, b"ok\n");
        assert_eq!(dir.path().join("out").exists(), access == "write");
        let requests = h.join().unwrap();
        let v = &requests[1].1;
        assert_eq!(v["model"], "small");
        assert_eq!(v["stream"], false);
        assert!(
            !v["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t["function"]["name"] == "bash")
        );
        assert_eq!(requests[2].1["messages"][3]["tool_call_id"], "a");
    }
}
#[tokio::test]
async fn incomplete_stream_never_executes_a_mutation() {
    let d = tempfile::tempdir().unwrap();
    let (base, h) = server(vec![sse(vec![
        json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"t","function":{"name":"write","arguments":{"path":"bad","content":"partial"}}}]}}]}),
    ])]);
    let mut a = Agent::new(
        Arc::new(Endpoint::new(Api::OpenAi, base, None).unwrap().model("m")),
        tools::Workspace::new(d.path()).unwrap(),
    );
    a.access = Access::All;
    let mut session = Session::default();
    assert!(
        a.run(&mut session, "hello", Mode::Chat)
            .await
            .unwrap_err()
            .to_string()
            .contains("incomplete")
    );
    assert!(session.messages.is_empty());
    assert!(!d.path().join("bad").exists());
    h.join().unwrap();
}
#[test]
fn multiple_named_http_servers_and_ambiguous_ids() {
    let (one, h1) = server(vec![json!({"data":[{"id":"shared"}]}).to_string()]);
    let (two, h2) = server(vec![json!({"data":[{"id":"shared"}]}).to_string()]);
    let result = std::process::Command::new(env!("CARGO_BIN_EXE_rupi"))
        .args([
            "--endpoint",
            &format!("ds4={one}"),
            "--endpoint",
            &format!("mtplx={two}"),
            "-m",
            "shared",
            "-p",
            "test",
        ])
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&result.stderr).contains("ambiguous id"));
    h1.join().unwrap();
    h2.join().unwrap();
}

#[derive(Default)]
struct Tracker(std::sync::Mutex<Vec<String>>);
impl Observer for Tracker {
    fn event(&self, _: &str, e: Event<'_>) {
        let item = match e {
            Event::Thinking(s) => format!("thinking {s}"),
            Event::Delta(s) => format!("text {s}"),
            Event::Usage {
                tokens: Some(n), ..
            } => format!("tokens {n}"),
            _ => return,
        };
        self.0.lock().unwrap().push(item)
    }
}
#[tokio::test]
async fn streaming_usage_and_thinking_events_are_distinct() {
    for api in [Api::OpenAi, Api::Anthropic] {
        let body = match api {
            Api::OpenAi => sse(vec![
                json!({"choices":[{"delta":{"reasoning_content":"checking"}}]}),
                json!({"choices":[{"delta":{"content":"done"},"finish_reason":"stop"}]}),
                json!({"choices":[],"usage":{"completion_tokens":23}}),
            ]),
            Api::Anthropic => sse(vec![
                json!({"type":"content_block_delta","delta":{"thinking":"checking"}}),
                json!({"type":"content_block_delta","delta":{"text":"done"}}),
                json!({"type":"message_delta","usage":{"output_tokens":23}}),
                json!({"type":"message_stop"}),
            ]),
        };
        let (url, h) = server(vec![body]);
        let observer = Arc::new(Tracker::default());
        let mut driver = sdk::Driver::new(
            Arc::new(Endpoint::new(api, url, None).unwrap().model("m")),
            "test",
        );
        driver.observer = observer.clone();
        driver.user("hello").unwrap();
        let reply = driver.step().await.unwrap();
        assert_eq!(reply.text, "done");
        assert_eq!(reply.reasoning, "checking");
        assert_eq!(
            *observer.0.lock().unwrap(),
            ["thinking checking", "text done", "tokens 23"]
        );
        h.join().unwrap();
    }
}

#[tokio::test]
async fn vision_metadata_and_image_blocks() {
    for api in [Api::OpenAi, Api::Anthropic] {
        let (url,h)=server(vec![
json!({"data":[{"id":"v","architecture":{"input_modalities":["text","image"]}},{"id":"t","input_modalities":["text"]},{"id":"u"}]}).to_string(),
json!({"choices":[{"message":{"content":"ok"}}],"content":[{"type":"text","text":"ok"}]}).to_string()]);
        let config = discovery::Config {
            providers: [("test".into(), Endpoint::new(api, url, None).unwrap())].into(),
        };
        let list = config.discover().await;
        assert_eq!(list.select("v").unwrap().vision, Some(true));
        assert_eq!(list.select("t").unwrap().vision, Some(false));
        assert_eq!(list.select("u").unwrap().vision, None);
        let m = list.select("v").unwrap();
        let mut d = sdk::Driver::new(Arc::new(m.endpoint.model("v")), "describe");
        let pic = Image::new("image/png", b"abc").unwrap();
        d.user_with_images("what?", vec![pic.clone(), pic]).unwrap();
        assert_eq!(d.step().await.unwrap().text, "ok");
        let req = h.join().unwrap();
        let msg = req[1].1["messages"].as_array().unwrap().last().unwrap();
        let content = &msg["content"];
        assert_eq!(content.as_array().unwrap().len(), 3);
        assert_eq!(content[0]["text"], "what?");
        match api {
            Api::OpenAi => assert_eq!(content[1]["image_url"]["url"], "data:image/png;base64,YWJj"),
            Api::Anthropic => assert_eq!(
                content[2]["source"],
                json!({"type":"base64","media_type":"image/png","data":"YWJj"})
            ),
        }
    }
}

#[test]
fn cli_restores_tool_context_and_lists_sessions_offline() {
    use std::process::Command;
    let env = tempfile::tempdir().unwrap();
    let logs = env.path().join("journal");
    let catalog = json!({"data":[{"id":"mock"}]}).to_string();
    let (base,h) = server(vec![
        catalog.clone(),
        json!({"choices":[{"message":{"tool_calls":[{"id":"a","function":{"name":"ls","arguments":"{}"}}]}}]}).to_string(),
        json!({"choices":[{"message":{"content":"files listed","reasoning_content":"private thinking"}}]}).to_string(),
        catalog,
        json!({"choices":[{"message":{"content":"I remember"}}]}).to_string(),
    ]);
    let invoke = |args: &[&str]| {
        let mut c = Command::new(env!("CARGO_BIN_EXE_rupi"));
        c.current_dir(env.path())
            .arg("--session-dir")
            .arg(&logs)
            .args(args);
        let out = c.output().unwrap();
        assert!(
            out.status.success(),
            "{:?} {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    };
    assert_eq!(
        invoke(&["--base-url", &base, "-p", "list this project"]).trim(),
        "files listed"
    );
    let index = invoke(&["--sessions", "--base-url", "unusable"]);
    assert!(index.contains("list this project"));
    let id = index.split_whitespace().next().unwrap();
    assert_eq!(
        invoke(&["--base-url", &base, "-c", "-p", "recall"]).trim(),
        "I remember"
    );
    let requests = h.join().unwrap();
    let m = &requests[4].1["messages"];
    assert_eq!(m[1]["content"], "list this project");
    assert_eq!(m[2]["tool_calls"][0]["id"], "a");
    assert_eq!(m[3]["tool_call_id"], "a");
    assert_eq!(m[4]["content"], "files listed");
    assert_eq!(m[5]["content"], "recall");
    assert!(!m.to_string().contains("private thinking"));
    let out = invoke(&["--show-session", id]);
    assert!(out.contains("files listed") && out.contains("I remember"));
    assert_eq!(invoke(&["--sessions"]).lines().count(), 1);
}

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

#[test]
fn interrupted_turn_keeps_actions_without_replaying_them() {
    use std::process::Command;
    let env = tempfile::tempdir().unwrap();
    let (url,h)=server(vec![
        json!({"data":[{"id":"mock"}]}).to_string(),
        json!({"choices":[{"message":{"tool_calls":[{"id":"a","function":{"name":"write","arguments":{"path":"sample","content":"ok"}}}]}}]}).to_string(),
        json!({"choices":[{"message":{"tool_calls":[{"id":"b","function":{"name":"edit","arguments":{"path":"sample","oldText":"ok","newText":"private source"}}}]}}]}).to_string(),
        json!({"error":"server stopped"}).to_string(),
        json!({"data":[{"id":"mock"}]}).to_string(),
        json!({"choices":[{"message":{"content":"Review the existing file."}}]}).to_string(),
    ]);
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_rupi"))
            .current_dir(env.path())
            .args(["--session-dir", "logs"])
            .args(args)
            .output()
            .unwrap()
    };
    let out = run(&[
        "--base-url",
        &url,
        "--access",
        "auto",
        "-p",
        "create sample",
    ]);
    assert!(!out.status.success());
    let file = env.path().join("sample");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "private source");
    std::fs::write(&file, "subsequent user edit").unwrap();
    let log = run(&["--show-session", "latest"]);
    let text = String::from_utf8(log.stdout).unwrap();
    assert!(
        text.contains("[interrupted]")
            && text.contains("write")
            && text.contains("sample")
            && text.contains("Wrote 2 bytes")
            && text.contains("Wrote 14 bytes")
            && !text.contains("private source"),
        "{text}"
    );
    let resumed = run(&["--base-url", &url, "--continue", "-p", "What already ran?"]);
    assert!(
        resumed.status.success(),
        "{}",
        String::from_utf8_lossy(&resumed.stderr)
    );
    let requests = h.join().unwrap();
    let messages = requests.last().unwrap().1["messages"].as_array().unwrap();
    let serialized = serde_json::to_string(messages).unwrap();
    assert!(serialized.contains("create sample") && serialized.contains("interrupted"));
    assert!(serialized.contains("Wrote 2 bytes") && serialized.contains("Wrote 14 bytes"));
    assert!(!serialized.contains("private source"));
    assert!(
        messages
            .iter()
            .all(|m| m.get("tool_calls").is_none() && m["role"] != "tool")
    );
    assert_eq!(messages.last().unwrap()["content"], "What already ran?");
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "subsequent user edit"
    );
}

#[test]
fn exa_key_is_used_only_for_exa_and_never_enters_prompts_or_logs() {
    for explicit in [false, true] {
        let d = tempfile::tempdir().unwrap();
        let secret = "dummy-exa-value-for-tests";
        let (base, h) = server(vec![
            json!({"data":[{"id":"mock"}]}).to_string(),
            json!({"choices":[{"message":{"content":"ok"}}]}).to_string(),
        ]);
        let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_rupi"));
        cmd.current_dir(d.path()).env_remove("EXA_API_KEY").args([
            "--session-dir",
            "logs",
            "--base-url",
            &base,
            "--web",
        ]);
        if explicit {
            cmd.arg(secret);
        } else {
            cmd.env("EXA_API_KEY", secret);
        }
        let output = cmd.args(["-p", "hello"]).output().unwrap();
        assert!(output.status.success(), "{:?}", output);
        assert!(!String::from_utf8_lossy(&output.stderr).contains("Exa key:"));
        let req = h.join().unwrap();
        assert!(req[1].1["tools"].to_string().contains("web_search"));
        assert!(!format!("{req:?}").contains(secret));
        let f = std::fs::read_dir(d.path().join("logs"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        assert!(!std::fs::read_to_string(f).unwrap().contains(secret));
    }
}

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
        .run(&mut session, "check", Mode::Persistent)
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

#[test]
fn both_dialects_resume_a_plan_swarm_review_and_goal_with_current_permissions() {
    for api in ["openai", "anthropic"] {
        let say = |text: &str| {
            if api == "openai" {
                json!({"choices":[{"message":{"content":text}}]})
            } else {
                json!({"content":[{"type":"text","text":text}]})
            }
            .to_string()
        };
        let call = |id: &str, name: &str, args: Value| {
            if api == "openai" {
                json!({"choices":[{"message":{"tool_calls":[{"id":id,"function":{
                    "name":name,"arguments":args.to_string()
                }}]}}]})
            } else {
                json!({"content":[{"type":"tool_use","id":id,"name":name,"input":args}]})
            }
            .to_string()
        };
        let catalog = json!({"data":[{"id":"fixture"}],"has_more":false}).to_string();
        // Limit the swarm to two steps so the lead waits for the report
        // immediately after launch. This keeps HTTP request order deterministic.
        let (base, handle) = server(vec![
            catalog.clone(),
            call("a", "subagent", json!({"name":"scout","task":"inspect"})),
            call("b", "write", json!({"path":"forbidden","content":"no"})),
            say("scouted"),
            say("approved design"),
            catalog.clone(),
            call(
                "c",
                "subagent",
                json!({"name":"writer","task":"make the file"}),
            ),
            call("d", "write", json!({"path":"answer","content":"draft"})),
            say("wrote draft"),
            say("integrated"),
            catalog.clone(),
            say("needs revision"),
            call(
                "e",
                "recommend",
                json!({"action":"revise answer","reason":"draft"}),
            ),
            call(
                "f",
                "edit",
                json!({"path":"answer","edits":[{"oldText":"draft","newText":"final"}]}),
            ),
            say("revised"),
            call(
                "g",
                "stop",
                json!({"status":"complete","reason":"reviewed result"}),
            ),
            catalog,
            call("h", "read", json!({"path":"answer"})),
            call(
                "i",
                "finish_goal",
                json!({"status":"complete","summary":"verified","evidence":"read final"}),
            ),
        ]);
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("project");
        std::fs::create_dir(&root).unwrap();
        let turn = |mode: &str, access: &str, prompt: &str| {
            let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_rupi"));
            command
                .current_dir(&root)
                .args([
                    "--base-url",
                    &base,
                    "--api",
                    api,
                    "--no-stream",
                    "--session-dir",
                ])
                .arg(tmp.path().join("logs"))
                .args([mode, "--access", access, "-p", prompt]);
            if mode != "--plan" {
                command.arg("--continue");
            }
            if mode == "--swarm" {
                command.args(["--workers", "1", "--max-steps", "2"]);
            }
            let out = command.output().unwrap();
            assert!(
                out.status.success(),
                "{api} {mode}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8(out.stdout).unwrap()
        };
        assert!(turn("--plan", "yolo", "initial requirement").contains("approved design"));
        assert!(root.read_dir().unwrap().next().is_none());
        assert!(turn("--swarm", "auto", "implement").contains("integrated"));
        let file = root.join("answer");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "draft");
        assert!(turn("--persistent", "auto", "finish").contains("reviewed result"));
        assert_eq!(std::fs::read_to_string(file).unwrap(), "final");
        assert!(turn("--goal", "yolo", "verify").contains("read final"));

        let requests = handle.join().unwrap();
        let has_tool = |step: usize, name: &str| {
            requests[step].1["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|tool| tool.get("function").unwrap_or(tool)["name"] == name)
        };
        let messages = |step: usize| requests[step].1["messages"].to_string();
        for step in [1, 2] {
            // plan lead and scout
            assert!(has_tool(step, "read"));
            for name in ["write", "edit", "bash"] {
                assert!(!has_tool(step, name));
            }
        }
        assert!(messages(3).contains("unavailable"));
        assert!(messages(4).contains("scouted"));
        for step in [7, 13] {
            // auto swarm writer and persistent lead
            assert!(has_tool(step, "edit") && !has_tool(step, "bash"));
        }
        assert!(messages(9).contains("wrote draft"));
        assert!(messages(13).contains("revise answer"));
        assert!(has_tool(17, "bash") && has_tool(17, "finish_goal"));
        let last = requests[18].1["messages"]
            .as_array()
            .unwrap()
            .last()
            .unwrap();
        assert!(last["content"].to_string().contains("final"));
        for text in [
            "initial requirement",
            "approved design",
            "integrated",
            "reviewed result",
        ] {
            assert!(messages(18).contains(text), "{api} dropped {text}");
        }
    }
}

#[test]
fn a_failed_persistent_review_reports_an_error_and_resumes_the_finished_work() {
    use std::process::Command;
    let (url, server) = server(vec![
        json!({"data":[{"id":"mock"}]}).to_string(),
        json!({"choices":[{"message":{"tool_calls":[{"id":"a","function":{"name":"write","arguments":{"path":"note","content":"first"}}}]}}]}).to_string(),
        json!({"choices":[{"message":{"content":"I wrote the first note."}}]}).to_string(),
        json!({"choices":[{"message":{"content":"invalid decision"}}]}).to_string(),
        json!({"choices":[{"message":{"content":"invalid again"}}]}).to_string(),
        json!({"data":[{"id":"mock"}]}).to_string(),
        json!({"choices":[{"message":{"content":"I can review the existing work."}}]}).to_string(),
    ]);
    let tmp = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_rupi"))
            .current_dir(tmp.path())
            .args([
                "--base-url",
                &url,
                "--session-dir",
                "logs",
                "--access",
                "auto",
            ])
            .args(args)
            .output()
            .unwrap()
    };
    let result = run(&["--persistent", "-p", "create note"]);
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("review"));
    let answer = String::from_utf8(result.stdout).unwrap();
    assert!(
        answer.contains("I wrote the first note.") && answer.contains("unreviewed"),
        "{answer}"
    );
    std::fs::write(tmp.path().join("note"), "user edit").unwrap();
    let resumed = run(&["--continue", "-p", "What needs review?"]);
    assert!(resumed.status.success());
    let requests = server.join().unwrap();
    let messages = requests.last().unwrap().1["messages"].as_array().unwrap();
    assert_eq!(messages[messages.len() - 2]["content"], answer.trim());
    assert!(
        messages
            .iter()
            .any(|m| m["role"] == "tool" && m["tool_call_id"] == "a")
    );
    assert!(
        !serde_json::to_string(messages)
            .unwrap()
            .contains("invalid decision")
    );
    assert_eq!(
        std::fs::read_to_string(tmp.path().join("note")).unwrap(),
        "user edit"
    );
}

#[tokio::test]
async fn planning_uses_direct_nemo_for_the_team_and_recovers_a_bad_batch() -> anyhow::Result<()> {
    for (effort, planning) in [(None, "none"), (Some(Effort::Low), "low")] {
        let reply = |message: Value| json!({"choices":[{"message":message}]}).to_string();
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
        for (_, body) in &requests[1..=4] {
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
            .run(&mut Session::default(), "make a file", Mode::Persistent)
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

#[tokio::test]
async fn partial_tools_publish_sizes_and_never_dispatch_or_expose_arguments() {
    #[derive(Default)]
    struct Watch(std::sync::Mutex<Vec<String>>);
    impl Observer for Watch {
        fn event(&self, _: &str, event: Event<'_>) {
            match event {
                Event::Preparing(p) => self
                    .0
                    .lock()
                    .unwrap()
                    .push(format!("{} {} {}", p.name, p.bytes, p.added)),
                Event::Tool(_) => self.0.lock().unwrap().push("called".into()),
                _ => (),
            }
        }
    }
    for api in [Api::OpenAi, Api::Anthropic] {
        for complete in [false, true] {
            let part1 = format!("{{\"content\":\"{}", "a".repeat(600));
            let part2 = format!("{}\"}}", "b".repeat(600));
            let mut body = if api == Api::OpenAi {
                sse(vec![
                    json!({"choices":[{"delta":{"tool_calls":[{"function":{"name":"write","arguments":part1},"index":0,"id":"call"}]}}]}),
                    json!({"choices":[{"delta":{"tool_calls":[{"function":{"arguments":part2},"index":0}]}}]}),
                ])
            } else {
                sse(vec![
                    json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","name":"write","id":"call","input":{}}}),
                    json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":part1}}),
                    json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":part2}}),
                ])
            };
            if complete {
                body.push_str(if api == Api::OpenAi {
                    "data: [DONE]\n\n"
                } else {
                    "data: {\"type\":\"message_stop\"}\n\n"
                });
            }
            let (url, h) = server(vec![body]);
            let endpoint = Endpoint::new(api, url, None).unwrap();
            let watch = Arc::new(Watch::default());
            let mut driver = sdk::Driver::new(Arc::new(endpoint.model("m")), "write");
            driver.observer = watch.clone();
            driver.user("write file").unwrap();
            assert_eq!(driver.step().await.is_ok(), complete);
            assert_eq!(driver.pending().len(), usize::from(complete));
            h.join().unwrap();
            let mut expected = vec![
                format!("write {} {}", part1.len(), part1.len()),
                format!("write {} {}", part1.len() + part2.len(), part2.len()),
            ];
            if complete {
                expected.push("called".into());
            }
            assert_eq!(*watch.0.lock().unwrap(), expected);
        }
    }
}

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
    use rupi::discovery::Config;
    use std::{
        sync::atomic::{AtomicUsize, Ordering::SeqCst},
        time::Duration,
    };
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let mut discovery = listener.accept().unwrap().0;
        let (headers, _) = read_request(&mut discovery);
        assert!(headers.starts_with("GET /v1/models "));
        let catalog =
            json!({"data":[{"id":"local","superalloy":{"max_concurrency":2}}]}).to_string();
        write!(discovery,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{catalog}", catalog.len()).unwrap();
        let inflight = AtomicUsize::new(0);
        let peak = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..8 {
                let mut conn = listener.accept().unwrap().0;
                let (inflight, peak) = (&inflight, &peak);
                scope.spawn(move||{
                    let (headers,_)=read_request(&mut conn);
                    assert!(headers.starts_with("POST /v1/chat/completions "));
                    peak.fetch_max(inflight.fetch_add(1,SeqCst)+1,SeqCst);
                    let body=sse(vec![json!({"choices":[{"delta":{"content":"ready"}}]})])+"data: [DONE]\n\n";
                    write!(conn,"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",body.len()).unwrap();
                    // A client releasing a permit at response headers would
                    // allow all eight streams to overlap here.
                    std::thread::sleep(Duration::from_millis(60));
                    inflight.fetch_sub(1,SeqCst);
                    conn.write_all(body.as_bytes()).unwrap();
                });
            }
        });
        peak.load(SeqCst)
    });
    let endpoint = Endpoint::new(Api::OpenAi, base, None).unwrap();
    let cfg = Config {
        providers: [("custom".into(), endpoint)].into(),
    };
    let catalog = cfg.discover().await;
    let endpoint = &catalog.models[0].endpoint;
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
    assert_eq!(server.join().unwrap(), 2);
    assert!(catalog.models[0].limits().contains("2 parallel"));
}

#[cfg(feature = "cli")]
#[test]
fn cli_uses_host_git_and_environment_unless_sandbox_is_requested() {
    for sandbox in [false, true] {
        let home = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        std::fs::write(
            home.path().join(".gitconfig"),
            "[user]\n name = HostFixture\n",
        )
        .unwrap();
        let command = r#"printf '%s ' "${RUPI_TEST_SCOPE:-isolated}"; git config --global --get user.name || echo missing"#;
        let (url, server) = server(vec![
            json!({"data":[{"id":"fixture"}]}).to_string(),
            json!({"choices":[{"message":{"tool_calls":[{"id":"check","function":{
                "name":"bash","arguments":json!({"command":command}).to_string()
            }}]}}]})
            .to_string(),
            json!({"choices":[{"message":{"content":"done"}}]}).to_string(),
        ]);
        let mut cli = std::process::Command::new(env!("CARGO_BIN_EXE_rupi"));
        cli.current_dir(project.path())
            .env("HOME", home.path())
            .env("RUPI_TEST_SCOPE", "host")
            .env_remove("GIT_CONFIG_GLOBAL")
            .env_remove("BASH_ENV")
            .args([
                "--base-url",
                &url,
                "--access",
                "yolo",
                "--no-log",
                "-p",
                "check",
            ]);
        if sandbox {
            cli.arg("--sandbox");
        }
        let output = cli.output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let requests = server.join().unwrap();
        let result = requests[2].1["messages"]
            .as_array()
            .unwrap()
            .last()
            .unwrap();
        assert_eq!(
            result["content"].as_str().unwrap().trim(),
            if sandbox {
                "isolated missing"
            } else {
                "host HostFixture"
            }
        );
    }
}

#[test]
fn json_cli_distinguishes_blocked_rejected_and_recovered_runs() {
    let d = tempfile::tempdir().unwrap();
    let tool = |id: &str, name: &str, args: Value| {
        json!({"choices":[{"message":{"tool_calls":[{"id":id,"function":{"name":name,"arguments":args.to_string()}}]}}]}).to_string()
    };
    let answer = json!({"choices":[{"message":{"content":"done"}}]}).to_string();
    for (flag, code, status, replies) in [
        (
            "--goal",
            2,
            "blocked",
            vec![tool(
                "a",
                "finish_goal",
                json!({"status":"blocked","summary":"no access","evidence":"missing"}),
            )],
        ),
        (
            "--access=read",
            1,
            "failed",
            vec![
                tool("b", "write", json!({"path":"foo","content":"oops"})),
                answer.clone(),
            ],
        ),
        (
            "--access=yolo",
            1,
            "failed",
            vec![
                tool("a", "bash", json!({"command":"exit 7"})),
                tool("b", "bash", json!({"command":"pwd"})),
                answer.clone(),
            ],
        ),
        (
            "--access=yolo",
            0,
            "completed",
            vec![
                tool("c", "bash", json!({"command":"test -f ready"})),
                tool("fix", "bash", json!({"command":"touch ready"})),
                tool("d", "bash", json!({"command":"test -f ready"})),
                answer,
            ],
        ),
    ] {
        let mut responses = vec![json!({"data":[{"id":"mock"}]}).to_string()];
        responses.extend(replies);
        let (url, h) = server(responses);
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_rupi"))
            .current_dir(d.path())
            .args([
                "--base-url",
                &url,
                "--no-stream",
                "--json",
                flag,
                "-p",
                "test",
            ])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(code), "{out:?}");
        let events = String::from_utf8(out.stdout)
            .unwrap()
            .lines()
            .map(|s| serde_json::from_str::<Value>(s).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(events[0]["type"], "tool_result");
        if status == "completed" {
            assert_eq!(events[2]["resolves"][0], events[0]["check_id"]);
        }
        assert_eq!(events.last().unwrap()["status"], status);
        h.join().unwrap();
    }
    assert!(!d.path().join("foo").exists());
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
