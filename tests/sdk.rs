use anyhow::Result;
use rupi::{sdk::*, *};
use serde_json::json;
use std::sync::Arc;
struct Research;
#[async_trait::async_trait]
impl Model for Research {
    async fn complete(&self, r: Request<'_>) -> Result<Reply> {
        assert_eq!(r.tools.len(), 1);
        assert_eq!(r.tools[0].name, "papers");
        assert_eq!(r.system, "research");
        if let Some(Message::Results(results)) = r.messages.last() {
            assert_eq!(results[0].content, "paper on Rust");
            assert_eq!(results[0].id, "abc");
            return Ok(Reply {
                text: "source found".into(),
                ..Default::default()
            });
        }
        Ok(Reply {
            calls: vec![Call {
                id: "abc".into(),
                name: "papers".into(),
                args: json!({"q":"Rust"}),
            }],
            ..Default::default()
        })
    }
}
#[tokio::test]
async fn custom_loop_has_no_implicit_coding_tools() {
    let mut d = Driver::new(Arc::new(Research), "research");
    d.tools
        .register(
            Tool::new(
                "papers",
                "find papers",
                json!({"q":{"type":"string"}}),
                &["q"],
            ),
            |args| async move { Ok(format!("paper on {}", args["q"].as_str().unwrap())) },
        )
        .unwrap();
    d.user("research Rust").unwrap();
    let first = d.step().await.unwrap();
    assert_eq!(first.calls.len(), 1);
    let results = d.tools.execute(&first.calls).await;
    d.results(results).unwrap();
    assert_eq!(d.step().await.unwrap().text, "source found");
}

#[tokio::test]
async fn custom_loop_can_deny_and_reject_out_of_order_results() {
    let mut driver = Driver::new(Arc::new(Research), "research");
    let t = Tool::new("papers", "find papers", json!({}), &[]);
    driver
        .tools
        .register(t.clone(), |_| async { Ok("allowed".into()) })
        .unwrap();
    assert!(
        driver
            .tools
            .register(t, |_| async { Ok("duplicate".into()) })
            .is_err()
    );
    driver.user("question").unwrap();
    let first = driver.step().await.unwrap();
    assert!(driver.step().await.is_err());
    assert!(driver.user("interrupt").is_err());
    assert!(driver.results(vec![]).is_err());
    let denied = ToolResult::from_call(&first.calls[0], Err(anyhow::anyhow!("denied")));
    assert!(denied.error);
    driver.results(vec![denied]).unwrap();
    assert!(driver.pending().is_empty());
}

fn lookup(id: &str) -> Call {
    Call {
        id: id.into(),
        name: "papers".into(),
        args: json!({"id":id}),
    }
}

#[tokio::test]
async fn restoring_preserves_pending_calls_and_is_atomic() {
    let mut d = Driver::new(Arc::new(Research), "research");
    let transcript = vec![
        Message::User("sources".into()),
        Message::Assistant(Reply {
            calls: vec![lookup("1"), lookup("2")],
            ..Default::default()
        }),
    ];
    d.restore(transcript.clone()).unwrap();
    assert_eq!(d.pending().len(), 2);
    assert!(d.step().await.is_err());
    let mut broken = transcript.clone();
    broken.push(Message::User("skipped answers".into()));
    assert!(d.restore(broken).is_err());
    assert_eq!(d.pending()[0].id, "1");
    let results = d.tools.execute(d.pending()).await;
    let mut reversed = results.clone();
    reversed.reverse();
    let mut broken = transcript.clone();
    broken.push(Message::Results(reversed));
    assert!(d.restore(broken).is_err());
    assert_eq!(d.messages().len(), 2);
    d.results(results).unwrap();
    d.restore(d.messages().to_vec()).unwrap();
    assert!(d.pending().is_empty());
}
#[tokio::test]
async fn parallel_tools_respect_limit_and_return_in_call_order() {
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let max = peak.clone();
    let mut tools = ToolSet::default();
    tools
        .register(Tool::new("papers", "lookup", json!({}), &[]), move |args| {
            let (active, peak) = (active.clone(), peak.clone());
            async move {
                peak.fetch_max(active.fetch_add(1, SeqCst) + 1, SeqCst);
                let id = args["id"].as_str().unwrap();
                tokio::time::sleep(std::time::Duration::from_millis(if id == "a" {
                    25
                } else {
                    1
                }))
                .await;
                active.fetch_sub(1, SeqCst);
                Ok(id.to_owned())
            }
        })
        .unwrap();
    let calls = ["a", "b", "c", "d"].map(lookup);
    let results = tools
        .execute_parallel(&calls, std::num::NonZeroUsize::new(2).unwrap())
        .await;
    assert_eq!(max.load(SeqCst), 2);
    assert_eq!(
        results
            .iter()
            .map(|r| r.content.as_str())
            .collect::<Vec<_>>(),
        ["a", "b", "c", "d"]
    );
}

#[tokio::test]
async fn observers_receive_each_answer_once_before_usage_even_for_non_streaming_models()
-> Result<()> {
    #[derive(Default)]
    struct Capture(std::sync::Mutex<Vec<String>>);
    impl Observer for Capture {
        fn event(&self, _: &str, event: Event<'_>) {
            let text = match event {
                Event::Delta(text) => text.to_owned(),
                Event::Usage { .. } => "end".to_owned(),
                _ => return,
            };
            self.0.lock().unwrap().push(text);
        }
    }
    struct Provider(bool);
    #[async_trait::async_trait]
    impl Model for Provider {
        async fn complete(&self, r: Request<'_>) -> Result<Reply> {
            (r.delta)("");
            if self.0 {
                (r.delta)("plan");
                (r.delta)(" ready");
            }
            Ok(Reply {
                text: "plan ready".into(),
                ..Default::default()
            })
        }
    }
    for (stream, expected) in [
        (false, vec!["plan ready", "end"]),
        (true, vec!["plan", " ready", "end"]),
    ] {
        let capture = Arc::new(Capture::default());
        let mut driver = Driver::new(Arc::new(Provider(stream)), "test");
        driver.observer = capture.clone();
        driver.user("plan")?;
        driver.step().await?;
        assert_eq!(*capture.0.lock().unwrap(), expected);
    }
    Ok(())
}
