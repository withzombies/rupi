use super::*;
use std::sync::{Mutex, OnceLock};

// Compare exactly what a provider sees, including tool order and descriptions.
pub(super) fn prefix(r: &Request<'_>) -> Value {
    json!([
        r.system,
        r.tools
            .iter()
            .map(|t| json!([t.name, t.description, t.schema]))
            .collect::<Vec<_>>()
    ])
}

#[tokio::test]
async fn project_context_stays_at_the_front_and_out_of_saved_history() -> Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("AGENTS.md");
    std::fs::write(&path, "original rules")?;
    let mut a = agent(&root);
    let prior = Mutex::new(Vec::new());
    a.model = respond(move |r| {
        let mut prior = prior.lock().unwrap();
        let wire = r.messages.iter().map(|m| json!(m)).collect::<Vec<_>>();
        let text = format!("{:?}", r.messages);
        if text.contains("third question") {
            assert!(text.contains("revised rules") && !text.contains("original rules"));
        } else {
            assert_eq!(text.matches("original rules").count(), 1);
            assert!(wire.starts_with(&prior), "an earlier request was rewritten");
        }
        assert!(!r.system.contains("rules"));
        *prior = wire;
        Ok(say("noted"))
    });
    let mut session = Session::default();
    for task in ["first question", "second question", "third question"] {
        if task.starts_with("third") {
            std::fs::write(&path, "revised rules")?;
        }
        a.run(&mut session, task, Mode::Chat).await?;
        assert!(!format!("{:?}", session.messages).contains("rules"));
        assert!(
            matches!(&session.messages[session.messages.len() - 2], Message::User(s) if s == task)
        );
    }
    Ok(())
}

#[tokio::test]
async fn swarm_inspection_reuses_project_context_when_the_staged_count_changes() -> Result<()> {
    let root = tempfile::tempdir()?;
    let repo = git2::Repository::init(root.path())?;
    std::fs::write(root.path().join("AGENTS.md"), "shared project instructions")?;
    for name in ["one", "two"] {
        std::fs::write(root.path().join(name), "existing work")?;
    }
    let mut index = repo.index()?;
    let mut a = agent(&root);
    a.workers = 1;
    let first = Arc::new(OnceLock::new());
    for (count, name) in [None, Some("one"), Some("two")].into_iter().enumerate() {
        if let Some(name) = name {
            index.add_path(std::path::Path::new(name))?;
            index.write()?;
        }
        let baseline = first.clone();
        a.model = respond(move |r| {
            if r.tools.len() == 1 && r.tools[0].name == "subagent" {
                return Ok(call(
                    "subagent",
                    json!({"tasks":[{"name":"dev","task":"review"}]}),
                ));
            }
            let notice = format!("Already staged at turn start: {count} changed path(s)");
            if r.agent == "lead" && r.options.require_tool {
                let wire = json!([prefix(&r), r.messages[0]]);
                assert!(wire.to_string().contains("shared project instructions"));
                assert!(
                    baseline.get_or_init(|| wire.clone()) == &wire,
                    "inspection prefix changed"
                );
                let messages = format!("{:?}", r.messages);
                assert_eq!(messages.contains(&notice), count > 0);
                assert!(r.system.contains("Preserve work staged at turn start"));
                return Ok(call("git_status", json!({})));
            }
            assert_eq!(r.system.contains(&notice), count > 0);
            Ok(say("reviewed"))
        });
        let mut session = Session::default();
        a.run(&mut session, "review the project", Mode::Swarm)
            .await?;
        assert!(first.get().is_some());
        assert!(!format!("{:?}", session.messages).contains("Already staged at turn start"));
    }
    Ok(())
}

