use super::*;
use std::{sync::OnceLock, time::Duration};

#[derive(Clone, Copy)]
enum FirstOutput {
    Text,
    Thinking,
    Tool,
    Failed,
    Cancelled,
    Stalled,
}

#[derive(Clone, Copy, PartialEq)]
enum Launch {
    Opening,
    Dependency,
    FollowUp,
}

struct StartTimes {
    output: FirstOutput,
    shared: bool,
    launch: Launch,
    resumed: OnceLock<tokio::time::Instant>,
    start: OnceLock<tokio::time::Instant>,
    second: OnceLock<tokio::time::Instant>,
    sibling: tokio::sync::Notify,
    input: OnceLock<SwarmInput>,
}

impl Observer for StartTimes {
    fn event(&self, _: &str, event: Event<'_>) {
        if let Event::Swarm(input) = event {
            self.input.get_or_init(|| input);
        }
    }
}

#[async_trait::async_trait]
impl Model for StartTimes {
    fn worker_roster_boundary(&self) -> bool {
        self.launch != Launch::Opening
    }

    fn worker_prefill_timeout(&self, batch_size: usize) -> Duration {
        assert_eq!(batch_size, 2);
        Duration::from_secs(2)
    }
    fn worker_project_prefill_timeout(&self, batch_size: usize) -> Duration {
        assert_eq!(batch_size, 2);
        Duration::from_secs(4)
    }

    async fn complete(&self, r: Request<'_>) -> Result<Reply> {
        match r.agent {
            "lead" if !batch_reports(r.messages).contains("first") => {
                if !r.tools.iter().any(|t| t.name == "subagent") {
                    return Ok(call("ls", json!({})));
                }
                if self.launch == Launch::FollowUp {
                    if batch_reports(r.messages).is_empty() {
                        return Ok(call(
                            "subagent",
                            json!({"tasks":[{"name":"owner","task":"inspect"}]}),
                        ));
                    }
                    if !format!("{:?}", r.messages).contains("Report: inspected") {
                        return Ok(call("board", json!({"wait":1})));
                    }
                }
                let mut args = json!({"tasks":[
                    {"name":"first","task":"check logic"},
                    {"name":"second","task":"check tests"}
                ]});
                if self.shared {
                    args["shared"] = json!("Check both empty and malformed inputs.");
                }
                if self.launch == Launch::Dependency {
                    let tasks = args["tasks"].as_array_mut().unwrap();
                    for t in tasks.iter_mut() {
                        t["after"] = json!(["setup"]);
                    }
                    tasks.push(json!({"name":"setup","task":"identify the interface"}));
                } else if self.launch == Launch::FollowUp {
                    args["tasks"]
                        .as_array_mut()
                        .unwrap()
                        .insert(0, json!({"name":"owner","task":"follow up"}));
                }
                return Ok(call("subagent", args));
            }
            "owner" => {
                if format!("{:?}", r.messages).contains("follow up") {
                    self.resumed.set(tokio::time::Instant::now()).unwrap();
                    (r.delta)("resumed");
                }
                return Ok(say("inspected"));
            }
            "first" => {
                self.start.set(tokio::time::Instant::now()).unwrap();
                // Some providers start by opening an empty reasoning block.
                (r.thinking)("");
                tokio::time::sleep(Duration::from_millis(100)).await;
                match self.output {
                    FirstOutput::Text => (r.delta)("started"),
                    FirstOutput::Thinking => (r.thinking)("starting"),
                    FirstOutput::Tool => (r.progress)(ToolProgress {
                        name: "read",
                        bytes: 1,
                        added: 1,
                    }),
                    FirstOutput::Failed => anyhow::bail!("provider error"),
                    FirstOutput::Cancelled => {
                        self.input.get().unwrap().cancel("first").unwrap();
                        return std::future::pending().await;
                    }
                    FirstOutput::Stalled => (),
                }
                // Waiting for this reply to finish before starting the next
                // worker would deadlock the team.
                tokio::time::timeout(Duration::from_secs(5), self.sibling.notified()).await?;
            }
            "second" => {
                self.second.set(tokio::time::Instant::now()).unwrap();
                self.sibling.notify_one();
            }
            _ => (),
        }
        Ok(say("done"))
    }
}

