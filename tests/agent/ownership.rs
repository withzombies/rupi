use super::*;

#[tokio::test]
async fn a_swarm_can_reuse_the_idle_reader_then_editor_of_a_project_file() -> Result<()> {
    let d = tempfile::tempdir()?;
    std::fs::create_dir(d.path().join("src"))?;
    let file = d.path().canonicalize()?.join("src/order.rs");
    std::fs::write(&file, "old behavior")?;
    let mut a = agent(&d);
    a.access = Access::Write;
    a.workers = 1;
    a.max_steps = 24;
    a.model = respond(move |r| {
        let history = format!("{:?}", r.messages);
        for m in r.messages {
            if let Message::Results(rs) = m {
                assert!(!rs[0].error, "{}: {:?}", r.agent, rs[0]);
            }
        }
        let latest = r
            .messages
            .iter()
            .rev()
            .find_map(|m| match m {
                Message::User(s) if s.starts_with("[Swarm posts]") => Some(s.as_str()),
                Message::Results(rs) if rs[0].name == "board" => Some(rs[0].content.as_str()),
                _ => None,
            })
            .unwrap_or_default();
        match r.agent {
            "dev" if history.contains("final check") => {
                assert!(history.contains("found gap") && history.contains("change ready"));
                return Ok(say("verified by author"));
            }
            "dev" if history.contains("apply fix") => {
                assert!(history.contains("old behavior") && history.contains("found gap"));
                if history.contains("new behavior") {
                    return Ok(say("change ready"));
                }
                return Ok(call(
                    "edit",
                    json!({"path":"src/order.rs","oldText":"old behavior","newText":"new behavior"}),
                ));
            }
            "dev" if history.contains("old behavior") => return Ok(say("found gap")),
            "dev" => return Ok(call("read", json!({"path":"./src/order.rs"}))),
            "independent" => {
                assert!(!history.contains("old behavior"));
                return Ok(if history.contains("new behavior") {
                    say("independent pass")
                } else {
                    call("read", json!({"path":file}))
                });
            }
            "lead" => (),
            other => panic!("launched {other} instead of the worker with context"),
        }
        let delegate = r.tools.iter().find(|t| t.name == "subagent");
        let start = |task| call("subagent", json!({"tasks":[task]}));
        let reuse = |task| start(json!({"name":"fallback","reuse_for":"src/order.rs","task":task}));
        if r.tools.len() == 1 && delegate.is_some() {
            return Ok(start(json!({"name":"dev","task":"inspect the order"})));
        }
        if !history.contains("Started dev.") {
            return Ok(call("ls", json!({"path":"."})));
        }
        if history.contains("Report: verified by author") {
            return Ok(call(
                "finish_persistent",
                json!({
                    "status":"user_limit","limit":"stop after verification",
                    "summary":"done","evidence":"author verified"
                }),
            ));
        }
        if latest.contains("Report: independent pass") && !history.contains("final check") {
            assert!(latest.contains("dev edited \"src/order.rs\""), "{latest}");
            assert!(
                !latest.contains("independent read \"src/order.rs\""),
                "{latest}"
            );
            return Ok(reuse("final check"));
        }
        if latest.contains("Report: change ready") && !history.contains("Started independent.") {
            return Ok(start(
                json!({"name":"independent","task":"verify src/order.rs independently"}),
            ));
        }
        if latest.contains("Report: found gap") && !history.contains("apply fix") {
            assert!(latest.contains("dev read \"src/order.rs\""), "{latest}");
            let task = &delegate.unwrap().schema["properties"]["tasks"]["items"];
            assert_eq!(task["properties"]["reuse_for"]["type"], "string");
            return Ok(reuse("apply fix"));
        }
        Ok(call("board", json!({"wait":5})))
    });
    let answer = tokio::time::timeout(
        std::time::Duration::from_secs(4),
        a.run(
            &mut Session::default(),
            "fix the bug and stop after verification",
            Mode::PersistentSwarm,
        ),
    )
    .await??;
    assert!(answer.starts_with("done"), "{answer}");
    assert_eq!(
        std::fs::read_to_string(d.path().join("src/order.rs"))?,
        "new behavior"
    );
    Ok(())
}

