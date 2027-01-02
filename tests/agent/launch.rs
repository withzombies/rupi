use super::*;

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
                    Some(Message::User(s)) => s.contains("subagent tool is available now"),
                    Some(Message::Results(v)) =>
                        v[0].error && v[0].content.contains("subagent tool is available now"),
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

#[tokio::test]
async fn stale_reads_get_individual_errors_and_one_brief_launch_correction() -> Result<()> {
    let root = tempfile::tempdir()?;
    std::fs::write(root.path().join("api.rs"), "fn existing() {}")?;
    let mut a = agent(&root);
    a.access = Access::Write;
    a.workers = 31;
    a.model = respond(|r| {
        if r.agent != "lead" {
            return Ok(say("finished"));
        }
        if !r.options.require_tool {
            return Ok(say("integrated"));
        }
        if !r.tools.iter().any(|t| t.name == "subagent") {
            return Ok(call("read", json!({"path":"api.rs"})));
        }
        match r.messages.last().unwrap() {
            Message::User(_) => Ok(calls(std::array::from_fn::<_, 4, _>(|_| {
                ("read", json!({"path":"api.rs"}))
            }))),
            Message::Results(v) => {
                assert_eq!(v.len(), 4);
                for (result, id) in v.iter().zip(["id", "id-1", "id-2", "id-3"]) {
                    assert_eq!(result.id, id);
                    assert!(result.error && result.name == "read");
                }
                let bytes = v.iter().map(|r| r.content.len()).sum::<usize>();
                assert!(bytes < 384, "stale reads repeated {bytes} bytes");
                assert_eq!(
                    v[0].content,
                    "Error: Not run. Assign workers with subagent first."
                );
                let retry = &v.last().unwrap().content;
                assert!(
                    retry.contains("Delegate")
                        && retry.contains("tasks")
                        && retry.contains("name")
                        && retry.contains("Implement")
                        && retry.contains("test"),
                    "{retry}"
                );
                assert_eq!(
                    v.iter()
                        .filter(|r| r.content.contains("31 workers"))
                        .count(),
                    1
                );
                assert!(
                    v.last()
                        .unwrap()
                        .content
                        .contains("subagent tool is available now")
                );
                Ok(call(
                    "subagent",
                    json!({"tasks":[{"name":"api","task":"fix api.rs"}]}),
                ))
            }
            _ => panic!("missing launch guidance"),
        }
    });
    let mut session = Session::default();
    assert_eq!(
        a.run(&mut session, "fix api.rs", Mode::Swarm).await?,
        "integrated"
    );
    assert_eq!(session.posts.len(), 1);
    Ok(())
}

