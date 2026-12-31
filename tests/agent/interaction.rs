use super::*;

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
        if r.tools.is_empty() {
            return Ok(say("Choose blue."));
        }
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
                json!({"question":"Which?","options":["red","blue"],"recommended":1}),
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

#[tokio::test]
async fn persistent_questions_require_a_valid_recommendation_before_asking() {
    let d = tempfile::tempdir().unwrap();
    let mut a = agent(&d);
    a.max_steps = 2;
    a.observer = Arc::new(Questions);
    a.model = respond(|r| {
        assert_eq!(r.agent, "lead");
        if r.tools.is_empty() {
            let Some(Message::Results(v)) = r.messages.last() else {
                panic!()
            };
            assert_eq!(v.len(), 7);
            for result in &v[..6] {
                assert!(result.error, "{result:?}");
            }
            assert_eq!(v[6].content, "blue");
            return Ok(say("done"));
        }
        let ask = r.tools.iter().find(|t| t.name == "ask_user").unwrap();
        assert!(r.system.contains("recommend") && r.system.contains("60 seconds"));
        assert_eq!(
            ask.schema["required"],
            json!(["question", "options", "recommended"])
        );
        assert_eq!(ask.schema["properties"]["recommended"]["minimum"], 1);
        Ok(calls([
            ("ask_user", json!({"question":"Missing options"})),
            (
                "ask_user",
                json!({"question":"Invisible","options":["\u{1b}"],"recommended":1}),
            ),
            (
                "ask_user",
                json!({"question":"Missing choice","options":["a","b"]}),
            ),
            (
                "ask_user",
                json!({"question":"Out of range","options":["a"],"recommended":2}),
            ),
            (
                "ask_user",
                json!({"question":"Zero","options":["a"],"recommended":0}),
            ),
            (
                "ask_user",
                json!({"question":"Blank","options":["a","  "],"recommended":2}),
            ),
            (
                "ask_user",
                json!({"question":"Which?","options":["red","blue"],"recommended":2}),
            ),
        ]))
    });
    let mut s = Session::default();
    assert_eq!(
        a.run(&mut s, "choose", Mode::Persistent).await.unwrap(),
        "done"
    );
}

#[tokio::test]
async fn a_list_of_options_always_needs_a_recommendation() {
    let d = tempfile::tempdir().unwrap();
    let mut a = agent(&d);
    a.observer = Arc::new(Questions);
    a.model = respond(|r| {
        if let Message::Results(v) = r.messages.last().unwrap() {
            assert!(v[0].error && v[0].content.contains("recommended"), "{v:?}");
            return Ok(say("done"));
        }
        Ok(call(
            "ask_user",
            json!({"question":"Which?","options":["red","blue"]}),
        ))
    });
    a.run(&mut Session::default(), "choose", Mode::Chat)
        .await
        .unwrap();
}

#[tokio::test(start_paused = true)]
async fn persistent_questions_time_out_for_an_observer_that_only_implements_ask() {
    struct Waiting;
    #[async_trait::async_trait]
    impl Observer for Waiting {
        fn can_ask(&self) -> bool {
            true
        }
        async fn ask(&self, _: &str, _: &str, _: &[String]) -> Option<String> {
            std::future::pending().await
        }
    }
    let d = tempfile::tempdir().unwrap();
    let mut a = agent(&d);
    a.max_steps = 2;
    a.observer = Arc::new(Waiting);
    a.model = respond(|r| {
        assert_eq!(r.agent, "lead");
        if let Message::Results(v) = r.messages.last().unwrap() {
            assert!(
                !v[0].error && v[0].content.contains("automatic") && v[0].content.ends_with("blue")
            );
            return Ok(say("done"));
        }
        Ok(call(
            "ask_user",
            json!({"question":"Which?","options":["red","blue"],"recommended":2}),
        ))
    });
    let mut session = Session::default();
    let start = tokio::time::Instant::now();
    tokio::time::timeout(
        std::time::Duration::from_secs(61),
        a.run(&mut session, "choose", Mode::Persistent),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(start.elapsed().as_secs(), 60);
}

#[derive(Default)]
struct MidTurn(std::sync::Mutex<Option<LeadInput>>);
impl MidTurn {
    fn send(&self, text: &str) -> Result<()> {
        self.0.lock().unwrap().as_ref().unwrap().send(text)
    }
}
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
            self.send("commit as you go")?;
            self.send("include tests")?;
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
                json!({"status":"answered","summary":answer,"evidence":"from the conversation"}),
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
        Mode::Reviewed,
        Mode::Swarm,
    ] {
        let dir = tempfile::tempdir()?;
        let mut a = agent(&dir);
        let model = Arc::new(MidTurn::default());
        a.workers = 1;
        if mode == Mode::Persistent {
            a.max_steps = 2;
        }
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
    let inbox = LeadInbox::default();
    let early = inbox.sender();
    let mut receipt = early.send_tracked("use the debug build", std::future::ready(vec![]))?;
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
        .run_with_inbox(&mut session, "start", vec![], Mode::Chat, context, inbox)
        .await?;
    assert_eq!(answer, "received");
    receipt.try_recv()?;
    assert!(early.send("too late").is_err());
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
            "use the debug build",
            "second command",
            "explain",
            "briefly"
        ]
    );
    assert_eq!(session.messages.len(), 7);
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

