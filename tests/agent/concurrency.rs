use super::*;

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