struct ExistingProject {
    truncate_first: bool,
    request: String,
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
            // The inspection tools are temporary. Avoid teaching the lead
            // that delegation will be unavailable for the entire turn.
            assert!(r.system.contains("subagent") && r.system.contains("after inspection"));
            assert!(!r.tools.iter().any(|t| t.name == "subagent"));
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
            assert_eq!(r.options.max_tokens, None);
            assert_eq!(r.tools.len(), 1);
            assert_eq!(r.tools[0].name, "subagent");
            assert!(r.system.contains("existing"));
            let Some(Message::User(launch)) = r.messages.last() else {
                panic!("missing assignment instruction");
            };
            assert!(
                launch.contains("tools changed")
                    && launch.contains("subagent tool is available now")
            );
            // Preserve intent after a large inspection without elevating it
            // to system text, recopying project data or dropping a constraint.
            assert!(history.contains("Project convention"));
            assert!(!launch.contains("Project convention") && !launch.contains("fn existing()"));
            assert!(!r.system.contains(&self.request));
            if self.request.len() < 512 {
                assert!(launch.contains(&self.request), "{launch}");
            } else {
                assert!(!launch.contains("Long request"));
            }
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
    struct Limits(AtomicUsize, Access, usize);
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
            let cap = [Some(1024), Some(2048), None, None][n];
            assert_eq!(r.options.max_tokens, cap);
            assert_eq!(n >= 2, r.tools.iter().any(|t| t.name == "subagent"));
            if n == 1 || n == 3 {
                let Some(Message::User(prompt)) = r.messages.last() else {
                    panic!("missing retry")
                };
                assert!(!prompt.contains("focused edits"), "{prompt}");
                if n == 3 {
                    assert!(
                        prompt.contains("subagent") && prompt.contains("tasks array"),
                        "{prompt}"
                    );
                    assert!(
                        prompt.contains("independent") && prompt.contains("review-only"),
                        "{prompt}"
                    );
                    assert_eq!(prompt.contains("Implement"), self.1 != Access::Read);
                    assert_eq!(
                        prompt.contains("coverage"),
                        self.1 != Access::Read && self.2 > 1
                    );
                } else {
                    assert!(
                        prompt.contains("inspect") && !prompt.contains("call subagent"),
                        "{prompt}"
                    );
                }
            }
            if n < 3 {
                return Err(http::OutputLimit(cap.unwrap_or(32768)).into());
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
    for (access, workers) in [(Access::Read, 2), (Access::Write, 1), (Access::Write, 2)] {
        a.access = access;
        a.workers = workers;
        a.model = Arc::new(Limits(AtomicUsize::new(0), access, workers));
        let mut s = Session::default();
        assert_eq!(a.run(&mut s, "check", Mode::Swarm).await?, "integrated");
        assert_eq!(s.posts.len(), 1);
    }
    Ok(())
}

#[tokio::test]
async fn an_existing_project_gets_one_inspection_batch_before_delegation() {
    let d = tempfile::tempdir().unwrap();
    for (path, body) in [
        ("src/api.rs", "fn existing() {}"),
        ("AGENTS.md", "Project convention"),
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
    for (truncate_first, request) in [
        (false, "Get the API working and tested.".to_owned()),
        (true, "Review the API. Findings only, no edits.".to_owned()),
        (
            false,
            format!("Long request {}. No edits.", "detail ".repeat(500)),
        ),
    ] {
        a.model = Arc::new(ExistingProject {
            truncate_first,
            request: request.clone(),
        });
        assert_eq!(
            a.run(&mut Session::default(), &request, Mode::Swarm)
                .await
                .unwrap(),
            "done"
        );
    }
}

#[tokio::test]
async fn swarm_checks_the_split_in_the_launch_call_even_without_inspection() -> Result<()> {
    for (mode, workflow, inspect, access) in [
        (Mode::Swarm, false, false, Access::Write),
        (Mode::Swarm, false, true, Access::Read),
        (Mode::PersistentSwarm, false, true, Access::All),
        (Mode::PersistentSwarm, true, true, Access::Write),
    ] {
        let root = tempfile::tempdir()?;
        if inspect {
            std::fs::write(root.path().join("contract"), "keep empty keys")?;
        }
        let mut a = agent(&root);
        a.access = access;
        a.workflow = workflow;
        a.max_steps = if inspect { 3 } else { 2 };
        a.max_requests = Some(a.max_steps + 1); // one worker report
        a.model = respond(move |r| {
            if r.agent != "lead" {
                assert!(!r.system.contains("Check the split"));
                return Ok(say("Empty keys are preserved"));
            }
            if r.tools.is_empty() {
                return Ok(say("verified"));
            }
            if r.tools.iter().any(|t| t.name == "read") {
                assert!(
                    inspect && r.system.contains("acceptance") && r.system.contains("gaps"),
                    "{}",
                    r.system
                );
                return Ok(call("read", json!({"path":"contract"})));
            }
            assert_eq!(r.tools.len(), 1);
            assert_eq!(r.tools[0].name, "subagent");
            for part in ["Check the split", "requirements", "dependencies", "owners"] {
                assert!(r.system.contains(part), "{}", r.system);
            }
            let task = &r.tools[0].schema["properties"]["tasks"]["items"]["properties"]["task"]["description"];
            if access == Access::Read {
                assert!(task.as_str().unwrap().contains("evidence"));
            } else {
                for part in ["outcome", "handoff", "check"] {
                    assert!(
                        task.as_str().unwrap().contains(part),
                        "missing {part}: {task}"
                    );
                }
            }
            if access != Access::Read {
                assert!(r.system.contains("acceptance criteria") && r.system.contains("shared"));
                assert!(r.system.contains("exact interfaces"));
                if inspect {
                    assert!(matches!(r.messages.last(), Some(Message::User(hint))
                        if hint.contains("exact requested signatures") && hint.contains("shared")));
                }
            }
            assert_eq!(
                r.messages.iter().any(|m| matches!(m, Message::Results(rs)
                if rs[0].content == "keep empty keys")),
                inspect
            );
            Ok(call(
                "subagent",
                json!({"tasks":[{"name":"keys","task":"Check empty keys"}]}),
            ))
        });
        let answer = a
            .run(&mut Session::default(), "Check empty keys", mode)
            .await?;
        assert_eq!(answer, "verified");
    }
    Ok(())
}

#[tokio::test]
async fn swarms_batch_independent_work_without_forcing_redundant_assignments() -> Result<()> {
    let root = tempfile::tempdir()?;
    std::fs::write(root.path().join("README"), "modules")?;
    let mut a = agent(&root);
    for (access, limit) in [
        (Access::Write, 31),
        (Access::Read, 31),
        (Access::Write, 5),
        (Access::All, 32),
    ] {
        a.workers = limit;
        a.access = access;
        a.model = respond(move |r| {
            if r.agent != "lead" {
                return Ok(say("checked"));
            }
            if r.tools.len() == 1 && r.tools[0].name == "subagent" {
                let tasks = &r.tools[0].schema["properties"]["tasks"];
                assert_eq!(tasks["minItems"], 1);
                assert_eq!(tasks["maxItems"], limit);
                let expected = format!("up to {limit} workers");
                assert!(
                    r.system.contains("one batch")
                        && r.system.contains("as many as possible")
                        && r.system.contains("independent")
                        && r.system.contains("avoid duplicate")
                        && r.system.contains(&expected)
                        && r.system.contains("broad")
                        && r.system.contains("narrow"),
                    "{}",
                    r.system
                );
                let Some(Message::User(hint)) = r.messages.last() else {
                    panic!("missing launch hint")
                };
                assert!(
                    hint.contains("independent")
                        && hint.contains("as many as possible")
                        && hint.contains("smaller user limit")
                        && hint.contains("one call")
                        && hint.contains(&expected)
                        && !hint.contains(&format!("aim for {limit}"))
                        && !hint.contains("8 workers")
                        && !hint.contains("at least two"),
                    "{hint}"
                );
                if access == Access::Read {
                    assert!(hint.contains("findings") && !hint.contains("implementation"));
                    assert!(!hint.contains("writing code") && !r.system.contains("writing code"));
                } else {
                    assert!(hint.contains("review-only") && hint.contains("complete behavior"));
                    assert!(hint.contains("failure cases") && hint.contains("runnable tests"));
                    assert!(
                        hint.contains("unblocked") && hint.contains("own files"),
                        "{hint}"
                    );
                    assert!(
                        r.system.contains("implementation")
                            && r.system.contains("regression tests")
                    );
                    assert!(
                        hint.contains("most workers")
                            && hint.contains("code and tests")
                            && hint.contains("alongside")
                            && hint.contains("each requested outcome"),
                        "{hint}"
                    );
                }
                return Ok(call(
                    "subagent",
                    json!({"tasks":[{"name":"one","task":"check path 1"},{"name":"two","task":"check path 2"}]}),
                ));
            }
            if r.tools.iter().any(|t| t.name == "board") {
                let history = batch_reports(r.messages);
                let checklist = r.tools.iter().find(|t| t.name == "update_plan").unwrap();
                assert!(checklist.description.contains("Each requested outcome"));
                assert!(checklist.description.contains("blocked"));
                assert!(history.contains("before waiting"));
                assert!(history.contains("repeat reviews") && history.contains("new evidence"));
                assert!(history.contains("as many as possible"));
                assert!(!history.contains("board(wait=120)"));
                assert!(history.contains(&format!("You can start {} more workers", limit - 2)));
                return Ok(say("done"));
            }
            assert!(
                r.system.contains(&format!("You have {limit} workers.")),
                "{}",
                r.system
            );
            assert!(r.system.contains("as many as possible") && r.system.contains("independent"));
            assert!(r.system.contains("smaller user limit") && r.system.contains("before launch"));
            Ok(call("ls", json!({})))
        });
        assert_eq!(
            a.run(
                &mut Session::default(),
                "Inspect the two requested paths",
                Mode::Swarm
            )
            .await?,
            "done"
        );
    }
    Ok(())
}

#[tokio::test]
async fn a_fresh_swarm_delegates_code_and_tests_even_without_an_inspection_hint() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut a = agent(&root);
    a.workers = 13;
    a.access = Access::Write;
    a.model = respond(|r| {
        if r.agent != "lead" || r.tools.len() != 1 || r.tools[0].name != "subagent" {
            return Ok(say("done"));
        }
        assert!(
            r.system.contains("most workers")
                && r.system.contains("code and tests")
                && r.system.contains("review-only")
                && r.system.contains("shared")
                && r.system.contains("once")
                && r.system.contains("while others investigate")
                && r.system.contains("independently testable")
                && !r.system.contains("under 20 words"),
            "{}",
            r.system
        );
        Ok(call(
            "subagent",
            json!({"tasks":[{"name":"parser","task":"Implement the parser"}]}),
        ))
    });
    a.run(
        &mut Session::default(),
        "Build the parser and its tests",
        Mode::Swarm,
    )
    .await?;
    Ok(())
}