struct Conflict;
#[async_trait::async_trait]
impl Model for Conflict {
    async fn complete(&self, r: Request<'_>) -> Result<Reply> {
        assert!(!r.tools.iter().any(|t| t.name == "bash"));
        Ok(match r.messages.last().unwrap() {
            _ if r.agent == "lead" && r.messages.len() > 1 => say(&batch_reports(r.messages)),
            Message::Results(items) => say(&items[0].content),
            _ if r.agent == "lead" => call(
                "subagent",
                json!({"tasks":[{"name":"one","task":"one"},{"name":"two","task":"two"}]}),
            ),
            _ => call("write", json!({"path":"shared","content":r.agent})),
        })
    }
}
#[tokio::test]
async fn concurrent_workers_cannot_clobber_one_another() {
    let d = tempfile::tempdir().unwrap();
    let mut a = agent(&d);
    a.access = Access::Write;
    a.model = Arc::new(Conflict);
    let report = a
        .run(&mut Session::default(), "do", Mode::Chat)
        .await
        .unwrap();
    assert_eq!(report.matches("Wrote").count(), 1);
    assert!(report.contains("owned by"));
}
struct Ownership {
    first_done: tokio::sync::Notify,
    worker_prompt: std::sync::Mutex<Option<String>>,
}
impl Observer for Ownership {
    fn event(&self, who: &str, e: Event<'_>) {
        if matches!(e, Event::Done) && who == "first" {
            self.first_done.notify_one()
        }
    }
}
#[async_trait::async_trait]
impl Model for Ownership {
    async fn complete(&self, r: Request<'_>) -> Result<Reply> {
        let history = format!("{:?}", r.messages);
        let steps = r
            .messages
            .iter()
            .filter(|m| matches!(m, Message::Assistant(_)))
            .count();
        if r.agent == "late" {
            let mut sys = self.worker_prompt.lock().unwrap();
            assert_eq!(sys.get_or_insert_with(|| r.system.to_owned()), r.system);
        }
        Ok(match r.agent {
            "lead" if steps == 0 => call(
                "subagent",
                json!({"tasks":[{"name":"first","task":"edit file"},{"name":"late","task":"another change"}]}),
            ),
            "lead" if history.contains("Report: follows up") => say("done"),
            "lead" if history.contains("Report: conflict") && !history.contains("follow up") => {
                call(
                    "subagent",
                    json!({"tasks":[{"name":"late","task":"follow up"}]}),
                )
            }
            "lead" => call("board", json!({"wait":1})),
            "first" if steps == 0 => call("write", json!({"path":"shared","content":"first"})),
            // A failed *later* mutation must leave the first writer's claim intact.
            "first" if steps == 1 => call(
                "edit",
                json!({"path":"shared","oldText":"missing","newText":"unused"}),
            ),
            "first" => say("first done"),
            "late" if steps == 0 => {
                self.first_done.notified().await;
                call("write", json!({"path":"shared","content":"stale"}))
            }
            "late" if steps == 1 => {
                assert!(history.contains("owned by first"), "{history}");
                say("conflict")
            }
            "late" if steps == 2 => {
                assert!(history.contains("another change") && history.contains("follow up"));
                call("read", json!({"path":"shared"}))
            }
            "late" if steps == 3 => {
                assert!(
                    matches!(r.messages.last(), Some(Message::Results(rs)) if rs[0].content == "first")
                );
                call("write", json!({"path":"shared","content":"fresh"}))
            }
            "late" => say("follows up"),
            _ => panic!(),
        })
    }
}
#[tokio::test]
async fn stale_siblings_are_blocked_and_idle_follow_up_keeps_context() {
    let d = tempfile::tempdir().unwrap();
    let mut a = agent(&d);
    let team = Arc::new(Ownership {
        first_done: tokio::sync::Notify::new(),
        worker_prompt: Default::default(),
    });
    a.model = team.clone();
    a.observer = team;
    a.access = Access::Write;
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        a.run(&mut Session::default(), "test", Mode::Swarm),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(result, "done");
    assert_eq!(
        std::fs::read_to_string(d.path().join("shared")).unwrap(),
        "fresh"
    );
}

