use super::*;

#[tokio::test]
async fn a_finding_for_an_idle_worker_reaches_the_lead_and_survives_reassignment() -> Result<()> {
    let d = tempfile::tempdir()?;
    let mut a = agent(&d);
    a.workers = 1;
    a.max_steps = 16;
    a.model = respond(|r| {
        let history = format!("{:?}", r.messages);
        let finding = "check → fix: shutdown can overlap";
        let assign = |name, task| call("subagent", json!({"tasks":[{"name":name,"task":task}]}));
        let wait = || call("board", json!({"wait":20}));
        let note = |to, message| call("post", json!({"to":to,"message":message}));
        match r.agent {
            "fix" if history.contains("revisit the issue") => {
                assert_eq!(history.matches(finding).count(), 1, "{history}");
                assert!(history.contains("first pass"));
                Ok(say("rechecked"))
            }
            "fix" => Ok(say("first pass")),
            "check" => {
                let posts: Vec<_> = r
                    .messages
                    .iter()
                    .filter_map(|m| match m {
                        Message::Results(rs) if rs[0].name == "post" => Some(&rs[0]),
                        _ => None,
                    })
                    .collect();
                Ok(match posts.as_slice() {
                    [] => note("typo", "invalid address"),
                    [unknown] => {
                        assert!(unknown.error);
                        note("fix", "shutdown can overlap")
                    }
                    [_, sent] => {
                        assert!(
                            !sent.error
                                && sent.content.contains("idle")
                                && sent.content.contains("lead"),
                            "{sent:?}"
                        );
                        if history.contains("lead → check: received") {
                            say("verification done")
                        } else {
                            wait()
                        }
                    }
                    _ => panic!("{history}"),
                })
            }
            "lead" if r.tools.len() == 1 && r.tools[0].name == "subagent" => {
                Ok(assign("fix", "initial implementation"))
            }
            "lead" if history.contains("Report: rechecked") => Ok(say("integrated")),
            "lead" if history.contains("revisit the issue") => Ok(wait()),
            "lead" if history.contains("Report: verification done") => {
                Ok(assign("fix", "revisit the issue"))
            }
            "lead" if history.contains(finding) && !history.contains("received") => {
                Ok(note("check", "received"))
            }
            "lead"
                if history.contains("Report: first pass")
                    && !history.contains("verify shutdown") =>
            {
                Ok(assign("check", "verify shutdown"))
            }
            "lead" => Ok(wait()),
            _ => panic!("unexpected worker {}", r.agent),
        }
    });
    let mut session = Session::default();
    let answer = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        a.run(&mut session, "implement then verify", Mode::Swarm),
    )
    .await??;
    assert_eq!(answer, "integrated");
    assert_eq!(
        session
            .posts
            .iter()
            .filter(|p| p.to.as_deref() == Some("fix"))
            .count(),
        1
    );
    assert!(
        !session
            .posts
            .iter()
            .any(|p| p.to.as_deref() == Some("typo"))
    );
    Ok(())
}

struct LiveLead;
#[async_trait::async_trait]
impl Model for LiveLead {
    async fn complete(&self, r: Request<'_>) -> Result<Reply> {
        let history = format!("{:?}", r.messages);
        let calls = r
            .messages
            .iter()
            .filter(|m| matches!(m, Message::Assistant(_)))
            .count();
        Ok(match r.agent {
            "lead" => match calls {
                0 => call(
                    "subagent",
                    json!({"tasks":[{"name":"first","task":"wait for guidance"},{"name":"qa","task":"review the plan"}]}),
                ),
                1 => {
                    assert!(history.contains("Started"));
                    call("post", json!({"message":"proceed","to":"first"}))
                }
                2 => call(
                    "subagent",
                    json!({"tasks":[{"name":"second","task":"join"}]}),
                ),
                _ if history.contains("received guidance") && history.contains("second report") => {
                    say("integrated")
                }
                _ => say("early answer"),
            },
            "first" if history.contains("proceed") => say("received guidance"),
            "first" => call("board", json!({"wait":15})),
            "second" => say("second report"),
            "qa" => say("ready"),
            _ => panic!(),
        })
    }
}
#[tokio::test]
async fn lead_sends_guidance_and_starts_more_work_before_join() {
    let d = tempfile::tempdir().unwrap();
    let mut a = agent(&d);
    a.model = Arc::new(LiveLead);
    let mut s = Session::default();
    let answer = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        a.run(&mut s, "coordinate", Mode::Swarm),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(answer, "integrated");
    assert!(
        s.posts
            .iter()
            .any(|p| p.from == "lead" && p.to.as_deref() == Some("first"))
    );
}