#[tokio::test]
async fn workers_share_the_project_prefix_and_keep_their_own_identity() -> Result<()> {
    let root = tempfile::tempdir()?;
    std::fs::write(root.path().join("AGENTS.md"), "shared rules for both peers")?;
    for (mode, access, shared) in [
        (Mode::Chat, Access::Write, false),
        (Mode::Chat, Access::Write, true),
        (Mode::Swarm, Access::Read, true),
        (Mode::Swarm, Access::Write, false),
        (Mode::Swarm, Access::Write, true),
    ] {
        let mut a = agent(&root);
        a.workers = 2;
        a.access = access;
        let seen = Arc::new(Mutex::new(Vec::new()));
        let peers = seen.clone();
        a.model = respond(move |r| {
            if r.agent != "lead" {
                let Message::User(task) = &r.messages[0] else {
                    panic!("missing task")
                };
                let (project, scope) = task.split_once("[End of project reference]").unwrap();
                assert!(project.contains("shared rules for both peers"));
                assert!(!r.system.contains("preserve labels"));
                assert!(!project.contains("preserve labels"));
                let (common, _) = scope.split_once("check ").unwrap();
                peers.lock().unwrap().push((
                    json!([prefix(&r), project, common]),
                    r.agent.to_owned(),
                    scope.to_owned(),
                ));
                return Ok(say("checked"));
            }
            if (mode == Mode::Chat && r.messages.len() == 1)
                || (r.tools.len() == 1 && r.tools[0].name == "subagent")
            {
                let tool = r.tools.iter().find(|t| t.name == "subagent").unwrap();
                assert_eq!(tool.schema["properties"]["shared"]["type"], "string");
                assert_eq!(tool.schema["required"], json!(["tasks"]));
                let mut args = json!({"tasks":[
                    {"name":"north","task":"check first path"},
                    {"name":"south","task":"check second path"}
                ]});
                if shared {
                    args["shared"] = json!("preserve labels\ninclude Unicode");
                }
                return Ok(call("subagent", args));
            }
            if r.options.require_tool {
                return Ok(call("ls", json!({})));
            }
            Ok(say("done"))
        });
        a.run(&mut Session::default(), "check both paths", mode)
            .await?;
        let recorded = seen.lock().unwrap();
        assert_eq!(recorded.len(), 2);
        assert!(
            recorded[0].0 == recorded[1].0,
            "worker identities split the shared prefix"
        );
        for (_, name, scope) in recorded.iter() {
            assert!(scope.contains(&format!("Your worker name is {name}.")));
            let task = if name == "north" {
                "check first path"
            } else {
                "check second path"
            };
            if shared {
                let (before, _) = scope.split_once(task).unwrap();
                assert!(
                    before.contains("preserve labels\ninclude Unicode"),
                    "{scope}"
                );
                assert_eq!(scope.matches("preserve labels").count(), 1);
            } else {
                assert!(scope.trim_start().starts_with(task));
            }
            assert_eq!(scope.matches("check ").count(), 1, "{scope}");
            let (_, team) = scope.split_once("[Team] ").unwrap();
            let names = if mode == Mode::Swarm {
                "Active: [north, south]. Idle: []."
            } else {
                "lead, north, south"
            };
            assert_eq!(team.lines().next(), Some(names), "{scope}");
        }
    }
    Ok(())
}

#[tokio::test]
async fn only_the_opening_batch_gets_a_confirmed_empty_workspace_hint() -> Result<()> {
    for (existing, access, expect) in [
        (None, Access::Write, true),
        (Some(".hidden"), Access::Write, false),
        (Some("existing.rs"), Access::Write, false),
        (None, Access::Read, false),
    ] {
        let root = tempfile::tempdir()?;
        if let Some(name) = existing {
            std::fs::write(root.path().join(name), "keep")?;
        }
        let mut a = agent(&root);
        a.access = access;
        a.model = respond(move |r| {
            let history = format!("{:?}", r.messages);
            if r.agent != "lead" {
                let Some(Message::User(assignment)) = r.messages.last() else {
                    panic!("expected a worker assignment")
                };
                let first = assignment.starts_with("first");
                assert_eq!(
                    assignment.contains("root was empty"),
                    expect && first,
                    "{assignment}"
                );
                if expect && first {
                    assert!(assignment.contains("write") && assignment.contains("read"));
                }
                assert!(!r.system.contains("root was empty"));
                return Ok(say(if first { "first done" } else { "second done" }));
            }
            Ok(if r.tools.len() == 1 && r.tools[0].name == "subagent" {
                call(
                    "subagent",
                    json!({"tasks":[{"name":"dev","task":"first check"}]}),
                )
            } else if !history.contains("Started dev.") {
                call("ls", json!({}))
            } else if history.contains("Report: second done") {
                say("done")
            } else if history.contains("Report: first done") && !history.contains("second check") {
                call(
                    "subagent",
                    json!({"tasks":[{"name":"dev","task":"second check"}]}),
                )
            } else {
                call("board", json!({"wait":1}))
            })
        });
        assert_eq!(
            a.run(&mut Session::default(), "check twice", Mode::Swarm)
                .await?,
            "done"
        );
        if let Some(name) = existing {
            assert_eq!(std::fs::read_to_string(root.path().join(name))?, "keep");
        }
    }
    Ok(())
}

#[tokio::test]
async fn reused_worker_keeps_earlier_project_instructions_and_receives_new_scope() -> Result<()> {
    check_reassignment(false).await?;
    check_reassignment(true).await
}

