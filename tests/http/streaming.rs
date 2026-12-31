use super::*;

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
                json!({"choices":[],"usage":{"prompt_tokens":177,"completion_tokens":23}}),
            ]),
            Api::Anthropic => sse(vec![
                json!({"type":"message_start","message":{"usage":{"input_tokens":117,"cache_read_input_tokens":60}}}),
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
        assert_eq!(reply.input_tokens, Some(177));
        assert_eq!(
            *observer.0.lock().unwrap(),
            ["thinking checking", "text done", "tokens 23"]
        );
        h.join().unwrap();
    }
}

#[tokio::test]
async fn opt_in_file_drafts_decode_only_code_and_never_dispatch_the_partial_call() {
    for api in [Api::OpenAi, Api::Anthropic] {
        let mut events = vec![];
        for (index, name, part) in [
            (
                0,
                "write",
                r#"{"path":"a.rs","content":"fn run() {\n\tprint!(\"ok\");\"#,
            ),
            (
                1,
                "edit",
                r#"{"path":"b.rs","edits":[{"oldText":"old","newText":"\u03bb();\n    still_typing();\uD83D\uDE"#,
            ),
            (
                2,
                "bash",
                r#"{"command":"echo private","content":"never show this"#,
            ),
            (
                3,
                "write",
                r#"{"path":"secret","metadata":{"content":"never show this"#,
            ),
            (
                4,
                "edit",
                r#"{"path":"c.rs","oldText":"    delete_this_line();\\"#,
            ),
        ] {
            if api == Api::OpenAi {
                events.push(json!({"choices":[{"delta":{"tool_calls":[{"index":index,"function":{"name":name,"arguments":part}}]}}]}));
            } else {
                events.push(json!({"type":"content_block_start","index":index,"content_block":{"type":"tool_use","name":name,"input":{}}}));
                events.push(json!({"type":"content_block_delta","index":index,"delta":{"type":"input_json_delta","partial_json":part}}));
            }
        }
        let (url, h) = server(vec![sse(events)]);
        let drafts = Arc::new(std::sync::Mutex::new(Vec::new()));
        let output = drafts.clone();
        let model = Endpoint::new(api, url, None)
            .unwrap()
            .model("m")
            .with_file_preview(move |_, draft| {
                output.lock().unwrap().push((
                    draft.path.to_owned(),
                    draft.field,
                    draft.text.to_owned(),
                ));
            });
        let mut driver = sdk::Driver::new(Arc::new(model), "test");
        driver.user("try a few files").unwrap();
        assert!(driver.step().await.is_err());
        assert!(driver.pending().is_empty());
        h.join().unwrap();
        assert_eq!(
            *drafts.lock().unwrap(),
            [
                (
                    "a.rs".into(),
                    FileField::Content,
                    "fn run() {\n\tprint!(\"ok\");".into()
                ),
                (
                    "b.rs".into(),
                    FileField::NewText,
                    "λ();\n    still_typing();".into()
                ),
                (
                    "c.rs".into(),
                    FileField::OldText,
                    "    delete_this_line();\\".into()
                ),
            ]
        );
    }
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
            // Empty deltas must not wake a waiting batch. Report the
            // first argument byte, then coalesce until the next 512 bytes.
            let rest = &part1[2..];
            let mut body = if api == Api::OpenAi {
                sse(vec![
                    json!({"choices":[{"delta":{"tool_calls":[{"function":{"name":"write","arguments":""},"index":0,"id":"call"}]}}]}),
                    json!({"choices":[{"delta":{"tool_calls":[{"function":{"arguments":"{"},"index":0}]}}]}),
                    json!({"choices":[{"delta":{"tool_calls":[{"function":{"arguments":"\""},"index":0}]}}]}),
                    json!({"choices":[{"delta":{"tool_calls":[{"function":{"arguments":rest},"index":0}]}}]}),
                    json!({"choices":[{"delta":{"tool_calls":[{"function":{"arguments":part2},"index":0}]}}]}),
                ])
            } else {
                sse(vec![
                    json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","name":"write","id":"call","input":{}}}),
                    json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":""}}),
                    json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{"}}),
                    json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"\""}}),
                    json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":rest}}),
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
                "write 1 1".to_owned(),
                format!("write {} {}", part1.len(), part1.len() - 1),
                format!("write {} {}", part1.len() + part2.len(), part2.len()),
            ];
            if complete {
                expected.push("called".into());
            }
            assert_eq!(*watch.0.lock().unwrap(), expected);
        }
    }
}
