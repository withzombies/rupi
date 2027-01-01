use super::*;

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
async fn goal_prepares_a_checklist_alongside_work_without_a_planning_turn() -> Result<()> {
    let d = tempfile::tempdir()?;
    std::fs::write(d.path().join("contract"), "preserve empty keys")?;
    let mut a = agent(&d);
    a.access = Access::Write;
    a.max_steps = 3;
    a.max_requests = Some(3);
    let opening = std::sync::OnceLock::new();
    a.model = respond(move |r| {
        let results = r
            .messages
            .iter()
            .filter(|m| matches!(m, Message::Results(_)))
            .count();
        if results == 2 {
            assert_eq!(r.tools.len(), 1);
            assert_eq!(r.tools[0].name, "finish_goal");
            assert!(r.system.contains("each requested outcome"), "{}", r.system);
            assert!(!r.system.contains("update_plan"));
            return Ok(call(
                "finish_goal",
                json!({
                    "status":"complete","summary":"Checked the contract","evidence":"Empty keys are preserved"
                }),
            ));
        }
        assert_eq!(opening.get_or_init(|| r.system.to_owned()), r.system);
        let plan = r.tools.iter().find(|t| t.name == "update_plan").unwrap();
        let finish = r.tools.iter().find(|t| t.name == "finish_goal").unwrap();
        assert!(
            finish
                .description
                .contains("evidence for each requested outcome")
        );
        assert!(r.system.contains("Call finish_goal"));
        assert!(r.system.contains("independent tasks via subagent"));
        let role = r.system.lines().next().unwrap();
        assert!(
            role.contains("multi-part goals")
                && role.contains("update_plan")
                && role.contains("targeted reads together"),
            "{role}"
        );
        for part in [
            "acceptance",
            "dependencies",
            "requirements",
            "Each requested outcome",
            "expected result",
            "blocked",
            "evidence",
        ] {
            assert!(plan.description.contains(part), "{}", plan.description);
        }
        assert!(
            role.contains("own checklist item") && role.contains("observable"),
            "{role}"
        );
        assert!(r.tools.iter().any(|t| t.name == "edit"));
        if results == 0 {
            return Ok(calls([
                (
                    "update_plan",
                    json!({"plan":[{"step":"Check empty keys","status":"in_progress"}]}),
                ),
                ("read", json!({"path":"contract"})),
            ]));
        }
        assert!(matches!(r.messages.last(), Some(Message::Results(rs)) if
            rs.len() == 2 && !rs[0].error && rs[1].content == "preserve empty keys"));
        Ok(call(
            "update_plan",
            json!({"plan":[{"step":"Check empty keys","status":"completed"}]}),
        ))
    });
    let mut s = Session::default();
    a.run(&mut s, "Verify the key contract", Mode::Goal).await?;
    assert_eq!(s.completion, Some(Completion::Complete));
    assert_eq!(s.todos[0].status, Status::Completed);
    Ok(())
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

#[derive(Default)]
struct CheckPrompt(tokio::sync::Notify);
#[async_trait::async_trait]
impl Model for CheckPrompt {
    async fn complete(&self, r: Request<'_>) -> Result<Reply> {
        let sys = r.system;
        assert!(sys.contains("rupi") && sys.contains("TEST INSTRUCTIONS"));
        // Budget for the longer Linux sandbox description even on macOS.
        let longest = sys.replace("(offline)", "(private loopback within one command)");
        assert!(
            longest.split_whitespace().count() <= 125,
            "prompt too long: {longest}"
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
        // The lead's longest regular swarm prompt requires an active worker
        // and a free slot. Keep one worker live until the lead sees that step.
        if r.agent == "dev" {
            tokio::time::timeout(std::time::Duration::from_secs(4), self.0.notified()).await?;
        } else if r.agent == "lead" && has("board") {
            self.0.notify_one();
        }
        if r.agent != "lead" {
            assert!(sys.contains("peers"));
            let identity = format!("Your worker name is {}.", r.agent);
            assert!(
                r.messages
                    .iter()
                    .any(|m| matches!(m, Message::User(s) if s.ends_with(&identity)))
            );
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
                json!({"status":"answered","summary":"ok","evidence":"from the prompt"}),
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
            assert!(
                sys.contains("active project") && !sys.contains("$TMPDIR"),
                "{sys}"
            );
        }
        Ok(say("done"))
    }
}
#[tokio::test]
async fn short_prompt_tracks_role_mode_and_enabled_tools() {
    let d = tempfile::tempdir().unwrap();
    let mut a = agent(&d);
    a.instructions = "TEST INSTRUCTIONS".into();
    for mode in [Mode::Chat, Mode::Swarm, Mode::Plan, Mode::Goal] {
        for access in [Access::All, Access::Write, Access::Read] {
            a.model = Arc::new(CheckPrompt::default());
            a.access = access;
            a.run(&mut Session::default(), "test", mode).await.unwrap();
        }
    }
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
        assert_eq!(
            reminders,
            usize::from(steps == 8 && r.tools.iter().any(|t| t.name == "edit")),
            "step {steps}"
        );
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

#[tokio::test]
async fn one_remaining_step_offers_only_actions_the_current_mode_can_finish() -> Result<()> {
    struct LastStep(Mode);
    #[async_trait::async_trait]
    impl Model for LastStep {
        async fn complete(&self, r: Request<'_>) -> Result<Reply> {
            let names = r.tools.iter().map(|t| t.name.as_str()).collect::<Vec<_>>();
            if r.agent == "review" {
                assert_eq!(self.0, Mode::Reviewed);
                assert_eq!(names, ["recommend", "stop"]);
                return Ok(call(
                    "stop",
                    json!({"status":"complete","reason":"verified"}),
                ));
            }
            assert_eq!(r.agent, "lead");
            assert_eq!(r.options.require_tool, self.0 == Mode::Goal);
            match self.0 {
                Mode::Goal => {
                    assert_eq!(names, ["finish_goal"]);
                    assert!(r.system.contains("evidence"));
                    return Ok(call(
                        "finish_goal",
                        json!({"status":"blocked","summary":"pending","evidence":"missing input"}),
                    ));
                }
                Mode::Chat => {
                    assert!(names.contains(&"write") && names.contains(&"update_plan"));
                    assert!(!names.contains(&"subagent"));
                }
                Mode::Plan | Mode::Persistent | Mode::Reviewed => {
                    assert!(names.is_empty(), "{names:?}");
                    assert_eq!(r.options.prefer_direct, self.0 == Mode::Plan);
                    assert!(!r.system.contains("subagent"));
                }
                Mode::Swarm | Mode::PersistentSwarm => panic!("no budget to launch a swarm"),
            }
            Ok(say("final answer"))
        }
    }
    let d = tempfile::tempdir()?;
    let mut a = agent(&d);
    a.access = Access::All;
    a.max_steps = 1;
    for mode in [
        Mode::Chat,
        Mode::Plan,
        Mode::Goal,
        Mode::Persistent,
        Mode::Reviewed,
        Mode::PersistentSwarm,
        Mode::Swarm,
    ] {
        a.model = Arc::new(LastStep(mode));
        let mut state = Session::default();
        let result = a.run(&mut state, "check", mode).await;
        if mode.is_swarm() {
            assert!(result.unwrap_err().to_string().contains("Too few steps"));
            assert!(state.messages.is_empty());
        } else {
            let answer = result?;
            assert!(
                matches!(state.messages.last(), Some(Message::Assistant(reply)) if reply.text == answer)
            );
        }
    }
    Ok(())
}