#[tokio::test]
async fn a_correction_sent_with_a_failing_review_takes_priority_without_a_queue() -> Result<()> {
    struct CorrectDuringReview(Arc<MidTurn>);
    #[async_trait::async_trait]
    impl Model for CorrectDuringReview {
        async fn complete(&self, request: Request<'_>) -> Result<Reply> {
            let corrected = request
                .messages
                .iter()
                .any(|m| matches!(m, Message::User(s) if s == "correction"));
            if request.agent == "review" {
                if !corrected {
                    self.0.send("correction")?;
                    anyhow::bail!("obsolete review");
                }
                return Ok(call(
                    "stop",
                    json!({"status":"complete","reason":"verified"}),
                ));
            }
            Ok(say(if corrected { "adjusted" } else { "draft" }))
        }
    }
    let dir = tempfile::tempdir()?;
    let mut a = agent(&dir);
    let input = Arc::new(MidTurn::default());
    a.model = Arc::new(CorrectDuringReview(input.clone()));
    a.observer = input;
    let mut session = Session::default();
    let answer = a.run(&mut session, "start", Mode::Reviewed).await?;
    assert_eq!(answer, "adjusted\ncomplete: verified");
    assert!(matches!(&session.messages[..],
        [_, Message::Assistant(first), Message::User(s), Message::Assistant(last)]
        if first.text == "draft" && s == "correction" && last.text == answer
    ));
    Ok(())
}

#[tokio::test]
async fn steering_during_shell_observation_still_prevents_launch() -> Result<()> {
    struct Pause(MidTurn);
    #[async_trait::async_trait]
    impl Observer for Pause {
        fn lead_input(&self, input: LeadInput) {
            self.0.lead_input(input);
        }
        async fn shell_boundary(&self, who: &str, _: &Call, phase: ShellPhase) {
            assert_eq!(who, "lead");
            assert_eq!(phase, ShellPhase::Before);
            self.0.send("wait").unwrap();
        }
    }
    #[async_trait::async_trait]
    impl Model for Pause {
        async fn complete(&self, r: Request<'_>) -> Result<Reply> {
            if r.messages.len() == 1 {
                return Ok(call("bash", json!({"command":"touch forbidden"})));
            }
            assert!(matches!(r.messages.last(),Some(Message::User(s)) if s=="wait"));
            assert!(r.messages.iter().any(|m| matches!(m,Message::Results(v) if v[0].error && v[0].content.contains("Skipped"))));
            Ok(say("waiting"))
        }
    }
    let dir = tempfile::tempdir()?;
    let mut a = agent(&dir);
    let pauses = Arc::new(Pause(MidTurn::default()));
    a.access = Access::All;
    a.model = pauses.clone();
    a.observer = pauses;
    assert_eq!(
        a.run(&mut Session::default(), "create", Mode::Chat).await?,
        "waiting"
    );
    assert!(!dir.path().join("forbidden").exists());
    Ok(())
}

#[tokio::test]
async fn steering_cuts_short_a_status_wait_and_leaves_the_job_running() -> Result<()> {
    struct Redirect(MidTurn);
    impl Observer for Redirect {
        fn lead_input(&self, input: LeadInput) {
            self.0.lead_input(input);
        }
        fn event(&self, _: &str, event: Event<'_>) {
            if matches!(event, Event::Tool(c) if c.name == "shell_status") {
                self.0.send("report progress now").unwrap();
            }
        }
    }
    let dir = tempfile::tempdir()?;
    let mut a = agent(&dir);
    let mut session = Session::default();
    let id = session.jobs.start(a.workspace.clone(), "sleep 20", 25)?;
    a.observer = Arc::new(Redirect(MidTurn::default()));
    a.model = respond(|r| {
        if r.messages.len() == 1 {
            return Ok(call("shell_status", json!({"id":"#1","wait":120})));
        }
        assert!(matches!(r.messages.last(), Some(Message::User(s)) if s=="report progress now"));
        assert!(r.messages.iter().any(
            |m| matches!(m,Message::Results(v) if !v[0].error && v[0].content.contains("running"))
        ));
        Ok(say("still running"))
    });
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(4),
        a.run(&mut session, "check", Mode::Chat),
    )
    .await??;
    assert_eq!(result, "still running");
    assert!(session.jobs.control(&id)?.active());
    session.jobs.stop(&id)?;
    Ok(())
}
