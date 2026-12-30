use anyhow::Result;
use rupi::*;
use serde_json::{Value, json};
use std::sync::Arc;

struct Fake(tokio::sync::Barrier);
fn call(name: &str, args: Value) -> Reply {
    Reply {
        calls: vec![Call {
            id: "id".into(),
            name: name.into(),
            args,
        }],
        ..Default::default()
    }
}
fn say(text: &str) -> Reply {
    Reply {
        text: text.into(),
        ..Default::default()
    }
}
#[async_trait::async_trait]
impl Model for Fake {
    async fn complete(&self, r: Request<'_>) -> Result<Reply> {
        let Message::User(first) = &r.messages[0] else {
            panic!()
        };
        let first = first.lines().next().unwrap();
        if first == "plan" || r.system.contains("Plan only") {
            assert!(!r.system.contains("implement requested changes"));
            assert!(!r.system.contains("write a working first part"));
            assert!(r.system.contains("Plan only"));
        }
        let result = match r
            .messages
            .iter()
            .rev()
            .find(|m| matches!(m, Message::Results(_)))
            .unwrap_or(&r.messages[0])
        {
            Message::Results(v) => Some(&v[0]),
            _ => None,
        };
        if first == "goal" {
            assert!(r.tools.iter().any(|t| t.name == "finish_goal"));
            return Ok(if r.messages.len() == 1 {
                say("almost")
            } else {
                call(
                    "finish_goal",
                    json!({"status":"complete","summary":"done","evidence":"verified"}),
                )
            });
        }
        if r.agent == "lead" && first == "do it" && result.is_some() {
            let posts = r
                .messages
                .iter()
                .filter_map(|m| {
                    if let Message::User(s) = m {
                        Some(s.as_str())
                    } else {
                        None
                    }
                })
                .collect::<String>();
            return Ok(say(&posts));
        }
        if r.agent == "lead" {
            if let Some(result) = result {
                return Ok(say(&result.content));
            }
            return Ok(call(
                "subagent",
                json!({"tasks":[{"name":"a","task":"alpha"},{"name":"b","task":"beta"}]}),
            ));
        }
        if r.messages.len() == 1 {
            self.0.wait().await;
            if first == "alpha" && r.tools.iter().any(|t| t.name == "post") {
                return Ok(call("post", json!({"message":"hello","to":"b"})));
            }
            if first == "beta" && r.tools.iter().any(|t| t.name == "board") {
                return Ok(call("board", json!({"wait":2})));
            }
        }
        if let Some(result) = result {
            if result.name == "write" {
                return Ok(say(if result.error { "denied" } else { "written" }));
            }
            if result.name == "board" {
                assert!(result.content.contains("hello"))
            }
        }
        Ok(call("write", json!({"path":r.agent,"content":first})))
    }
}
fn agent(d: &tempfile::TempDir) -> Agent {
    Agent::new(
        Arc::new(Fake(tokio::sync::Barrier::new(2))),
        tools::Workspace::new(d.path()).unwrap(),
    )
}
#[tokio::test]
async fn parallel_writers_exchange_messages() {
    let d = tempfile::tempdir().unwrap();
    let mut a = agent(&d);
    a.access = Access::Write;
    let mut s = Session::default();
    let out = tokio::time::timeout(
        std::time::Duration::from_secs(4),
        a.run(&mut s, "do it", Mode::Swarm),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out.matches("written").count(), 2);
    assert_eq!(std::fs::read_to_string(d.path().join("b")).unwrap(), "beta");
    assert!(s.posts.iter().any(|p| p.message == "hello"));
}
#[tokio::test]
async fn plan_denies_even_forged_child_writes() {
    let d = tempfile::tempdir().unwrap();
    let mut a = agent(&d);
    a.access = Access::All;
    let out = a
        .run(&mut Session::default(), "plan", Mode::Plan)
        .await
        .unwrap();
    assert_eq!(out.matches("denied").count(), 2);
    assert!(!d.path().join("a").exists());
}
#[tokio::test]
async fn goal_requires_explicit_completion() {
    let d = tempfile::tempdir().unwrap();
    let mut a = agent(&d);
    a.max_steps = 1;
    assert!(
        a.run(&mut Session::default(), "goal", Mode::Goal)
            .await
            .is_err()
    );
    a.max_steps = 2;
    assert!(
        a.run(&mut Session::default(), "goal", Mode::Goal)
            .await
            .unwrap()
            .contains("verified")
    );
}
#[tokio::test]
async fn plan_and_goal_have_one_last_step_to_report_what_they_actually_checked() -> Result<()> {
    struct AtLimit(Mode);
    #[async_trait::async_trait]
    impl Model for AtLimit {
        async fn complete(&self, r: Request<'_>) -> Result<Reply> {
            if r.messages.len() == 1 {
                return Ok(call("read", json!({"path":"contract"})));
            }
            assert!(
                r.messages.iter().any(
                    |m| matches!(m, Message::Results(rs) if rs[0].content=="pending migration")
                )
            );
            if self.0 == Mode::Plan {
                assert!(r.tools.is_empty());
                assert!(r.system.contains("Plan only"));
                assert!(!r.options.require_tool);
                return Ok(say("Plan the migration"));
            }
            if r.tools.iter().any(|t| t.name == "write") {
                return Ok(call(
                    "write",
                    json!({"path":"too-late","content":"unverified"}),
                ));
            }
            assert_eq!(r.tools.len(), 1);
            assert_eq!(r.tools[0].name, "finish_goal");
            assert!(r.options.require_tool);
            assert!(r.system.contains("blocked"));
            Ok(call(
                "finish_goal",
                json!({"status":"blocked","summary":"Migration pending","evidence":"Only contract was read"}),
            ))
        }
    }
    for mode in [Mode::Goal, Mode::Plan] {
        let d = tempfile::tempdir()?;
        std::fs::write(d.path().join("contract"), "pending migration")?;
        let mut a = agent(&d);
        a.model = Arc::new(AtLimit(mode));
        a.access = Access::All;
        a.max_steps = 2;
        let result = a.run(&mut Session::default(), "migrate", mode).await;
        assert!(!d.path().join("too-late").exists());
        assert_eq!(
            result?,
            if mode == Mode::Plan {
                "Plan the migration"
            } else {
                "blocked: Migration pending\nOnly contract was read"
            }
        );
    }
    Ok(())
}

struct Recommend;
#[async_trait::async_trait]
impl Model for Recommend {
    async fn complete(&self, r: Request<'_>) -> Result<Reply> {
        let review = r.tools.iter().any(|t| t.name == "recommend");
        if !review {
            assert!(r.system.contains("review") && r.system.contains("follow-up"));
            assert!(r.system.split_whitespace().count() <= 125);
        }
        let acted = r
            .messages
            .iter()
            .any(|m| matches!(m,Message::User(s) if s.contains("add coverage")));
        Ok(match (review, acted) {
            (false, false) => say("implemented"),
            (true, false) => call(
                "recommend",
                json!({"action":"add coverage","reason":"untested behavior"}),
            ),
            (false, true) => say("tested"),
            (true, true) => call("stop", json!({"status":"complete","reason":"verified"})),
        })
    }
}
#[tokio::test]
async fn persistent_reviews_executes_and_stops() {
    let d = tempfile::tempdir().unwrap();
    let mut a = agent(&d);
    a.model = Arc::new(Recommend);
    let mut s = Session::default();
    let out = a.run(&mut s, "implement", Mode::Persistent).await.unwrap();
    assert!(out.contains("tested") && out.contains("verified"));
    assert_eq!(s.messages.len(), 4);
}