#[derive(Default)]
struct Handoff {
    wrote: tokio::sync::Notify,
    finish: tokio::sync::Notify,
    idle: tokio::sync::Notify,
    integrated: tokio::sync::Notify,
}
impl Observer for Handoff {
    fn event(&self, who: &str, event: Event<'_>) {
        if who == "docs" && matches!(event, Event::Done) {
            self.idle.notify_one();
        }
    }
}
#[async_trait::async_trait]
impl Model for Handoff {
    async fn complete(&self, r: Request<'_>) -> Result<Reply> {
        let results: Vec<_> = r
            .messages
            .iter()
            .filter_map(|m| match m {
                Message::Results(v) => Some(&v[0]),
                _ => None,
            })
            .collect();
        let edit = || {
            call(
                "edit",
                json!({"path":"README","oldText":"draft","newText":"tested"}),
            )
        };
        let read = || call("read", json!({"path":"README"}));
        Ok(match (r.agent, results.len()) {
            ("docs", 0) => call("write", json!({"path":"README","content":"worker draft"})),
            ("docs", _) => {
                self.wrote.notify_one();
                self.finish.notified().await;
                say("docs done")
            }
            ("other", _) => {
                self.integrated.notified().await;
                say("other done")
            }
            ("lead", 0) => call(
                "subagent",
                json!({"tasks":[
                    {"name":"docs","task":"write docs"},{"name":"other","task":"other work"}
                ]}),
            ),
            ("lead", 1) => {
                self.wrote.notified().await;
                read()
            }
            ("lead", 2) => edit(),
            ("lead", 3) => {
                assert!(results[2].error);
                self.finish.notify_one();
                self.idle.notified().await;
                edit()
            }
            ("lead", 4) => {
                assert!(results[3].error, "stale read must not qualify");
                read()
            }
            ("lead", 5) => {
                assert_eq!(results[4].content, "worker draft");
                call("write", json!({"path":"README","content":"clobbered"}))
            }
            ("lead", 6) => {
                assert!(results[5].error, "must preserve the worker's other edits");
                call(
                    "subagent",
                    json!({"tasks":[{"name":"docs","task":"follow up"}]}),
                )
            }
            ("lead", 7) => {
                assert!(!results[6].error);
                let roster = &results[6].content;
                assert!(
                    roster.contains("docs (follow up") && roster.contains("Idle: []"),
                    "{roster}"
                );
                self.wrote.notified().await;
                edit()
            }
            ("lead", 8) => {
                assert!(results[7].error, "follow-up must invalidate handoff");
                self.finish.notify_one();
                self.idle.notified().await;
                read()
            }
            ("lead", 9) => {
                assert_eq!(results[8].content, "worker draft");
                edit()
            }
            ("lead", _) => {
                assert!(!results[9].error, "{}", results[9].content);
                self.integrated.notify_one();
                say("done")
            }
            _ => unreachable!(),
        })
    }
}
#[tokio::test]
async fn lead_can_integrate_after_a_fresh_read_while_an_unrelated_worker_runs() {
    let d = tempfile::tempdir().unwrap();
    let mut a = agent(&d);
    let handoff = Arc::new(Handoff::default());
    a.model = handoff.clone();
    a.observer = handoff;
    a.access = Access::Write;
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        a.run(&mut Session::default(), "team", Mode::Swarm),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(d.path().join("README")).unwrap(),
        "worker tested"
    );
}

struct FailedEdit(tokio::sync::Notify);
#[async_trait::async_trait]
impl Model for FailedEdit {
    async fn complete(&self, r: Request<'_>) -> Result<Reply> {
        let result = r.messages.iter().rev().find_map(|msg| match msg {
            Message::Results(results) => results.first(),
            _ => None,
        });
        Ok(match (r.agent, result) {
            ("lead", None) => call(
                "subagent",
                json!({"tasks":[{"name":"early","task":"edit shared"},{"name":"writer","task":"write shared"}]}),
            ),
            ("lead", _) => say("done"),
            ("early", None) => call(
                "edit",
                json!({"path":"shared","oldText":"missing","newText":"replacement"}),
            ),
            ("early", Some(result)) => {
                assert!(result.error);
                self.0.notify_one();
                say("no changes")
            }
            ("writer", None) => {
                self.0.notified().await;
                call("write", json!({"path":"shared","content":"created"}))
            }
            ("writer", Some(result)) => {
                assert!(!result.error, "{}", result.content);
                say("created")
            }
            _ => unreachable!(),
        })
    }
}
#[tokio::test]
async fn failed_first_edit_does_not_claim_a_file_from_its_writer() {
    for mode in [Mode::Chat, Mode::Swarm] {
        let d = tempfile::tempdir().unwrap();
        let mut a = agent(&d);
        a.model = Arc::new(FailedEdit(tokio::sync::Notify::new()));
        a.access = Access::Write;
        tokio::time::timeout(
            std::time::Duration::from_secs(3),
            a.run(&mut Session::default(), "go", mode),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(d.path().join("shared")).unwrap(),
            "created"
        );
    }
}