#[derive(Default)]
struct PostLog(std::sync::Mutex<Vec<(String, PostKind)>>);
impl Observer for PostLog {
    fn board_post(&self, who: &str, _: &Post, kind: PostKind) {
        self.0.lock().unwrap().push((who.into(), kind))
    }
}

struct Team;
#[async_trait::async_trait]
impl Model for Team {
    async fn complete(&self, r: Request<'_>) -> Result<Reply> {
        let history = format!("{:?}", r.messages);
        let steps = r
            .messages
            .iter()
            .filter(|m| matches!(m, Message::Assistant(_)))
            .count();
        Ok(match r.agent {
            "lead" if steps == 0 => call(
                "subagent",
                json!({"tasks":[
                    {"name":"api","task":"check the interface"},
                    {"name":"client","task":"write the client"},
                    {"name":"docs","task":"write docs"}
                ]}),
            ),
            "lead"
                if history.contains("client checked")
                    && history.contains("docs done")
                    && history.contains("api done") =>
            {
                assert_eq!(history.matches("api → client").count(), 1);
                say("integrated")
            }
            "lead" => call("board", json!({"wait":10})),
            "api" if steps == 0 => {
                assert!(
                    r.system.contains("failed approaches") && r.system.contains("lead sees"),
                    "{}",
                    r.system
                );
                call("post", json!({"to":"client","message":"use fetch_v2"}))
            }
            "api" => say("api done"),
            "client" if history.contains("use fetch_v2") && !history.contains("fetch_v2();") => {
                call("write", json!({"path":"client.rs","content":"fetch_v2();"}))
            }
            "client" if history.contains("fetch_v2();") => say("client checked"),
            "client" => call("board", json!({"wait":10})),
            "docs" => {
                assert!(!history.contains("fetch_v2"));
                say("docs done")
            }
            _ => panic!(),
        })
    }
}
#[tokio::test]
async fn peer_message_changes_implementation_while_lead_waits() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = agent(&dir);
    a.model = Arc::new(Team);
    let log = Arc::new(PostLog::default());
    a.observer = log.clone();
    a.access = Access::Write;
    let answer = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        a.run(&mut Session::default(), "coordinate peers", Mode::Swarm),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(answer, "integrated");
    let posts = log.0.lock().unwrap();
    let kinds = |name: &str| {
        posts
            .iter()
            .filter_map(|(who, kind)| (who == name).then_some(*kind))
            .collect::<Vec<_>>()
    };
    assert_eq!(kinds("api"), [PostKind::Update, PostKind::Report]);
    assert_eq!(kinds("client"), [PostKind::FirstEdit, PostKind::Report]);
    assert_eq!(kinds("docs"), [PostKind::Report]);
    assert_eq!(
        std::fs::read_to_string(dir.path().join("client.rs")).unwrap(),
        "fetch_v2();"
    );
}

#[derive(Default)]
struct Steer {
    input: std::sync::Mutex<Option<SwarmInput>>,
}
impl Observer for Steer {
    fn event(&self, agent: &str, event: Event<'_>) {
        match event {
            Event::Swarm(sender) => *self.input.lock().unwrap() = Some(sender),
            Event::Start(_) if agent == "ui" => self
                .input
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .post(Some("ui"), "use the compact layout")
                .unwrap(),
            _ => (),
        }
    }
}
#[async_trait::async_trait]
impl Model for Steer {
    async fn complete(&self, r: Request<'_>) -> Result<Reply> {
        let history = format!("{:?}", r.messages);
        Ok(match r.agent {
            "lead" if r.messages.len() == 1 => call(
                "subagent",
                json!({"tasks":[{"name":"ui","task":"update layout"}]}),
            ),
            "lead" if history.contains("Report: compact ready") => say("integrated"),
            "ui" if history.contains("you → ui: use the compact layout") => {
                // Check the board after an automatic delivery. The first
                // explicit check should return immediately with that message.
                match r.messages.last() {
                    Some(Message::Results(results)) if results[0].name == "board" => {
                        assert!(
                            results[0]
                                .content
                                .contains("you → ui: use the compact layout")
                        );
                        say("compact ready")
                    }
                    _ => call("board", json!({"wait":30})),
                }
            }
            _ => call("board", json!({"wait":10})),
        })
    }
}
#[tokio::test]
async fn user_can_steer_a_worker_and_sender_expires_with_the_swarm() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = agent(&dir);
    let steer = Arc::new(Steer::default());
    a.workers = 1;
    a.model = steer.clone();
    a.observer = steer.clone();
    let mut s = Session::default();
    let answer = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        a.run(&mut s, "mobile", Mode::Swarm),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(answer, "integrated");
    assert!(
        s.posts
            .iter()
            .any(|p| p.from == "you" && p.to.as_deref() == Some("ui"))
    );
    assert!(
        steer
            .input
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .post(None, "too late")
            .is_err()
    );
}