#[tokio::test]
async fn pending_chat_skips_persistent_review_without_cutting_off_tool_work() -> Result<()> {
    struct Writer;
    #[async_trait::async_trait]
    impl Model for Writer {
        async fn complete(&self, r: Request<'_>) -> Result<Reply> {
            assert_eq!(r.agent, "lead", "a pending turn should skip review");
            Ok(match r.messages.last().unwrap() {
                Message::User(_) => call("write", json!({"path":"result","content":"written"})),
                Message::Results(results) if !results[0].error => say("work finished"),
                _ => panic!("unexpected exchange"),
            })
        }
    }
    let d = tempfile::tempdir()?;
    let mut a = agent(&d);
    a.access = Access::Write;
    a.model = Arc::new(Writer);
    let (_queued, signal) = tokio::sync::watch::channel(true);
    a.yield_to_queue(signal);
    let mut s = Session::default();
    let answer = a.run(&mut s, "implement", Mode::Persistent).await?;
    assert_eq!(answer, "work finished");
    assert_eq!(std::fs::read_to_string(d.path().join("result"))?, "written");
    assert_eq!(s.messages.len(), 4);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn tab_during_review_preserves_the_answer_and_suppresses_automatic_work() -> Result<()> {
    struct QueuedDuringReview {
        signal: tokio::sync::watch::Sender<bool>,
        stalled: bool,
    }
    #[async_trait::async_trait]
    impl Model for QueuedDuringReview {
        async fn complete(&self, r: Request<'_>) -> Result<Reply> {
            if r.agent == "review" {
                self.signal.send_replace(true);
                if self.stalled {
                    return std::future::pending().await;
                }
            }
            Recommend.complete(r).await
        }
    }
    for stalled in [true, false] {
        let d = tempfile::tempdir()?;
        let mut a = agent(&d);
        let (signal, queued) = tokio::sync::watch::channel(false);
        a.yield_to_queue(queued);
        a.model = Arc::new(QueuedDuringReview { signal, stalled });
        let mut s = Session::default();
        let answer = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            a.run(&mut s, "implement", Mode::Persistent),
        )
        .await??;
        assert_eq!(answer, "implemented");
        assert_eq!(s.messages.len(), 2);
        assert!(matches!(&s.messages[1], Message::Assistant(r) if r.text == answer));
    }
    Ok(())
}