async fn check_reassignment(roster: bool) -> Result<()> {
    struct WithRoster(Arc<dyn Model>);
    #[async_trait::async_trait]
    impl Model for WithRoster {
        fn worker_roster_boundary(&self) -> bool {
            true
        }
        async fn complete(&self, request: Request<'_>) -> Result<Reply> {
            self.0.complete(request).await
        }
    }
    let root = tempfile::tempdir()?;
    std::fs::write(root.path().join("AGENTS.md"), "project guidance")?;
    let mut a = agent(&root);
    a.workers = 1;
    let first = OnceLock::new();
    a.model = respond(move |r| {
        let history = format!("{:?}", r.messages);
        if r.agent == "dev" {
            assert_eq!(history.matches("project guidance").count(), 1);
            assert_eq!(history.matches("initial scope only").count(), 1);
            assert!(r.system.contains("file locations") && r.system.contains("short excerpts"));
            let n = if roster { 3 } else { 1 };
            let wire = json!([prefix(&r), r.messages[..n]]);
            if roster {
                assert!(
                    matches!(&r.messages[1], Message::Assistant(m) if m.text == "[Team] Active: [dev]. Idle: [].")
                );
                assert!(matches!(&r.messages[2], Message::User(s) if s.contains("check first")));
            }
            if let Some(previous) = first.get() {
                assert_eq!(previous, &wire);
                assert!(
                    matches!(r.messages.last(), Some(Message::User(s)) if s.starts_with("check second")
                        && s.contains("Active: [dev]. Idle: [].")
                        && s.ends_with("Your worker name is dev."))
                );
                assert!(r.system.contains("latest assignment"));
                return Ok(say("second verified"));
            }
            first.set(wire).unwrap();
            return Ok(say("first verified"));
        }
        Ok(if r.tools.len() == 1 && r.tools[0].name == "subagent" {
            call(
                "subagent",
                json!({"shared":"initial scope only","tasks":[{"name":"dev","task":"check first"}]}),
            )
        } else if !history.contains("Started dev.") {
            call("ls", json!({}))
        } else if history.contains("Report: second verified") {
            say("done")
        } else if history.contains("Report: first verified") && !history.contains("check second") {
            call(
                "subagent",
                json!({"tasks":[{"name":"dev","task":"check second"}]}),
            )
        } else {
            call("board", json!({"wait":1}))
        })
    });
    if roster {
        a.model = Arc::new(WithRoster(a.model));
    }
    assert_eq!(
        a.run(&mut Session::default(), "review", Mode::Swarm)
            .await?,
        "done"
    );
    Ok(())
}

#[tokio::test]
async fn swarm_work_prefix_survives_full_team_and_idle_reports_without_overbooking() -> Result<()> {
    struct Team {
        prefix: OnceLock<Value>,
        release: tokio::sync::Notify,
    }
    #[async_trait::async_trait]
    impl Model for Team {
        async fn complete(&self, r: Request<'_>) -> Result<Reply> {
            if r.agent == "dev" {
                self.release.notified().await;
                return Ok(say("finished"));
            }
            assert_eq!(r.agent, "lead", "an over-capacity assignment ran");
            let history = format!("{:?}", r.messages);
            let launch = |name| {
                call(
                    "subagent",
                    json!({"tasks":[{"name":name,"task":"inspect"}]}),
                )
            };
            if r.tools.len() == 1 {
                return Ok(launch("dev"));
            }
            assert!(
                r.system.contains("latest slot count")
                    && r.system.contains("only the missing evidence")
            );
            let work = prefix(&r);
            assert_eq!(self.prefix.get_or_init(|| work.clone()), &work);
            let tool = r
                .tools
                .iter()
                .find(|t| t.name == "subagent")
                .expect("keep subagent at capacity");
            assert_eq!(tool.schema["properties"]["tasks"]["maxItems"], 1);
            Ok(if history.contains("Report: finished") {
                assert!(history.contains("Worker slots available: 1"));
                say("verified")
            } else if history.contains("worker limit 1") {
                self.release.notify_one();
                call("board", json!({"wait":1}))
            } else {
                assert!(history.contains("Worker slots available: 0"));
                launch("extra")
            })
        }
    }
    let root = tempfile::tempdir()?;
    let mut a = agent(&root);
    a.workers = 1;
    a.model = Arc::new(Team {
        prefix: OnceLock::new(),
        release: Default::default(),
    });
    assert_eq!(
        a.run(&mut Session::default(), "review", Mode::Swarm)
            .await?,
        "verified"
    );
    Ok(())
}