#[derive(Default)]
struct LatePost(std::sync::Mutex<Option<SwarmInput>>);
impl LatePost {
    fn send(&self, name: &str, message: &str) -> Result<()> {
        self.0
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .post(Some(name), message)
    }
}
impl Observer for LatePost {
    fn event(&self, _: &str, event: Event<'_>) {
        if let Event::Swarm(input) = event {
            *self.0.lock().unwrap() = Some(input);
        }
    }
}
#[async_trait::async_trait]
impl Model for LatePost {
    async fn complete(&self, r: Request<'_>) -> Result<Reply> {
        let history = format!("{:?}", r.messages);
        if r.agent == "dev" {
            return Ok(say("ready"));
        }
        if r.messages.len() == 1 {
            return Ok(call(
                "subagent",
                json!({"tasks":[{"name":"dev","task":"probe"}]}),
            ));
        }
        if !history.contains("Report: ready") {
            return Ok(call("board", json!({"wait":2})));
        }
        if history.contains("user correction") {
            return Ok(say("correction received"));
        }
        // No yield between queueing input and returning the candidate final
        // answer. The user has been told the message was accepted.
        self.send("lead", "user correction")?;
        Ok(say("premature"))
    }
}
#[tokio::test]
async fn a_post_in_the_last_delta_is_processed_before_the_lead_finishes() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = agent(&dir);
    let late = Arc::new(LatePost::default());
    a.workers = 1;
    a.model = late.clone();
    a.observer = late;
    let mut s = Session::default();
    let answer = a.run(&mut s, "go", Mode::Swarm).await.unwrap();
    assert_eq!(answer, "correction received");
    assert_eq!(s.posts.iter().filter(|p| p.from == "you").count(), 1);
}

struct LastStep(Arc<LatePost>);
#[async_trait::async_trait]
impl Model for LastStep {
    async fn complete(&self, r: Request<'_>) -> Result<Reply> {
        if r.agent == "dev" {
            if !r.tools.is_empty() {
                return Ok(call("ls", json!({})));
            }
            self.0.send("dev", "also test the client")?;
            tokio::task::yield_now().await;
            return Ok(say("server verified"));
        }
        if r.messages.len() == 1 {
            return Ok(call(
                "subagent",
                json!({"tasks":[{"name":"dev","task":"verify server"}]}),
            ));
        }
        if !r.tools.is_empty() {
            return Ok(call("board", json!({"wait":2})));
        }
        assert!(self.0.send("lead", "too late").is_err());
        Ok(say("lead done"))
    }
}
#[tokio::test]
async fn late_guidance_preserves_the_worker_report_and_identifies_unhandled_input() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = agent(&dir);
    let late = Arc::new(LatePost::default());
    a.workers = 1;
    a.max_steps = 3;
    a.model = Arc::new(LastStep(late.clone()));
    a.observer = late;
    let mut s = Session::default();
    a.run(&mut s, "go", Mode::Swarm).await.unwrap();
    let report = s.posts.iter().find(|p| p.from == "dev").unwrap();
    assert!(
        report.message.contains("server verified") && report.message.contains("unhandled"),
        "{report:?}"
    );
    assert!(s.posts.iter().any(|p| p.message == "also test the client"));
}

struct SlowCompiler;
#[async_trait::async_trait]
impl Model for SlowCompiler {
    async fn complete(&self, r: Request<'_>) -> Result<Reply> {
        if r.agent != "lead" {
            if r.messages.len() == 1 {
                return Ok(call("board", json!({})));
            }
            tokio::time::sleep(std::time::Duration::from_secs(240)).await;
            return Ok(say("compiled"));
        }
        let history = format!("{:?}", r.messages);
        if r.messages.len() == 1 {
            return Ok(call(
                "subagent",
                json!({"tasks":[{"name":"builder","task":"build it"}]}),
            ));
        }
        if history.contains("Report: compiled") {
            assert!(
                history.contains("generating") && history.contains("after board"),
                "{history}"
            );
            return Ok(say("verified"));
        }
        Ok(call("board", json!({"wait":30})))
    }
}
#[tokio::test(start_paused = true)]
async fn empty_board_polls_do_not_spend_the_leads_integration_budget() {
    let d = tempfile::tempdir().unwrap();
    let mut a = agent(&d);
    a.workers = 1;
    a.max_steps = 5;
    a.model = Arc::new(SlowCompiler);
    let started = tokio::time::Instant::now();
    let result = a
        .run(&mut Session::default(), "build", Mode::Swarm)
        .await
        .unwrap();
    assert_eq!(result, "verified");
    // A waiting lead resumes as soon as the worker reports.
    assert!(started.elapsed().as_secs() < 245);
}