struct ReviewRetry {
    reviews: std::sync::atomic::AtomicUsize,
    truncate: bool,
}
#[async_trait::async_trait]
impl Model for ReviewRetry {
    async fn complete(&self, r: Request<'_>) -> Result<Reply> {
        if r.agent == "review" {
            let n = self
                .reviews
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            assert_eq!(
                r.tools.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(),
                ["recommend", "stop"]
            );
            if n == 0 {
                if self.truncate {
                    return Err(http::OutputLimit(2048).into());
                }
                return Ok(call(
                    "write",
                    json!({"path":"reviewer-must-not-write","content":"oops"}),
                ));
            }
            assert!(r.system.contains("Bash unavailable"));
            return Ok(if n == 1 {
                call(
                    "recommend",
                    json!({"action":"write the result","reason":"the file is still missing"}),
                )
            } else {
                call("stop", json!({"status":"complete","reason":"result saved"}))
            });
        }
        assert!(!r.tools.iter().any(|tool| tool.name == "bash"));
        Ok(match r.messages.last().unwrap() {
            Message::Results(_) => say("saved"),
            Message::User(text) if text.contains("Automatic follow-up") => {
                call("write", json!({"path":"result","content":"finished"}))
            }
            _ => say("diagnosis"),
        })
    }
}
#[tokio::test]
async fn persistent_retries_only_the_review_then_executes_its_recommendation_once() {
    for truncate in [false, true] {
        let d = tempfile::tempdir().unwrap();
        let mut a = agent(&d);
        a.model = Arc::new(ReviewRetry {
            reviews: Default::default(),
            truncate,
        });
        a.access = Access::Write;
        let mut s = Session::default();
        let out = a
            .run(&mut s, "save the result", Mode::Persistent)
            .await
            .unwrap();
        assert!(out.contains("complete") && out.contains("result saved"));
        assert!(!d.path().join("reviewer-must-not-write").exists());
        assert_eq!(
            std::fs::read_to_string(d.path().join("result")).unwrap(),
            "finished"
        );
        assert_eq!(
            s.messages
                .iter()
                .filter(|m| matches!(m, Message::Results(_)))
                .count(),
            1
        );
    }
}
struct Conflict;
#[async_trait::async_trait]
impl Model for Conflict {
    async fn complete(&self, r: Request<'_>) -> Result<Reply> {
        assert!(!r.tools.iter().any(|t| t.name == "bash"));
        Ok(match r.messages.last().unwrap() {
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
struct Repeat;
#[async_trait::async_trait]
impl Model for Repeat {
    async fn complete(&self, r: Request<'_>) -> Result<Reply> {
        if r.agent == "review" {
            Ok(call(
                "recommend",
                json!({"action":"check output","reason":"verification"}),
            ))
        } else {
            Ok(say("checked"))
        }
    }
}
#[tokio::test]
async fn persistent_does_not_repeat_the_same_action() {
    let d = tempfile::tempdir().unwrap();
    let mut a = agent(&d);
    a.model = Arc::new(Repeat);
    a.max_steps = 3;
    let output = a
        .run(&mut Session::default(), "verify", Mode::Persistent)
        .await
        .unwrap();
    assert!(output.contains("repeated recommendation"));
}
#[tokio::test]
async fn persistent_keeps_the_answer_and_identifies_unstarted_work_at_the_step_limit() {
    let d = tempfile::tempdir().unwrap();
    let mut a = agent(&d);
    a.model = Arc::new(Repeat);
    for budget in [2, 1] {
        a.max_steps = budget;
        let mut session = Session::default();
        let out = a
            .run(&mut session, "verify", Mode::Persistent)
            .await
            .unwrap();
        assert!(
            out.contains("checked") && out.contains("step limit") && out.contains("check output"),
            "{out}"
        );
        assert_eq!(session.messages.len(), 2);
        assert!(
            matches!(session.messages.last(),Some(Message::Assistant(r)) if r.text == out),
            "a resumed conversation must include the recommendation"
        );
    }
}

#[tokio::test]
async fn persistent_uses_its_last_step_to_report_instead_of_starting_another_tool() {
    struct Budget;
    #[async_trait::async_trait]
    impl Model for Budget {
        async fn complete(&self, r: Request<'_>) -> Result<Reply> {
            if r.agent == "review" {
                return Ok(call(
                    "recommend",
                    json!({"action":"run the test","reason":"not verified"}),
                ));
            }
            if r.messages.len() == 1 {
                return Ok(call("write", json!({"path":"one","content":"ready"})));
            }
            if r.tools.is_empty() {
                return Ok(say("Wrote one. Tests still pending."));
            }
            Ok(call(
                "update_plan",
                json!({"plan":[{"step":"test","status":"in_progress"}]}),
            ))
        }
    }
    let d = tempfile::tempdir().unwrap();
    let mut a = agent(&d);
    a.max_steps = 2;
    a.access = Access::Write;
    a.model = Arc::new(Budget);
    let mut session = Session::default();
    let out = a
        .run(&mut session, "build", Mode::Persistent)
        .await
        .unwrap();
    assert!(
        out.contains("Wrote one") && out.contains("Next recommendation: run the test"),
        "{out}"
    );
    assert!(session.todos.is_empty());
    assert_eq!(
        std::fs::read_to_string(d.path().join("one")).unwrap(),
        "ready"
    );
}
struct Questions;
#[async_trait::async_trait]
impl Observer for Questions {
    fn can_ask(&self) -> bool {
        true
    }
    async fn ask(&self, _: &str, q: &str, options: &[String]) -> Option<String> {
        assert_eq!(q, "Which?");
        Some(options[1].clone())
    }
}
#[async_trait::async_trait]
impl Model for Questions {
    async fn complete(&self, r: Request<'_>) -> Result<Reply> {
        assert!(r.tools.iter().any(|t| t.name == "ask_user"));
        Ok(match r.messages.last().unwrap() {
            Message::Results(v) if v[0].name == "ask_user" => {
                assert_eq!(v[0].content, "blue");
                call(
                    "update_plan",
                    json!({"plan":[{"step":"choose","status":"completed"}]}),
                )
            }
            Message::Results(_) => say("done"),
            _ => call(
                "ask_user",
                json!({"question":"Which?","options":["red","blue"]}),
            ),
        })
    }
}
#[tokio::test]
async fn interactive_question_and_todo() {
    let d = tempfile::tempdir().unwrap();
    let mut a = agent(&d);
    a.model = Arc::new(Questions);
    a.observer = Arc::new(Questions);
    let mut s = Session::default();
    a.run(&mut s, "ask", Mode::Plan).await.unwrap();
    assert_eq!(s.todos[0].step, "choose");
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

struct Waiting(tokio::sync::Barrier);
#[async_trait::async_trait]
impl Observer for Waiting {
    async fn approve(&self, _: &str, _: &Call) -> bool {
        self.0.wait().await;
        std::future::pending().await
    }
}
#[async_trait::async_trait]
impl Model for Waiting {
    async fn complete(&self, r: Request<'_>) -> Result<Reply> {
        if r.agent == "lead" {
            if r.messages.len() == 1 {
                return Ok(call(
                    "subagent",
                    json!({"tasks":[{"name":"writer","task":"write it"},{"name":"builder","task":"run the check"}]}),
                ));
            }
            if format!("{:?}", r.messages).matches("Report:").count() == 2 {
                return Ok(say("finished"));
            }
            return Ok(call("board", json!({"wait":10})));
        }
        let Some(result) = r.messages.iter().find_map(|m| match m {
            Message::Results(results) => Some(&results[0]),
            _ => None,
        }) else {
            return Ok(if r.agent == "writer" {
                call("write", json!({"path":"live","content":"new"}))
            } else {
                call("bash", json!({"command":"mkdir shell-ran"}))
            });
        };
        // The next request must advertise the same permissions that decided
        // this pending approval.
        assert_eq!(r.tools.iter().any(|t| t.name == result.name), !result.error);
        if result.error {
            assert!(result.content.contains("permission denied"));
        }
        Ok(say("updated"))
    }
}
#[tokio::test]
async fn changing_access_resolves_concurrent_file_and_shell_approvals_individually() {
    for next in [Access::Write, Access::Read, Access::All] {
        let d = tempfile::tempdir().unwrap();
        let mut a = agent(&d);
        let observer = Arc::new(Waiting(tokio::sync::Barrier::new(3)));
        a.model = observer.clone();
        a.observer = observer.clone();
        a.access = Access::Ask;
        let control = a.access_channel();
        let mut session = Session::default();
        let work = a.run(&mut session, "work", Mode::Swarm);
        let switch = async {
            observer.0.wait().await;
            control.send_replace(next);
        };
        let (answer, _) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            tokio::join!(work, switch)
        })
        .await
        .unwrap();
        assert_eq!(answer.unwrap(), "finished");
        assert_eq!(d.path().join("shell-ran").is_dir(), next == Access::All);
        let file = d.path().join("live");
        if next == Access::Read {
            assert!(!file.exists());
        } else {
            assert_eq!(std::fs::read_to_string(file).unwrap(), "new");
        }
    }
}

struct Stale(std::path::PathBuf);
#[async_trait::async_trait]
impl Observer for Stale {
    async fn approve(&self, _: &str, _: &Call) -> bool {
        std::fs::write(&self.0, "newer edit").unwrap();
        true
    }
}
#[async_trait::async_trait]
impl Model for Stale {
    async fn complete(&self, r: Request<'_>) -> Result<Reply> {
        Ok(if let Some(Message::Results(v)) = r.messages.last() {
            say(&v[0].content)
        } else {
            call("write", json!({"path":"note","content":"approved"}))
        })
    }
}
#[tokio::test]
async fn approval_cannot_overwrite_an_intervening_edit() {
    let d = tempfile::tempdir().unwrap();
    let path = d.path().join("note");
    std::fs::write(&path, "before").unwrap();
    let mut a = agent(&d);
    a.access = Access::Ask;
    let model = Arc::new(Stale(path.clone()));
    a.observer = model.clone();
    a.model = model;
    let out = a
        .run(&mut Session::default(), "update", Mode::Chat)
        .await
        .unwrap();
    assert!(out.contains("changed"));
    assert_eq!(std::fs::read_to_string(path).unwrap(), "newer edit");
}

struct CheckPrompt;
#[async_trait::async_trait]
impl Model for CheckPrompt {
    async fn complete(&self, r: Request<'_>) -> Result<Reply> {
        let sys = r.system;
        assert!(sys.contains("rupi") && sys.contains("TEST INSTRUCTIONS"));
        assert!(
            sys.split_whitespace().count() <= 125,
            "prompt too long: {sys}"
        );
        let has = |name: &str| r.tools.iter().any(|t| t.name == name);
        for name in [
            "ask_user",
            "web_search",
            "subagent",
            "update_plan",
            "bash",
            "finish_goal",
        ] {
            assert_eq!(has(name), sys.contains(name), "{name}: {sys}");
        }
        if r.agent == "lead" && r.tools.len() == 1 && has("subagent") {
            assert!(sys.contains("swarm") && sys.contains("subagent"));
            if sys.contains("read-only") {
                assert!(!sys.contains("implementation"));
            } else {
                assert!(
                    sys.contains("missing") && sys.contains("regression tests"),
                    "{sys}"
                );
            }
            return Ok(call(
                "subagent",
                json!({"tasks":[{"name":"dev","task":"check"},{"name":"qa","task":"test"}]}),
            ));
        }
        if r.agent != "lead" {
            assert!(sys.contains(r.agent) && sys.contains("peers"));
            if has("write") {
                assert!(
                    sys.contains("behavior") && sys.contains("interfaces"),
                    "{sys}"
                );
            }
        } else if sys.contains("swarm lead") && has("write") {
            assert!(sys.contains("regressions"), "{sys}");
        }
        if has("finish_goal") {
            return Ok(call(
                "finish_goal",
                json!({"status":"complete","summary":"ok","evidence":"verified"}),
            ));
        }
        if has("write") {
            assert!(sys.contains("edit") && sys.contains("write"));
            if !has("bash") {
                assert!(sys.contains("execution unavailable"), "{sys}");
            }
        } else if has("read") {
            assert!(sys.to_lowercase().contains("read-only"));
            assert!(
                !sys.contains("write a working first part")
                    && !sys.contains("implement requested changes")
            );
        }
        if has("bash") {
            assert!(sys.contains("$TMPDIR") && sys.contains("/tmp"), "{sys}");
        }
        Ok(say("done"))
    }
}
#[tokio::test]
async fn short_prompt_tracks_role_mode_and_enabled_tools() {
    let d = tempfile::tempdir().unwrap();
    let mut a = agent(&d);
    a.model = Arc::new(CheckPrompt);
    a.instructions = "TEST INSTRUCTIONS".into();
    for mode in [Mode::Chat, Mode::Swarm, Mode::Plan, Mode::Goal] {
        for access in [Access::All, Access::Write, Access::Read] {
            a.access = access;
            a.run(&mut Session::default(), "test", mode).await.unwrap();
        }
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
                assert!(history.contains("api → client"));
                say("integrated")
            }
            "lead" => call("board", json!({"wait":10})),
            "api" if steps == 0 => call("post", json!({"to":"client","message":"use fetch_v2"})),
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
    a.access = Access::Write;
    let answer = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        a.run(&mut Session::default(), "coordinate peers", Mode::Swarm),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(answer, "integrated");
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

struct Inspect;
#[async_trait::async_trait]
impl Model for Inspect {
    async fn complete(&self, r: Request<'_>) -> Result<Reply> {
        let steps = r
            .messages
            .iter()
            .filter(|m| matches!(m, Message::Results(_)))
            .count();
        let reminders = r
            .messages
            .iter()
            .filter(|m| matches!(m,Message::User(s) if s.contains("smallest useful edit")))
            .count();
        if steps < 8 {
            assert_eq!(reminders, 0);
        } else {
            assert_eq!(
                reminders,
                usize::from(r.tools.iter().any(|t| t.name == "edit"))
            );
        }
        Ok(if steps < 12 {
            call("ls", json!({}))
        } else {
            say("done")
        })
    }
}
#[tokio::test]
async fn repeated_inspection_gets_one_conditional_reminder_only_when_writable() {
    let d = tempfile::tempdir().unwrap();
    let mut a = agent(&d);
    a.model = Arc::new(Inspect);
    for (access, mode) in [
        (Access::Write, Mode::Chat),
        (Access::Read, Mode::Chat),
        (Access::All, Mode::Plan),
    ] {
        a.access = access;
        a.run(&mut Session::default(), "task", mode).await.unwrap();
    }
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

struct InvalidBatch;
#[async_trait::async_trait]
impl Model for InvalidBatch {
    async fn complete(&self, _: Request<'_>) -> Result<Reply> {
        let mut r = call("write", json!({"path":"must-not-exist","content":"first"}));
        r.calls.push(Call {
            id: "id".into(),
            name: "write".into(),
            args: json!({"path":"also-missing","content":"second"}),
        });
        Ok(r)
    }
}
#[tokio::test]
async fn malformed_batch_is_rejected_before_any_tool_runs() {
    let d = tempfile::tempdir().unwrap();
    let mut a = agent(&d);
    a.model = Arc::new(InvalidBatch);
    a.access = Access::All;
    a.max_steps = 1;
    let mut s = Session::default();
    let err = a.run(&mut s, "test", Mode::Chat).await.unwrap_err();
    assert!(err.to_string().contains("duplicate"), "{err}");
    assert!(s.messages.is_empty());
    assert_eq!(std::fs::read_dir(d.path()).unwrap().count(), 0);
}

struct Scratch;
#[async_trait::async_trait]
impl Model for Scratch {
    async fn complete(&self, r: Request<'_>) -> Result<Reply> {
        assert!(r.system.contains("$TMPDIR"));
        let step = r
            .messages
            .iter()
            .filter(|m| matches!(m, Message::Results(_)))
            .count();
        let last = match r.messages.last() {
            Some(Message::Results(v)) => Some(&v[0]),
            _ => None,
        };
        if let Some(result) = last {
            assert!(!result.error, "{:?}", result.content);
        }
        Ok(match step {
            0 => call(
                "bash",
                json!({"command":"cat >\"$TMPDIR/probe\" <<'EOF'\nhello\nEOF\nprintf 'world\\n' | tee -a \"$TMPDIR/probe\""}),
            ),
            1 => call(
                "write",
                json!({"path":"$TMPDIR/test.cpp","content":"int main(){}"}),
            ),
            2 => call(
                "edit",
                json!({"path":"$TMPDIR/test.cpp","edits":[{"oldText":"{}","newText":"{return 0;}"}]}),
            ),
            3 => call(
                "bash",
                json!({"command":"test \"$(cat \"$TMPDIR/probe\")\" = $'hello\\nworld' && grep -q 'return 0' \"$TMPDIR/test.cpp\" && printf '%s' \"$TMPDIR\""}),
            ),
            _ => say(&last.unwrap().content),
        })
    }
}
#[tokio::test]
async fn authorized_shell_redirection_and_file_tools_share_the_assignment_scratch() {
    let d = tempfile::tempdir().unwrap();
    let mut a = agent(&d);
    a.model = Arc::new(Scratch);
    a.access = Access::All;
    let path = a
        .run(&mut Session::default(), "test a compiler probe", Mode::Chat)
        .await
        .unwrap();
    assert!(std::path::Path::new(&path).is_absolute());
    assert!(
        !std::path::Path::new(&path).exists(),
        "scratch outlived its assignment"
    );
    assert_eq!(std::fs::read_dir(d.path()).unwrap().count(), 0);
}

struct Manager(tokio::sync::Notify);
#[async_trait::async_trait]
impl Model for Manager {
    async fn complete(&self, r: Request<'_>) -> Result<Reply> {
        let has = |name| r.tools.iter().any(|t| t.name == name);
        let step = r
            .messages
            .iter()
            .filter(|m| matches!(m, Message::Assistant(_)))
            .count();
        let history = format!("{:?}", r.messages);
        if r.agent != "lead" {
            assert!(has("write") && has("bash"));
            if r.agent == "impl" {
                self.0.notified().await;
            }
            return Ok(say("ready"));
        }
        if step < 3 {
            assert_eq!(r.tools.len(), 1);
            assert_eq!(r.tools[0].name, "subagent");
            assert_eq!(r.tools[0].schema["properties"]["tasks"]["minItems"], 2);
            return Ok(match step {
                0 => call("write", json!({"path":"premature","content":"no"})),
                1 => call(
                    "subagent",
                    json!({"tasks":[{"name":"solo","task":"do everything"}]}),
                ),
                _ => call(
                    "subagent",
                    json!({"tasks":[{"name":"impl","task":"implement"},{"name":"qa","task":"test"}]}),
                ),
            });
        }
        if step == 3 {
            assert!(has("board") && has("post") && has("subagent"));
            assert!(has("bash") && has("write") && has("read") && has("web_search"));
            assert!(r.system.contains("Coordinate") && r.system.contains("web_search"));
            assert!(r.system.contains("board(wait=120)") && r.system.contains("sleep"));
            assert!(history.contains("Started impl, qa"));
            return Ok(call("write", json!({"path":"lead","content":"own work"})));
        }
        if step == 4 {
            assert!(history.contains("Wrote 8 bytes"));
            self.0.notify_one();
            return Ok(call("board", json!({"wait":1})));
        }
        if !history.contains("impl → lead: Report:") || !history.contains("qa → lead: Report:")
        {
            return Ok(call("board", json!({"wait":1})));
        }
        assert!(has("bash") && has("write") && has("read"));
        Ok(if history.contains("Wrote 3 bytes") {
            say("integrated")
        } else {
            call("write", json!({"path":"result","content":"yes"}))
        })
    }
}
#[tokio::test]
async fn swarm_delegates_first_coordinates_while_busy_and_integrates_after_reports() {
    let d = tempfile::tempdir().unwrap();
    let mut a = agent(&d);
    a.model = Arc::new(Manager(Default::default()));
    a.search = Some(Arc::new(
        search::Exa::new("fake".into(), "http://127.0.0.1:1").unwrap(),
    ));
    a.access = Access::All;
    let mut session = Session::default();
    let answer = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        a.run(&mut session, "build", Mode::Swarm),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(answer, "integrated");
    assert_eq!(
        std::fs::read_to_string(d.path().join("result")).unwrap(),
        "yes"
    );
    assert!(!d.path().join("premature").exists());
    assert_eq!(
        std::fs::read_to_string(d.path().join("lead")).unwrap(),
        "own work"
    );
    assert_eq!(session.posts.len(), 2);
}

struct FullTeam(tokio::sync::Notify);
#[async_trait::async_trait]
impl Model for FullTeam {
    async fn complete(&self, r: Request<'_>) -> Result<Reply> {
        let history = format!("{:?}", r.messages);
        if r.agent != "lead" {
            if !history.contains("response was empty") {
                self.0.notified().await;
                return Ok(Reply::default());
            }
            assert!(!history.contains("Assistant("));
            return Ok(say("checked"));
        }
        if r.messages.len() == 1 {
            return Ok(call(
                "subagent",
                json!({"tasks":[{"name":"one","task":"review"}]}),
            ));
        }
        if history.contains("Report: checked") {
            assert!(r.tools.iter().any(|t| t.name == "subagent"));
            assert!(
                r.system.contains("Do your assigned work yourself"),
                "{}",
                r.system
            );
            return Ok(say("done"));
        }
        assert!(!r.tools.iter().any(|t| t.name == "subagent"));
        assert!(!r.system.contains("subagent"));
        assert!(r.tools.iter().any(|t| t.name == "write"));
        self.0.notify_one();
        Ok(call("board", json!({"wait":1})))
    }
}
#[tokio::test]
async fn lead_can_work_at_capacity_and_an_empty_worker_reply_is_recovered() {
    let d = tempfile::tempdir().unwrap();
    let mut a = agent(&d);
    a.workers = 1;
    a.access = Access::All;
    a.model = Arc::new(FullTeam(Default::default()));
    let s = a
        .run(&mut Session::default(), "team", Mode::Swarm)
        .await
        .unwrap();
    assert_eq!(s, "done");
}

#[tokio::test]
async fn swarm_does_not_launch_without_a_step_left_to_collect_workers() {
    struct ShortRun;
    #[async_trait::async_trait]
    impl Model for ShortRun {
        async fn complete(&self, r: Request<'_>) -> Result<Reply> {
            if r.agent != "lead" {
                return Ok(say("worker finished"));
            }
            if r.tools.is_empty() {
                assert!(format!("{:?}", r.messages).contains("worker finished"));
                return Ok(say("integrated"));
            }
            if !format!("{:?}", r.messages).contains("response was empty") {
                return Ok(Reply::default());
            }
            assert_eq!(r.tools.len(), 1);
            assert_eq!(r.tools[0].name, "subagent");
            Ok(call(
                "subagent",
                json!({"tasks":[{"name":"one","task":"inspect"}]}),
            ))
        }
    }
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("README.md"), "existing project").unwrap();
    let mut a = agent(&d);
    a.workers = 1;
    a.model = Arc::new(ShortRun);
    for steps in [1, 2] {
        a.max_steps = steps;
        let mut s = Session::default();
        let err = a.run(&mut s, "try", Mode::Swarm).await.unwrap_err();
        assert!(err.to_string().contains("launch"), "{err}");
        assert!(s.posts.is_empty());
    }
    a.max_steps = 3;
    assert_eq!(
        a.run(&mut Session::default(), "try", Mode::Swarm)
            .await
            .unwrap(),
        "integrated"
    );
}

#[tokio::test]
async fn one_named_task_uses_the_batch_path_and_respects_the_swarm_minimum() -> Result<()> {
    struct Single;
    #[async_trait::async_trait]
    impl Model for Single {
        async fn complete(&self, r: Request<'_>) -> Result<Reply> {
            if r.agent != "lead" {
                assert_eq!(r.agent, "backend-review");
                return Ok(say("checked"));
            }
            if !r.options.require_tool
                && let Some(Message::Results(v)) = r.messages.last()
            {
                return Ok(say(&v[0].content));
            }
            let schema = &r
                .tools
                .iter()
                .find(|t| t.name == "subagent")
                .unwrap()
                .schema;
            assert_eq!(schema["required"], json!(["tasks"]));
            let mut args = json!({"name":"backend-review", "task":"Check the event interface"});
            if matches!(&r.messages[0], Message::User(s) if s == "ambiguous") {
                args["other"] = json!(true);
            }
            Ok(call("subagent", args))
        }
    }
    let d = tempfile::tempdir()?;
    let mut a = agent(&d);
    a.model = Arc::new(Single);
    let mut session = Session::default();
    let answer = a.run(&mut session, "inspect", Mode::Chat).await?;
    assert!(answer.contains("[backend-review] checked"), "{answer}");
    let Message::Assistant(reply) = &session.messages[1] else {
        panic!()
    };
    assert_eq!(reply.calls[0].args["tasks"][0]["name"], "backend-review");
    let rejected = a
        .run(&mut Session::default(), "ambiguous", Mode::Chat)
        .await?;
    assert!(rejected.contains("tasks array"), "{rejected}");
    let mut swarm = Session::default();
    let error = a.run(&mut swarm, "inspect", Mode::Swarm).await.unwrap_err();
    assert!(error.to_string().contains("at least 2"), "{error}");
    assert!(swarm.posts.is_empty());
    Ok(())
}

#[tokio::test]
async fn rejected_assignments_explain_the_schema_and_cannot_consume_the_swarm_budget() -> Result<()>
{
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct Assign {
        attempts: AtomicUsize,
        recover: bool,
    }
    #[async_trait::async_trait]
    impl Model for Assign {
        async fn complete(&self, r: Request<'_>) -> Result<Reply> {
            if r.agent != "lead" {
                assert!(self.recover);
                return Ok(say("done"));
            }
            if let Some(Message::Results(v)) = r.messages.last()
                && v[0].error
            {
                let hint = &v[0].content;
                assert!(
                    hint.contains("tasks") && hint.contains("name") && hint.contains("task"),
                    "{hint}"
                );
            }
            match self.attempts.fetch_add(1, Ordering::SeqCst) {
                0 => Ok(call(
                    "subagent",
                    json!({"workers":[{"name":"one","task":"read"}]}),
                )),
                1 => {
                    let second = if self.recover { "two" } else { "one" };
                    Ok(call(
                        "subagent",
                        json!({"tasks":[
                            {"name":"one","task":"read"}, {"name":second,"task":"check"}
                        ]}),
                    ))
                }
                _ => Ok(say("integrated")),
            }
        }
    }
    let d = tempfile::tempdir()?;
    for (mode, recover) in [
        (Mode::Chat, true),
        (Mode::Swarm, true),
        (Mode::Swarm, false),
    ] {
        let mut a = agent(&d);
        let model = Arc::new(Assign {
            attempts: 0.into(),
            recover,
        });
        a.model = model.clone();
        let mut session = Session::default();
        let result = a.run(&mut session, "investigate", mode).await;
        if recover {
            assert_eq!(result?, "integrated");
            assert!(session.messages.iter().any(|m| matches!(m,
                Message::Results(v) if v[0].name == "subagent" && !v[0].error
            )));
        } else {
            let err = result.unwrap_err().to_string();
            assert!(err.contains("launch") && err.contains("unique"), "{err}");
            assert_eq!(model.attempts.load(Ordering::SeqCst), 2);
            assert!(session.posts.is_empty());
        }
    }
    Ok(())
}

#[tokio::test]
async fn plan_to_swarm_discards_stale_read_only_replies_and_bounds_launch_retries() -> Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct Transition {
        attempts: AtomicUsize,
        recover: bool,
        wrong_tool: bool,
    }
    const STALE: &str = "I can't launch workers. Only read-only tools are available.";
    impl Observer for Transition {
        fn event(&self, _: &str, event: Event<'_>) {
            if let Event::Delta(text) = event {
                assert_ne!(text, STALE);
            }
            if let Event::Result(result) = event
                && result.name == "write"
            {
                assert!(result.error && result.content.contains("subagent"));
            }
        }
    }
    #[async_trait::async_trait]
    impl Model for Transition {
        async fn complete(&self, r: Request<'_>) -> Result<Reply> {
            if r.agent != "lead" {
                assert!(r.tools.iter().any(|t| t.name == "write"));
                return Ok(say("worker done"));
            }
            if r.system.contains("Plan only") {
                return Ok(say("plan for fee.cpp"));
            }
            let history = format!("{:?}", r.messages);
            assert!(history.contains("plan for fee.cpp") && !history.contains(STALE));
            if !r.options.require_tool {
                return Ok(say("integrated"));
            }
            if r.tools.iter().any(|t| t.name == "subagent") {
                assert!(match r.messages.last() {
                    Some(Message::User(s)) => s.contains("subagent"),
                    Some(Message::Results(v)) => v[0].error && v[0].content.contains("subagent"),
                    _ => false,
                });
                if self.attempts.fetch_add(1, Ordering::SeqCst) == 1 && self.recover {
                    return Ok(call(
                        "subagent",
                        json!({"tasks":[
                            {"name":"fee","task":"fix fee.cpp"},
                            {"name":"tests","task":"test the change"}
                        ]}),
                    ));
                }
            }
            if self.wrong_tool {
                return Ok(call(
                    "write",
                    json!({"path":"fee.cpp","content":"premature"}),
                ));
            }
            (r.delta)(STALE);
            Ok(say(STALE))
        }
    }
    let d = tempfile::tempdir()?;
    std::fs::write(d.path().join("fee.cpp"), "int fee(int);")?;
    for (recover, wrong_tool) in [(true, false), (false, false), (true, true), (false, true)] {
        let model = Arc::new(Transition {
            attempts: AtomicUsize::new(0),
            recover,
            wrong_tool,
        });
        let mut a = agent(&d);
        a.access = Access::Write;
        a.model = model.clone();
        a.observer = model.clone();
        let mut session = Session::default();
        a.run(&mut session, "plan a fix", Mode::Plan).await?;
        let result = a.run(&mut session, "implement it", Mode::Swarm).await;
        assert_eq!(model.attempts.load(Ordering::SeqCst), 2);
        if recover {
            assert_eq!(result?, "integrated");
            assert_eq!(session.posts.len(), 2);
        } else {
            let err = result.unwrap_err().to_string();
            assert!(err.contains("subagent") && err.contains("launch"), "{err}");
            assert!(session.posts.is_empty());
        }
        assert!(!format!("{:?}", session.messages).contains(STALE));
        assert_eq!(
            std::fs::read_to_string(d.path().join("fee.cpp"))?,
            "int fee(int);"
        );
    }
    Ok(())
}

struct ExistingProject {
    truncate_first: bool,
}
#[async_trait::async_trait]
impl Model for ExistingProject {
    async fn complete(&self, r: Request<'_>) -> Result<Reply> {
        let history = format!("{:?}", r.messages);
        if r.agent != "lead" {
            return Ok(say("ready"));
        }
        if !history.contains("Assistant(") {
            assert!(r.options.require_tool);
            if self.truncate_first && !history.contains("output limit") {
                return Err(http::OutputLimit(1024).into());
            }
            assert_eq!(
                r.options.max_tokens,
                Some(if self.truncate_first { 2048 } else { 1024 })
            );
            assert!(r.system.contains("one") && r.system.contains("read"));
            assert!(history.contains("src/api.rs") && history.contains("Cargo.toml"));
            assert!(!history.contains(".secret") && !history.contains("target/nested.rs"));
            assert!(
                !r.tools
                    .iter()
                    .any(|t| t.name == "write" || t.name == "bash")
            );
            return Ok(call("read", json!({"path":"src/api.rs"})));
        }
        if !history.contains("Started ") {
            assert!(history.contains("fn existing()"));
            assert!(r.options.require_tool);
            assert_eq!(r.options.max_tokens, Some(2048));
            assert_eq!(r.tools.len(), 1);
            assert_eq!(r.tools[0].name, "subagent");
            assert!(r.system.contains("existing"));
            return Ok(call(
                "subagent",
                json!({"tasks":[{"name":"api","task":"implement"},{"name":"tests","task":"test"}]}),
            ));
        }
        assert!(!r.options.require_tool);
        assert!(r.options.max_tokens.is_none());
        Ok(say("done"))
    }
}
#[tokio::test]
async fn short_swarm_requests_have_bounded_retries_and_independent_budgets() -> Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct Limits(AtomicUsize);
    #[async_trait::async_trait]
    impl Model for Limits {
        async fn complete(&self, r: Request<'_>) -> Result<Reply> {
            if r.agent != "lead" {
                assert_eq!(r.options.max_tokens, None);
                return Ok(say("worker finished"));
            }
            if !r.options.require_tool {
                assert_eq!(r.options.max_tokens, None);
                return Ok(say("integrated"));
            }
            let n = self.0.fetch_add(1, Ordering::SeqCst);
            let cap = [1024, 2048, 2048, 4096][n];
            assert_eq!(r.options.max_tokens, Some(cap));
            assert_eq!(n >= 2, r.tools.iter().any(|t| t.name == "subagent"));
            if n < 3 {
                return Err(http::OutputLimit(cap).into());
            }
            Ok(call(
                "subagent",
                json!({"tasks":[{"name":"one","task":"inspect"}]}),
            ))
        }
    }
    let d = tempfile::tempdir()?;
    std::fs::write(d.path().join("README"), "existing")?;
    let mut a = agent(&d);
    a.workers = 1;
    a.model = Arc::new(Limits(AtomicUsize::new(0)));
    let mut s = Session::default();
    assert_eq!(a.run(&mut s, "check", Mode::Swarm).await?, "integrated");
    assert_eq!(s.posts.len(), 1);
    Ok(())
}

#[tokio::test]
async fn an_existing_project_gets_one_inspection_batch_before_delegation() {
    let d = tempfile::tempdir().unwrap();
    for (path, body) in [
        ("src/api.rs", "fn existing() {}"),
        ("target/nested.rs", "ignored"),
        ("Cargo.toml", "[package]"),
        (".secret", "private"),
    ] {
        let p = d.path().join(path);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
    }
    let mut a = agent(&d);
    a.access = Access::All;
    for truncate_first in [false, true] {
        a.model = Arc::new(ExistingProject { truncate_first });
        assert_eq!(
            a.run(&mut Session::default(), "team", Mode::Swarm)
                .await
                .unwrap(),
            "done"
        );
    }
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
                call("write", json!({"path":"$TMPDIR/token","content":r.agent}))
            }
            Some("write") if results.len() == 1 => {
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

struct IncompleteWorker;
#[async_trait::async_trait]
impl Model for IncompleteWorker {
    async fn complete(&self, r: Request<'_>) -> Result<Reply> {
        let step = r
            .messages
            .iter()
            .filter(|m| matches!(m, Message::Assistant(_)))
            .count();
        if r.agent == "lead" {
            if step == 0 {
                return Ok(call(
                    "subagent",
                    json!({"tasks":[{"name":"dev","task":"implement"}]}),
                ));
            }
            if format!("{:?}", r.messages).contains("FAILED:") {
                return Ok(say("I can check the partial work"));
            }
            return Ok(call("board", json!({"wait":2})));
        }
        Ok(match step {
            0 => call("write", json!({"path":"$TMPDIR/scratch","content":"local"})),
            1 => call("write", json!({"path":"backend.cpp","content":"partial"})),
            2 => call(
                "edit",
                json!({"path":"backend.cpp","oldText":"partial","newText":"finished"}),
            ),
            3 => call("bash", json!({"command":"test -s backend.cpp"})),
            _ => {
                assert!(r.tools.is_empty());
                // Some local models still emit a tool call on the report-only step.
                call("write", json!({"path":"should-not-run","content":"late"}))
            }
        })
    }
}
#[tokio::test]
async fn partial_work_reaches_the_lead_even_if_the_worker_ignores_the_report_step() {
    for mode in [Mode::Swarm, Mode::Chat] {
        let dir = tempfile::tempdir().unwrap();
        let mut a = agent(&dir);
        a.model = Arc::new(IncompleteWorker);
        a.workers = 1;
        a.max_steps = 5;
        a.access = Access::All;
        let mut s = Session::default();
        a.run(&mut s, "work", mode).await.unwrap();
        let report = if mode == Mode::Swarm {
            assert_eq!(s.posts.len(), 2);
            assert!(s.posts[0].message.contains("backend.cpp"));
            s.posts[1].message.clone()
        } else {
            let Message::Results(results) = &s.messages[2] else {
                panic!()
            };
            results[0].content.clone()
        };
        assert!(report.contains("FAILED:"), "{report}");
        assert_eq!(report.matches("backend.cpp").count(), 2, "{report}");
        assert!(
            report.contains("succeeded") && report.contains("test -s"),
            "{report}"
        );
        assert!(!report.contains("scratch") && !report.contains("should-not-run"));
        assert_eq!(
            std::fs::read_to_string(dir.path().join("backend.cpp")).unwrap(),
            "finished"
        );
        assert!(!dir.path().join("should-not-run").exists());
    }
}

struct WorkerBudget;
#[async_trait::async_trait]
impl Model for WorkerBudget {
    async fn complete(&self, r: Request<'_>) -> Result<Reply> {
        if r.agent == "lead" {
            return Ok(if r.messages.len() == 1 {
                call(
                    "subagent",
                    json!({"tasks":[{"name":"slow","task":"probe"}]}),
                )
            } else if format!("{:?}", r.messages).contains("checks pending") {
                say("received partial report")
            } else {
                call("board", json!({"wait":5}))
            });
        }
        let steps = r
            .messages
            .iter()
            .filter(|m| matches!(m, Message::Assistant(_)))
            .count();
        if steps < 3 {
            return Ok(call("ls", json!({})));
        }
        assert!(r.tools.is_empty(), "save the final step for reporting");
        assert!(r.system.contains("last step"));
        Ok(say("checks pending"))
    }
}
#[tokio::test]
async fn a_worker_can_report_partial_progress_before_its_step_limit() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = agent(&dir);
    a.model = Arc::new(WorkerBudget);
    a.workers = 1;
    a.max_steps = 4;
    let answer = a
        .run(&mut Session::default(), "probe", Mode::Swarm)
        .await
        .unwrap();
    assert_eq!(answer, "received partial report");
}

#[tokio::test]
async fn final_writer_report_keeps_calls_and_checks_but_excerpts_long_reads() -> Result<()> {
    struct Writer;
    #[async_trait::async_trait]
    impl Model for Writer {
        async fn complete(&self, r: Request<'_>) -> Result<Reply> {
            if r.agent == "lead" {
                return Ok(if r.messages.len() == 1 {
                    call(
                        "subagent",
                        json!({"tasks":[{"name":"writer","task":"write numbers"}]}),
                    )
                } else {
                    assert!(format!("{:?}", r.messages).contains("report with evidence"));
                    say("done")
                });
            }
            let body = format!("first line\n{}\nlast line", "零壹".repeat(7900));
            match r.messages.len() {
                1 => {
                    let mut write = call("write", json!({"path":"numbers","content":body}));
                    write.reasoning = "private".repeat(12000);
                    return Ok(write);
                }
                3 => return Ok(call("read", json!({"path":"numbers"}))),
                5 => {
                    let Message::Results(results) = &r.messages[4] else {
                        panic!()
                    };
                    assert_eq!(results[0].content, body);
                    assert!(
                        matches!(&r.messages[1], Message::Assistant(reply) if !reply.reasoning.is_empty())
                    );
                    return Ok(call(
                        "bash",
                        json!({"command":"test -s numbers && echo checked-123"}),
                    ));
                }
                _ => (),
            }
            assert!(r.tools.is_empty());
            let Message::Assistant(write) = &r.messages[1] else {
                panic!()
            };
            assert_eq!(write.calls[0].args["content"], body);
            assert!(write.reasoning.is_empty());
            let Message::Results(read) = &r.messages[4] else {
                panic!()
            };
            let preview: Value = serde_json::from_str(&read[0].content)?;
            assert_eq!(preview["result_bytes"], body.len());
            assert!(
                preview["report_preview_start"]
                    .as_str()
                    .unwrap()
                    .starts_with("first line")
            );
            assert!(
                preview["report_preview_end"]
                    .as_str()
                    .unwrap()
                    .ends_with("last line")
            );
            assert!(
                matches!(&r.messages[6],Message::Results(results) if results[0].content.contains("checked-123"))
            );
            Ok(say("report with evidence"))
        }
    }
    let d = tempfile::tempdir()?;
    let mut a = agent(&d);
    a.model = Arc::new(Writer);
    a.access = Access::All;
    a.max_steps = 4;
    a.run(&mut Session::default(), "try it", Mode::Chat).await?;
    assert_eq!(
        std::fs::read_to_string(d.path().join("numbers"))?,
        format!("first line\n{}\nlast line", "零壹".repeat(7900))
    );
    Ok(())
}

#[derive(Default)]
struct RetryWorker(std::sync::Mutex<Vec<&'static str>>);
impl Observer for RetryWorker {
    fn event(&self, who: &str, event: Event<'_>) {
        if who == "dev" {
            let status = match event {
                Event::Start(_) => "started",
                Event::WorkerFailed(reason) => {
                    assert!(reason.contains("offline"));
                    "failed"
                }
                Event::Done => "idle",
                _ => return,
            };
            self.0.lock().unwrap().push(status);
        }
    }
}
#[async_trait::async_trait]
impl Model for RetryWorker {
    async fn complete(&self, r: Request<'_>) -> Result<Reply> {
        let history = format!("{:?}", r.messages);
        if r.agent == "dev" {
            if history.contains("first try") {
                anyhow::bail!("offline");
            }
            assert!(history.contains("second try"));
            return Ok(say("recovered"));
        }
        let assign = |task: &str| call("subagent", json!({"tasks":[{"name":"dev","task":task}]}));
        Ok(if r.messages.len() == 1 {
            assign("first try")
        } else if history.contains("Report: recovered") {
            say("integrated")
        } else if history.contains("FAILED: offline") && !history.contains("second try") {
            assign("second try")
        } else {
            call("board", json!({"wait":5}))
        })
    }
}
#[tokio::test]
async fn lead_recovers_an_idle_worker_after_a_failed_inference() {
    let dir = tempfile::tempdir().unwrap();
    let team = Arc::new(RetryWorker::default());
    let mut a = agent(&dir);
    a.model = team.clone();
    a.observer = team.clone();
    a.workers = 1;
    let answer = a
        .run(&mut Session::default(), "recover", Mode::Swarm)
        .await
        .unwrap();
    assert_eq!(answer, "integrated");
    assert_eq!(
        *team.0.lock().unwrap(),
        ["started", "failed", "idle", "started", "idle"]
    );
}

#[tokio::test]
async fn a_broken_final_swarm_reply_keeps_real_results_and_drops_the_unrun_call() -> Result<()> {
    struct NoReport(bool);
    #[async_trait::async_trait]
    impl Model for NoReport {
        async fn complete(&self, r: Request<'_>) -> Result<Reply> {
            let calls = r
                .messages
                .iter()
                .filter(|m| matches!(m, Message::Assistant(_)))
                .count();
            if r.agent != "lead" {
                return Ok(if calls == 0 {
                    call("write", json!({"path":"lib.cpp","content":"int f();"}))
                } else {
                    say("library ready")
                });
            }
            if calls == 0 {
                return Ok(call(
                    "subagent",
                    json!({"tasks":[{"name":"dev","task":"create library"}]}),
                ));
            }
            if calls == 1 {
                let mut reply = call("write", json!({"path":"app.cpp","content":"int main() {}"}));
                reply.calls.push(Call {
                    id: "check".into(),
                    name: "bash".into(),
                    args: json!({"command":"test -s app.cpp"}),
                });
                reply.calls.push(Call {
                    id: "task".into(),
                    name: "update_plan".into(),
                    args: json!({"plan":[{"step":"link executable","status":"pending"}]}),
                });
                return Ok(reply);
            }
            assert!(r.tools.is_empty());
            if self.0 {
                anyhow::bail!("server closed during final report");
            }
            Ok(call("write", json!({"path":"never.cpp","content":"late"})))
        }
    }
    for disconnect in [false, true] {
        let d = tempfile::tempdir()?;
        let mut a = agent(&d);
        a.model = Arc::new(NoReport(disconnect));
        a.workers = 1;
        a.access = Access::All;
        a.max_steps = 3;
        let mut s = Session::default();
        let err = a.run(&mut s, "develop", Mode::Swarm).await.unwrap_err();
        assert!(!d.path().join("never.cpp").exists());
        assert!(s.posts.iter().any(|p| p.message.contains("library ready")));
        let Some(Message::Assistant(last)) = s.messages.last() else {
            panic!("missing handoff after {err:#}")
        };
        assert_eq!(
            err.downcast_ref::<PartialAnswer>().unwrap().answer,
            last.text
        );
        for expected in [
            "incomplete",
            "lib.cpp",
            "app.cpp",
            "succeeded",
            "test -s app.cpp",
            "link executable",
        ] {
            assert!(
                last.text.contains(expected),
                "{expected} missing from {}",
                last.text
            );
        }
        assert!(!format!("{:?}", s.messages).contains("never.cpp"));
    }
    Ok(())
}

struct FinalChecks;
#[async_trait::async_trait]
impl Model for FinalChecks {
    async fn complete(&self, r: Request<'_>) -> Result<Reply> {
        if r.agent != "lead" {
            if r.messages.iter().all(|m| !matches!(m, Message::Results(_))) {
                tokio::time::sleep(std::time::Duration::from_secs(480)).await;
                return Ok(call(
                    "write",
                    json!({"path":"delayed","content":"worker finished"}),
                ));
            }
            return Ok(say("artifact ready"));
        }
        if r.messages.len() == 1 {
            return Ok(call(
                "subagent",
                json!({"tasks":[{"name":"writer","task":"make it"}]}),
            ));
        }
        if format!("{:?}", r.messages).contains("Report: artifact ready") {
            assert!(!r.tools.iter().any(|tool| tool.name == "subagent"));
            assert!(r.system.contains("report"));
            return Ok(say("received the final report"));
        }
        Ok(call(
            "update_plan",
            json!({"plan":[{"step":"assemble","status":"in_progress"}]}),
        ))
    }
}
#[tokio::test(start_paused = true)]
async fn running_workers_keep_their_budget_when_the_lead_needs_to_finish() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = agent(&dir);
    a.workers = 1;
    a.max_steps = 4;
    a.access = Access::All;
    a.model = Arc::new(FinalChecks);
    let mut session = Session::default();
    let answer = a.run(&mut session, "deliver", Mode::Swarm).await.unwrap();
    assert_eq!(answer, "received the final report");
    assert_eq!(
        session
            .messages
            .iter()
            .filter(|m| matches!(m, Message::Assistant(_)))
            .count(),
        4
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("delayed")).unwrap(),
        "worker finished"
    );
}

#[derive(Default)]
struct MidTurn(std::sync::Mutex<Option<LeadInput>>);
impl Observer for MidTurn {
    fn lead_input(&self, input: LeadInput) {
        *self.0.lock().unwrap() = Some(input);
    }
}
#[async_trait::async_trait]
impl Model for MidTurn {
    async fn complete(&self, r: Request<'_>) -> Result<Reply> {
        if r.agent == "review" {
            return Ok(call(
                "stop",
                json!({"status":"complete","reason":"verified"}),
            ));
        }
        if r.agent != "lead" {
            assert!(!format!("{:?}", r.messages).contains("commit as you go"));
            return Ok(say("worker done"));
        }
        let first = r.messages.len() == 1;
        if first {
            let input = self.0.lock().unwrap();
            let input = input.as_ref().unwrap();
            input.send("commit as you go")?;
            input.send("include tests")?;
            if r.tools
                .iter()
                .any(|t| t.name == "subagent" && t.schema["properties"]["tasks"]["minItems"] == 1)
            {
                return Ok(call(
                    "subagent",
                    json!({"tasks":[{"name":"dev","task":"probe"}]}),
                ));
            }
        }
        let answer = if first { "early" } else { "received" };
        if r.tools.iter().any(|t| t.name == "finish_goal") {
            return Ok(call(
                "finish_goal",
                json!({"status":"complete","summary":answer,"evidence":"verified"}),
            ));
        }
        Ok(say(answer))
    }
}
#[tokio::test]
async fn messages_sent_during_inference_reach_only_the_lead_before_completion() -> Result<()> {
    for mode in [
        Mode::Chat,
        Mode::Plan,
        Mode::Goal,
        Mode::Persistent,
        Mode::Swarm,
    ] {
        let dir = tempfile::tempdir()?;
        let mut a = agent(&dir);
        let model = Arc::new(MidTurn::default());
        a.workers = 1;
        a.model = model.clone();
        a.observer = model.clone();
        let mut session = Session::default();
        let answer = a.run(&mut session, "start", mode).await?;
        assert!(answer.contains("received"), "{mode:?}: {answer}");
        assert!(session.messages.windows(2).any(|pair| matches!(pair, [Message::User(a),Message::User(b)] if a=="commit as you go" && b=="include tests")));
        assert!(
            model
                .0
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .send("late")
                .is_err()
        );
    }
    Ok(())
}

#[tokio::test]
async fn commands_can_finish_while_the_user_keeps_steering_before_the_first_request() -> Result<()>
{
    let dir = tempfile::tempdir()?;
    let mut agent = agent(&dir);
    let model = Arc::new(MidTurn::default());
    agent.observer = model.clone();
    agent.model = model.clone();
    let mut session = Session::default();
    let context = async {
        let input = model.0.lock().unwrap().clone().expect("open inbox");
        let later = input.clone();
        input
            .send_with_context("explain", async move {
                // A second Enter during the wait must not deadlock or require
                // another inference to deliver.
                later.send("briefly").unwrap();
                vec!["second command".into()]
            })
            .unwrap();
        vec!["first command".into()]
    };
    agent.max_steps = 2;
    let answer = agent
        .run_with_context(&mut session, "start", vec![], Mode::Chat, context)
        .await?;
    assert_eq!(answer, "received");
    let inputs = session
        .messages
        .iter()
        .filter_map(|message| match message {
            Message::User(s) => Some(s.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        inputs,
        [
            "first command",
            "start",
            "second command",
            "explain",
            "briefly"
        ]
    );
    assert_eq!(session.messages.len(), 6);
    Ok(())
}

struct ProjectDocs {
    root: std::path::PathBuf,
    seen: std::sync::Mutex<Vec<String>>,
}
#[async_trait::async_trait]
impl Model for ProjectDocs {
    async fn complete(&self, r: Request<'_>) -> Result<Reply> {
        let mut seen = self.seen.lock().unwrap();
        let context = r
            .messages
            .iter()
            .filter_map(|m| match m {
                Message::User(s) if s.starts_with("AGENTS.md (") => Some(s),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(context.len(), 1);
        let docs = context[0];
        assert!(docs.contains("project overview") && docs.contains("Excerpt ends here"));
        assert!(!docs.contains("outside excerpt") && !docs.contains('�'));
        assert!(!r.system.contains("project overview"));
        if seen.is_empty() {
            std::fs::write(self.root.join("AGENTS.md"), "updated guidance")?;
        }
        let second_turn = docs.ends_with("[Current task]\nreview");
        assert!(docs.contains(if second_turn {
            "updated guidance"
        } else {
            "initial guidance"
        }));
        seen.push(r.agent.into());
        Ok(match r.agent {
            "review" => call("stop", json!({"status":"complete","reason":"checked"})),
            "lead" if !second_turn && r.tools.iter().any(|t| t.name == "subagent") => {
                call("subagent", json!({"tasks":[{"name":"dev","task":"check"}]}))
            }
            _ => say("done"),
        })
    }
}
#[tokio::test]
async fn project_docs_are_shared_per_turn_and_never_accumulate_in_sessions() -> Result<()> {
    let dir = tempfile::tempdir()?;
    std::fs::write(dir.path().join("AGENTS.md"), "initial guidance")?;
    let readme = format!("{:x<2047}🦀outside excerpt", "project overview");
    std::fs::write(dir.path().join("README.md"), readme)?;
    let model = Arc::new(ProjectDocs {
        root: dir.path().into(),
        seen: Default::default(),
    });
    let mut a = agent(&dir);
    a.model = model.clone();
    a.workers = 1;
    a.max_steps = 2;
    let mut session = Session::default();
    a.run(&mut session, "start", Mode::Swarm).await?;
    a.run(&mut session, "review", Mode::Persistent).await?;
    assert!(!format!("{:?}", session.messages).contains("project overview"));
    let seen = model.seen.lock().unwrap();
    assert!(seen.iter().any(|name| name == "dev") && seen.iter().any(|name| name == "review"));
    Ok(())
}

struct BackgroundModel {
    jobs: tools::ShellJobs,
    root: std::path::PathBuf,
}
#[async_trait::async_trait]
impl Model for BackgroundModel {
    async fn complete(&self, r: Request<'_>) -> Result<Reply> {
        let status = r.tools.iter().any(|t| t.name == "shell_status");
        if r.messages.len() == 1 {
            assert!(!status);
            let bash = r.tools.iter().find(|t| t.name == "bash").unwrap();
            assert_eq!(bash.schema["properties"]["background"]["type"], "boolean");
            return Ok(call(
                "bash",
                json!({"command":"printf ready; while [ ! -f release ]; do sleep 0.02; done; echo finished","background":true,"timeout":5}),
            ));
        }
        assert!(status);
        if matches!(r.messages.last(), Some(Message::Results(_))) {
            let messages = format!("{:?}", r.messages.last());
            assert!(messages.contains("Started background shell #1"));
            std::fs::write(self.root.join("release"), "")?;
            // Staged work should arrive before the next answer, with no
            // status calls needed from the model.
            tokio::time::timeout(std::time::Duration::from_secs(4), async {
                while self.jobs.running() > 0 {
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                }
            })
            .await?;
            return Ok(say("working"));
        }
        let Message::User(notice) = r.messages.last().unwrap() else {
            panic!()
        };
        assert!(notice.contains("exit 0") && notice.ends_with("readyfinished\n"));
        Ok(say("verified"))
    }
}

#[tokio::test]
async fn background_completion_reaches_lead_without_polling_and_is_session_scoped() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut a = agent(&dir);
    a.access = Access::All;
    let mut session = Session::default();
    let jobs = session.jobs.clone();
    a.model = Arc::new(BackgroundModel {
        root: dir.path().into(),
        jobs: jobs.clone(),
    });
    assert_eq!(
        a.run(&mut session, "run checks", Mode::Chat).await?,
        "verified"
    );
    assert_eq!(jobs.notifications().len(), 1);
    assert_eq!(
        session
            .messages
            .iter()
            .filter(|m| matches!(m,Message::User(s) if s.starts_with("[Background Bash result")))
            .count(),
        1
    );
    assert!(Session::default().jobs.is_empty());
    Ok(())
}

#[tokio::test]
async fn plan_can_inspect_git_with_no_shell() -> Result<()> {
    struct Plan;
    #[async_trait::async_trait]
    impl Model for Plan {
        async fn complete(&self, r: Request<'_>) -> Result<Reply> {
            if let Some(Message::Results(results)) = r.messages.last() {
                assert!(!results[0].error);
                assert!(results[0].content.contains("preexisting"));
                return Ok(say("inspected"));
            }
            let has = |name: &str| r.tools.iter().any(|t| t.name == name);
            assert!(has("git_status") && has("git_diff"));
            assert!(!has("bash") && !has("edit") && !has("write"));
            Ok(call("git_status", json!({})))
        }
    }
    let d = tempfile::tempdir()?;
    git2::Repository::init(d.path())?;
    std::fs::write(d.path().join("preexisting"), "existing edit")?;
    let mut a = agent(&d);
    a.access = Access::All;
    a.model = Arc::new(Plan);
    assert_eq!(
        a.run(&mut Session::default(), "plan changes", Mode::Plan)
            .await?,
        "inspected"
    );
    Ok(())
}

#[tokio::test]
async fn steering_skips_unstarted_mutations_with_paired_results() -> Result<()> {
    #[derive(Default)]
    struct Batch(MidTurn);
    impl Observer for Batch {
        fn lead_input(&self, input: LeadInput) {
            self.0.lead_input(input);
        }
        fn event(&self, _: &str, event: Event<'_>) {
            if let Event::Result(r) = event
                && r.id == "first"
            {
                self.0
                    .0
                    .lock()
                    .unwrap()
                    .as_ref()
                    .unwrap()
                    .send("hold off")
                    .unwrap();
            }
        }
    }
    #[async_trait::async_trait]
    impl Model for Batch {
        async fn complete(&self, r: Request<'_>) -> Result<Reply> {
            if r.messages.len() == 1 {
                return Ok(Reply {
                    calls: ["first", "second", "third"]
                        .into_iter()
                        .map(|id| Call {
                            id: id.into(),
                            name: "write".into(),
                            args: json!({"path":id,"content":"changed"}),
                        })
                        .collect(),
                    ..Default::default()
                });
            }
            let Some(Message::User(s)) = r.messages.last() else {
                panic!()
            };
            assert_eq!(s, "hold off");
            let Message::Results(results) = &r.messages[r.messages.len() - 2] else {
                panic!()
            };
            assert_eq!(results.len(), 3);
            assert!(
                results[1..]
                    .iter()
                    .all(|r| r.error && r.content.contains("Skipped"))
            );
            Ok(say("held"))
        }
    }
    let dir = tempfile::tempdir()?;
    let mut a = agent(&dir);
    let b = Arc::new(Batch::default());
    a.model = b.clone();
    a.observer = b;
    a.access = Access::Write;
    a.run(&mut Session::default(), "go", Mode::Chat).await?;
    assert!(dir.path().join("first").exists() && !dir.path().join("second").exists());
    Ok(())
}