#[tokio::test(start_paused = true)]
async fn shared_worker_prefill_ends_on_output_failure_or_timeout() -> Result<()> {
    use FirstOutput::*;
    enum Prefix {
        Project,
        Shared,
        Neither,
    }
    use Prefix::*;
    for (mode, prefix, output, expected_ms) in [
        (Mode::Chat, Project, Text, 100),
        (Mode::Swarm, Project, Thinking, 100),
        (Mode::Swarm, Project, Tool, 100),
        (Mode::Chat, Project, Failed, 100),
        (Mode::Swarm, Project, Cancelled, 100),
        (Mode::Chat, Project, Stalled, 4000),
        (Mode::Swarm, Neither, Stalled, 0),
        (Mode::Swarm, Shared, Tool, 100),
        (Mode::Chat, Shared, Stalled, 2000),
    ] {
        let dir = tempfile::tempdir()?;
        if matches!(prefix, Project) {
            std::fs::write(dir.path().join("AGENTS.md"), "project rules")?;
        }
        let mut a = agent(&dir);
        let model = Arc::new(StartTimes {
            output,
            shared: matches!(prefix, Shared),
            launch: Launch::Opening,
            resumed: OnceLock::new(),
            start: OnceLock::new(),
            second: OnceLock::new(),
            sibling: Default::default(),
            input: OnceLock::new(),
        });
        a.model = model.clone();
        a.observer = model.clone();
        a.run(&mut Session::default(), "check the project", mode)
            .await?;
        let elapsed = model
            .second
            .get()
            .unwrap()
            .duration_since(*model.start.get().unwrap());
        assert_eq!(elapsed, Duration::from_millis(expected_ms), "{mode:?}");
    }
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn later_project_prefill_only_waits_for_fresh_peers() -> Result<()> {
    for launch in [Launch::Dependency, Launch::FollowUp] {
        let dir = tempfile::tempdir()?;
        std::fs::write(dir.path().join("AGENTS.md"), "project rules")?;
        let mut a = agent(&dir);
        a.workflow = launch == Launch::Dependency;
        let model = Arc::new(StartTimes {
            output: FirstOutput::Text,
            shared: true,
            launch,
            resumed: OnceLock::new(),
            start: OnceLock::new(),
            second: OnceLock::new(),
            sibling: Default::default(),
            input: OnceLock::new(),
        });
        a.model = model.clone();
        a.run(&mut Session::default(), "check the project", Mode::Swarm)
            .await?;
        assert_eq!(
            *model.second.get().unwrap() - *model.start.get().unwrap(),
            Duration::from_millis(100)
        );
        if launch == Launch::FollowUp {
            assert_eq!(model.resumed.get(), model.start.get());
        }
    }
    Ok(())
}

const TEAM_SIZE: usize = 16;
struct Ring(tokio::sync::Barrier);
#[async_trait::async_trait]
impl Model for Ring {
    async fn complete(&self, r: Request<'_>) -> Result<Reply> {
        let results = r
            .messages
            .iter()
            .filter_map(|m| match m {
                Message::Results(rs) => Some(&rs[0]),
                _ => None,
            })
            .collect::<Vec<_>>();
        for result in &results {
            assert!(!result.error, "{}: {}", r.agent, result.content);
        }
        let last = results.last().map(|x| x.name.as_str());
        let wait = || call("board", json!({"wait":5}));
        if r.agent == "lead" {
            return Ok(match last {
                None => call(
                    "subagent",
                    json!({"tasks":(0..TEAM_SIZE).map(|i|json!({"name":format!("w{i}"),"task":"record your own token"})).collect::<Vec<_>>()}),
                ),
                Some("subagent") => {
                    self.0.wait().await;
                    call("write", json!({"path":"lead","content":"working too"}))
                }
                Some("bash") => {
                    let count = results
                        .last()
                        .unwrap()
                        .content
                        .trim()
                        .parse::<usize>()
                        .unwrap();
                    assert_eq!(count, TEAM_SIZE);
                    say("integrated")
                }
                _ if format!("{:?}", r.messages)
                    .matches("Report: delivered")
                    .count()
                    == TEAM_SIZE =>
                {
                    call("bash", json!({"command":"cat workers/*.txt | wc -l"}))
                }
                _ => wait(),
            });
        }
        let i = r.agent[1..].parse::<usize>().unwrap();
        let next = format!("w{}", (i + 1) % TEAM_SIZE);
        let previous = format!("w{}", (i + TEAM_SIZE - 1) % TEAM_SIZE);
        let proof = format!("{previous} → {}: ready", r.agent);
        Ok(match last {
            None => {
                // The lead and all workers must be in flight at the same time.
                self.0.wait().await;
                call(
                    "bash",
                    json!({"command":format!(r#"printf '%s' '{}' >"$TMPDIR/token""#, r.agent)}),
                )
            }
            Some("bash") if results.len() == 1 => {
                call("bash", json!({"command":r#"cat "$TMPDIR/token""#}))
            }
            Some("bash") => {
                assert_eq!(results.last().unwrap().content, r.agent);
                call("post", json!({"to":next,"message":"ready"}))
            }
            Some("write") => say("delivered"),
            _ if format!("{:?}", r.messages).contains(&proof) => call(
                "write",
                json!({"path":format!("workers/{}.txt",r.agent),"content":format!("{previous} delivered to {}\n",r.agent)}),
            ),
            _ => wait(),
        })
    }
}
#[tokio::test]
async fn sixteen_workers_exchange_direct_posts_share_code_and_isolate_scratch() {
    let dir = tempfile::tempdir().unwrap();
    let mut agent = agent(&dir);
    agent.workers = TEAM_SIZE;
    agent.max_steps = 64;
    agent.access = Access::All;
    agent.model = Arc::new(Ring(tokio::sync::Barrier::new(TEAM_SIZE + 1)));
    let mut session = Session::default();
    let report = tokio::time::timeout(
        std::time::Duration::from_secs(20),
        agent.run(&mut session, "team", Mode::Swarm),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(report, "integrated");
    assert_eq!(session.posts.len(), 3 * TEAM_SIZE);
    let changes = session
        .posts
        .iter()
        .filter(|p| p.message.starts_with("[Progress]"))
        .collect::<Vec<_>>();
    assert_eq!(changes.len(), TEAM_SIZE);
    assert!(changes.iter().all(|p| p.to.as_deref() == Some("lead")
        && p.message.contains(&format!("workers/{}.txt", p.from))
        && !p.message.contains("token")));
    assert_eq!(
        std::fs::read_to_string(dir.path().join("lead")).unwrap(),
        "working too"
    );
    assert!(!dir.path().join("$TMPDIR").exists());
    for i in 0..TEAM_SIZE {
        assert_eq!(
            std::fs::read_to_string(dir.path().join(format!("workers/w{i}.txt"))).unwrap(),
            format!("w{} delivered to w{i}\n", (i + TEAM_SIZE - 1) % TEAM_SIZE)
        );
    }
}