#[tokio::test]
async fn invalid_direct_recipients_never_turn_into_broadcasts() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut a = agent(&dir);
    a.workers = 1;
    a.model = respond(|r| {
        if r.agent == "lead" && r.messages.len() == 1 {
            return Ok(call(
                "subagent",
                json!({"tasks":[{"name":"writer","task":"test direct delivery"}]}),
            ));
        }
        let previous = r.messages.iter().find_map(|m| match m {
            Message::Results(items) if items[0].name == "post" => Some(items),
            _ => None,
        });
        if let Some(results) = previous {
            let advice = if r.agent == "lead" {
                "Use subagent"
            } else {
                "Check board"
            };
            assert!(
                results[0].error && results[0].content.contains("to"),
                "{results:?}"
            );
            assert!(
                results[1].error && results[1].content.contains(advice),
                "{results:?}"
            );
            assert!(
                results[2].error && results[2].content.contains("wait"),
                "{results:?}"
            );
            assert!(results[3].error && results[3].content.contains("empty"));
            return Ok(say("checked"));
        }
        let post = r.tools.iter().find(|t| t.name == "post").unwrap();
        assert!(post.description.contains("4096 bytes"));
        assert!(post.description.contains("exact worker name"));
        assert!(post.description.contains("Omit 'to' to broadcast"));
        Ok(calls([
            ("post", json!({"to":["writer"], "message":"direct only"})),
            ("post", json!({"to":"all", "message":"absent"})),
            ("board", json!({"wait":-2})),
            ("post", json!({"message":"   "})),
        ]))
    });
    let mut session = Session::default();
    a.run(&mut session, "send privately", Mode::Swarm).await?;
    assert!(
        !session
            .posts
            .iter()
            .any(|p| p.message == "direct only" || p.message == "absent")
    );
    assert!(
        session
            .posts
            .iter()
            .any(|p| p.from == "writer" && p.message.contains("checked"))
    );
    Ok(())
}

#[tokio::test]
async fn long_worker_updates_reach_the_lead_without_resending_or_splitting_unicode() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut a = agent(&dir);
    a.workers = 1;
    let body = format!("first-{}-last", "界".repeat(24000));
    let expected = body.clone();
    a.model = respond(move |r| {
        if r.agent == "lead" {
            if r.tools.len() == 1 && r.tools[0].name == "subagent" {
                return Ok(call(
                    "subagent",
                    json!({"tasks":[{"name":"worker","task":"send findings"}]}),
                ));
            }
            if format!("{:?}", r.messages).contains("Report: delivered") {
                return Ok(say("received"));
            }
            return Ok(call("board", json!({"wait":1})));
        }
        if let Some(results) = r.messages.iter().find_map(|m| match m {
            Message::Results(items) if items[0].name == "post" => Some(items),
            _ => None,
        }) {
            assert!(results.iter().all(|r| !r.error), "{results:?}");
            return Ok(say("delivered"));
        }
        Ok(calls([
            ("post", json!({"to":"lead","message":"π".repeat(4097)})),
            ("post", json!({"to":"lead","message":body})),
        ]))
    });
    let mut session = Session::default();
    assert_eq!(
        a.run(&mut session, "send a long finding", Mode::Swarm)
            .await?,
        "received"
    );
    let updates: Vec<_> = session
        .posts
        .iter()
        .filter(|p| p.from == "worker" && !p.message.starts_with("Report:"))
        .collect();
    assert!(
        updates
            .iter()
            .all(|p| p.to.as_deref() == Some("lead") && p.message.len() <= 32 * 1024)
    );
    assert_eq!(updates[0].message, "π".repeat(4097));
    assert_eq!(
        updates[1..]
            .iter()
            .map(|p| p.message.as_str())
            .collect::<String>(),
        expected
    );
    Ok(())
}