#[tokio::test]
async fn cancelling_a_followup_leaves_the_original_turn_unchanged() -> Result<()> {
    let dir = tempfile::tempdir()?;
    std::fs::write(dir.path().join("AGENTS.md"), "project guidance")?;
    let mut a = agent(&dir);
    let mut s = Session::default();
    a.model = respond(|_| Ok(say("done")));
    a.run(&mut s, "first", Mode::Chat).await?;
    let before = json!(s.messages);
    struct Hung(tokio::sync::Notify);
    #[async_trait::async_trait]
    impl Model for Hung {
        async fn complete(&self, r: Request<'_>) -> Result<Reply> {
            assert!(matches!(&r.messages[0], Message::User(s) if s.contains("project guidance")));
            self.0.notify_one();
            std::future::pending().await
        }
    }
    let hung = Arc::new(Hung(Default::default()));
    a.model = hung.clone();
    tokio::select! {
        _ = hung.0.notified() => (),
        _ = a.run(&mut s, "second", Mode::Chat) => panic!("unexpected completion"),
    }
    assert_eq!(json!(s.messages), before);
    Ok(())
}

#[tokio::test]
async fn read_guidance_distinguishes_line_and_byte_paging() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut a = agent(&root);
    a.model = respond(|r| {
        let read = r.tools.iter().find(|t| t.name == "read").unwrap();
        let fields = &read.schema["properties"];
        assert!(read.description.contains("targeted") && read.description.contains("path"));
        assert!(
            fields["offset"]["description"]
                .as_str()
                .unwrap()
                .contains("line")
        );
        assert!(
            fields["limit"]["description"]
                .as_str()
                .unwrap()
                .contains("lines")
        );
        let byte = fields["byte_offset"]["description"].as_str().unwrap();
        assert!(byte.contains("omit offset and limit"));
        Ok(say("done"))
    });
    a.run(&mut Session::default(), "inspect", Mode::Chat)
        .await?;
    Ok(())
}

#[tokio::test]
async fn waiting_requires_a_step_for_delegation_and_does_not_block_an_idle_lead() -> Result<()> {
    for steps in [1, 3] {
        let root = tempfile::tempdir()?;
        let mut a = agent(&root);
        a.max_steps = steps;
        a.model = respond(move |r| {
            let has = |name| r.tools.iter().any(|t| t.name == name);
            assert_eq!(has("wait_for_workers"), has("subagent"));
            if let Some(Message::Results(rs)) = r.messages.last() {
                assert!(rs[0].content.contains("No workers are running"));
                return Ok(say("done"));
            }
            Ok(if steps > 1 {
                call("wait_for_workers", json!({}))
            } else {
                say("done")
            })
        });
        assert_eq!(
            a.run(&mut Session::default(), "inspect", Mode::Chat)
                .await?,
            "done"
        );
    }
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn join_retires_long_rosters_only_in_the_final_model_input() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut a = agent(&root);
    a.workers = 20;
    a.max_steps = 16;
    struct Poller;
    #[async_trait::async_trait]
    impl Model for Poller {
        async fn complete(&self, r: Request<'_>) -> Result<Reply> {
            if r.agent != "lead" {
                tokio::time::sleep(std::time::Duration::from_secs(4000)).await;
                return Ok(say(&format!("verified by {}", r.agent)));
            }
            if r.messages.len() == 1 {
                let tasks = (0..20)
                    .map(|n| {
                        json!({
                            "name":format!("worker-{n}"),
                            "task":format!("review module {n}")
                        })
                    })
                    .collect::<Vec<_>>();
                return Ok(call("subagent", json!({"tasks":tasks})));
            }
            let active = r.tools.iter().any(|t| t.name == "board");
            let mut snapshots = 0;
            for m in r.messages {
                if let Message::Results(rs) = m {
                    for result in rs.iter().filter(|t| t.name == "board") {
                        assert_eq!(result.content.contains("Worker slots available"), active);
                        snapshots += 1;
                    }
                }
            }
            if active {
                return Ok(call("board", json!({"wait":120})));
            }
            assert!(snapshots >= 10);
            let text = format!("{:?}", r.messages);
            for n in 0..20 {
                assert!(text.contains(&format!("verified by worker-{n}")));
                assert!(text.contains(&format!("review module {n}")));
            }
            Ok(if r.tools.is_empty() {
                say("all reports received")
            } else {
                call("ls", json!({}))
            })
        }
    }
    a.model = Arc::new(Poller);
    let mut session = Session::default();
    let answer = a
        .run(&mut session, "review all modules", Mode::Swarm)
        .await?;
    assert_eq!(answer, "all reports received");
    let transcript = format!("{:?}", session.messages);
    assert!(transcript.matches("Worker slots available").count() >= 10);
    Ok(())
}
