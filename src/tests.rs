use super::*;

#[test]
fn web_key_is_never_parsed_as_the_prompt() {
    let cli = Cli::try_parse_from([
        "rupi",
        "--base-url",
        "http://127.0.0.1:8080/v1",
        "--web",
        "test-exa-key",
    ])
    .unwrap();
    assert!(cli.prompt.is_empty());
    let cli = Cli::try_parse_from(["rupi", "--web", "--", "look up this topic"]).unwrap();
    assert_eq!(cli.prompt, ["look up this topic"]);
}

#[tokio::test(start_paused = true)]
async fn verbose_ticks_keep_one_request_and_forward_its_stream() -> Result<()> {
    use std::sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    };
    use tokio::time::{Duration, sleep};
    struct Slow(AtomicBool);
    #[async_trait::async_trait]
    impl Model for Slow {
        async fn complete(&self, r: Request<'_>) -> Result<Reply> {
            assert!(!self.0.swap(true, Ordering::Relaxed), "replayed request");
            (r.thinking)("thinking");
            sleep(Duration::from_secs(35)).await;
            (r.progress)(ToolProgress {
                name: "write",
                bytes: 24,
                added: 24,
            });
            sleep(Duration::from_secs(30)).await;
            (r.delta)("done");
            Ok(Reply {
                text: "done".into(),
                ..Default::default()
            })
        }
    }
    let events = Mutex::new(Vec::new());
    let reply = VerboseModel(Arc::new(Slow(AtomicBool::new(false))))
        .complete(Request {
            agent: "tests",
            system: "",
            messages: &[],
            tools: &[],
            options: Default::default(),
            thinking: &|s| events.lock().unwrap().push(s.to_owned()),
            progress: &|p| {
                events
                    .lock()
                    .unwrap()
                    .push(format!("{} {}", p.name, p.added))
            },
            delta: &|s| events.lock().unwrap().push(s.to_owned()),
        })
        .await?;
    assert_eq!(reply.text, "done");
    assert_eq!(
        events.into_inner().unwrap(),
        ["thinking", "write 24", "done"]
    );
    Ok(())
}
