//! Inspect the prompts and tool results that reach each model. A scripted
//! model checks the contract without assuming a particular provider obeys it.
use super::*;

#[tokio::test]
async fn lead_and_workers_keep_code_and_tests_in_the_active_project() -> Result<()> {
    let root = tempfile::tempdir()?;
    let reference = tempfile::tempdir()?;
    let mut a = agent(&root);
    a.workspace.grant_read(reference.path())?;
    let primary = format!("Workspace: {}", a.workspace.root().display());
    a.access = Access::All;
    a.workers = 1;
    a.max_steps = 3;
    a.model = respond(move |r| {
        // With two roots a project-relative path needs a clear base.
        assert!(r.system.contains(&primary) && r.system.contains("Extra read-only directory"));
        if r.tools.is_empty() {
            return Ok(say("done"));
        }
        if r.tools.len() == 1 && r.tools[0].name == "subagent" {
            assert!(r.system.contains("run checks") && !r.system.contains("cannot run commands"));
            return Ok(call(
                "subagent",
                json!({"tasks":[{"name":"backend","task":"implement and test"}]}),
            ));
        }
        let write = r.tools.iter().find(|t| t.name == "write").unwrap();
        let edit = r.tools.iter().find(|t| t.name == "edit").unwrap();
        assert!(edit.schema["properties"].get("supersedes").is_none());
        assert!(
            !write.description.contains("$TMPDIR")
                && write.description.contains("active project")
                && write.description.contains("test suite"),
            "{}",
            write.description
        );
        assert!(
            r.system.contains("project test suite")
                && r.system.contains("active project")
                && !r.system.contains("$TMPDIR"),
            "{}",
            r.system
        );
        assert!(
            r.system.contains("existing targets")
                && r.system.contains("nearby tests")
                && write.description.contains("after reading it completely"),
            "{}",
            r.system
        );
        if r.agent == "lead" {
            assert!(r.system.contains("write directly for new standalone files"));
            let started = batch_reports(r.messages);
            assert!(
                started.contains("independent work") && started.contains("dependency"),
                "{started}"
            );
        } else {
            assert!(
                r.system.contains("self-contained new file")
                    && r.system.contains("path and requirements")
                    && r.system.contains("call write first"),
                "{}",
                r.system
            );
            assert!(r.system.contains("assigned files"), "{}", r.system);
            assert!(r.system.contains("failing test first") && r.system.contains("changed files"));
            assert!(
                r.system.contains("focused checks") && r.system.contains("full suite"),
                "{}",
                r.system
            );
        }
        Ok(say("checked"))
    });
    a.run(&mut Session::default(), "fix the backend", Mode::Swarm)
        .await?;
    Ok(())
}

#[tokio::test]
async fn a_rejected_temporary_write_and_a_failed_edit_leave_the_first_change_pending() -> Result<()>
{
    let root = tempfile::tempdir()?;
    let mut a = agent(&root);
    a.access = Access::Write;
    a.model = respond(|r| {
        let results = r
            .messages
            .iter()
            .filter_map(|m| match m {
                Message::Results(items) => Some(&items[0]),
                _ => None,
            })
            .collect::<Vec<_>>();
        let reminders = r
            .messages
            .iter()
            .filter(|m| matches!(m, Message::User(s) if s.starts_with("[rupi progress check]")))
            .count();
        assert_eq!(reminders, usize::from(results.len() == 10));
        Ok(match results.len() {
            0..=3 | 6..=9 => call("ls", json!({})),
            4 => call(
                "write",
                json!({"path":"$TMPDIR/probe.cpp","content":"probe"}),
            ),
            5 => {
                assert!(results[4].error);
                assert!(results[4].content.contains("active project"));
                call(
                    "edit",
                    json!({"path":"missing.cpp","edits":[{"oldText":"a","newText":"b"}]}),
                )
            }
            10 => {
                assert!(results[5].error);
                call(
                    "write",
                    json!({"path":"tests/probe.cpp","content":"regression"}),
                )
            }
            _ => {
                assert!(!results[10].error && !results[10].content.contains("temporary"));
                say("checked")
            }
        })
    });
    a.run(
        &mut Session::default(),
        "investigate the missing file and save a regression",
        Mode::Chat,
    )
    .await?;
    assert_eq!(std::fs::read_dir(root.path())?.count(), 1);
    assert_eq!(
        std::fs::read_to_string(root.path().join("tests/probe.cpp"))?,
        "regression"
    );
    Ok(())
}

#[tokio::test]
async fn launch_gives_writers_an_example_and_respects_read_only_assignments() -> Result<()> {
    for (access, workers) in [
        (Access::Write, 2),
        (Access::Read, 2),
        (Access::Read, 7),
        (Access::Write, 6),
        (Access::Write, 15),
        (Access::Write, 1),
        (Access::Read, 1),
    ] {
        let root = tempfile::tempdir()?;
        let file = root.path().join("service.cpp");
        std::fs::write(&file, "before")?;
        let mut a = agent(&root);
        a.workers = workers;
        a.max_steps = 3;
        a.access = access;
        a.model = respond(move |r| {
            let writable = access == Access::Write;
            if r.agent != "lead" {
                assert!(r.system.contains("Workspace: "), "{}", r.system);
                assert_eq!(r.tools.iter().any(|t| t.name == "edit"), writable);
                assert_eq!(r.system.contains("call write first"), writable);
                if writable {
                    let role = r.system.lines().next().unwrap();
                    assert!(
                        role.contains("latest assignment") && role.contains("review-only"),
                        "{role}"
                    );
                }
                return Ok(say("checked"));
            }
            if r.tools.is_empty() {
                return Ok(say("done"));
            }
            if r.tools.iter().any(|t| t.name == "read") {
                assert!(r.system.contains("Workspace: "), "{}", r.system);
                if workers == 1 {
                    assert!(
                        r.system.contains("one worker")
                            && !r.system.contains("as many as possible")
                    );
                } else {
                    assert!(r.system.contains(&format!("You have {workers} workers.")));
                    assert!(r.system.contains("as many as possible"));
                }
                return Ok(call("read", json!({"path":"service.cpp"})));
            }
            assert_eq!(r.tools[0].name, "subagent");
            // A copied, truncated checkout path made a full launch point
            // outside the project. Keep assignment paths portable.
            assert!(!r.system.contains("Workspace: "), "{}", r.system);
            let Some(Message::User(launch)) = r.messages.last() else {
                panic!("expected a launch instruction after inspection")
            };
            assert!(launch.contains("subagent"), "{launch}");
            assert!(
                launch.contains("project-relative") && launch.contains("brief"),
                "{launch}"
            );
            assert!(
                launch.contains("review") && launch.contains("reserved"),
                "{launch}"
            );
            if workers == 1 {
                assert!(
                    launch.contains("one worker")
                        && !launch.contains("separate owner")
                        && !launch.contains("as many as possible"),
                    "{launch}"
                );
            } else {
                let tasks = &r.tools[0].schema["properties"]["tasks"];
                assert!(
                    launch.contains("shared") && launch.contains("once"),
                    "{launch}"
                );
                assert_eq!(tasks["minItems"], 1);
                assert_eq!(tasks["maxItems"], workers);
                assert!(
                    r.system.contains(&format!("up to {workers} workers"))
                        && r.system.contains("one batch")
                        && launch.contains(&format!("up to {workers} workers"))
                        && launch.contains("one call")
                        && launch.contains("smaller user limit")
                        && !launch.contains("exactly")
                        && !launch.contains("at least two"),
                    "{launch}"
                );
            }
            if writable {
                assert!(r.system.contains("cannot run commands"), "{}", r.system);
                assert!(
                    launch.contains("build")
                        && launch.contains("implement")
                        && launch.contains("review-only"),
                    "{launch}"
                );
            } else {
                assert!(
                    launch.contains("findings") && !launch.contains("implement"),
                    "{launch}"
                );
            }
            let fields = &r.tools[0].schema["properties"]["tasks"]["items"]["properties"];
            let name = fields["name"]["description"].as_str().unwrap();
            assert!(
                name.contains("logic")
                    && name.contains("coverage")
                    && name.contains("lead, review, you and all"),
                "{name}"
            );
            assert_eq!(fields["name"]["maxLength"], 48);
            assert_eq!(fields["task"]["minLength"], 1);
            assert!(
                name.contains("same file") && name.contains("idle") && name.contains("reuse"),
                "{name}"
            );
            assert!(r.tools[0].description.contains("Group related cases"));
            let task = &fields["task"];
            let hint = task["description"].as_str().unwrap_or_default();
            assert!(
                hint.contains("constraints")
                    && hint.contains("check")
                    && hint.contains("project-relative"),
                "{task}"
            );
            if writable {
                let first = r.system.lines().next().unwrap();
                assert!(
                    first.contains("implementation") && first.contains("review-only"),
                    "{first}"
                );
                if workers > 1 {
                    assert!(
                        r.system.contains("example") && r.system.contains("failing test"),
                        "{}",
                        r.system
                    );
                }
                assert!(hint.contains("files"), "{hint}");
            } else {
                assert!(r.system.contains("read-only") && !r.system.contains("failing test"));
                assert!(
                    !hint.contains("implement") && !hint.contains("edit"),
                    "{hint}"
                );
            }
            let tasks = [
                json!({"name":"api","task":"check behavior"}),
                json!({"name":"tests","task":"check coverage"}),
            ];
            Ok(call(
                "subagent",
                json!({"tasks":&tasks[..workers.min(tasks.len())]}),
            ))
        });
        a.run(
            &mut Session::default(),
            "review only",
            Mode::PersistentSwarm,
        )
        .await?;
        assert_eq!(std::fs::read_dir(root.path())?.count(), 1);
        assert_eq!(std::fs::read_to_string(file)?, "before");
    }
    Ok(())
}

#[tokio::test]
async fn mixed_shell_git_and_file_checks_trigger_one_actionable_reminder_before_an_edit()
-> Result<()> {
    let root = tempfile::tempdir()?;
    git2::Repository::init(root.path())?;
    std::fs::write(root.path().join("target.txt"), "old")?;
    let mut a = agent(&root);
    a.access = Access::All;
    a.model = respond(|r| {
        let steps = r
            .messages
            .iter()
            .filter(|m| matches!(m, Message::Results(_)))
            .count();
        if let Some(Message::Results(items)) = r
            .messages
            .iter()
            .rev()
            .find(|m| matches!(m, Message::Results(_)))
        {
            assert!(items.iter().all(|r| !r.error), "{items:?}");
        }
        let reminders: Vec<_> = r
            .messages
            .iter()
            .filter_map(|m| match m {
                Message::User(text) if text.starts_with("[rupi progress check]") => Some(text),
                _ => None,
            })
            .collect();
        assert_eq!(reminders.len(), usize::from(steps == 3), "step {steps}");
        if let Some(hint) = reminders.first() {
            assert!(
                hint.contains("failing test") && hint.contains("review-only"),
                "{hint}"
            );
        }
        Ok(match steps {
            0 => calls([
                ("git_status", json!({})),
                ("git_diff", json!({})),
                ("ls", json!({})),
            ]),
            1 => calls([
                ("bash", json!({"command":"pwd"})),
                ("update_plan", json!({"plan":[]})),
                ("read", json!({"path":"target.txt"})),
            ]),
            2 => calls([
                ("find", json!({"pattern":"*.txt"})),
                ("grep", json!({"pattern":"old"})),
                ("git_diff", json!({})),
            ]),
            3 => call(
                "edit",
                json!({"path":"target.txt","edits":[{"oldText":"old","newText":"new"}]}),
            ),
            _ => say("changed"),
        })
    });
    let mut session = Session::default();
    a.run(&mut session, "change target", Mode::Chat).await?;
    assert!(
        !session
            .messages
            .iter()
            .any(|m| matches!(m, Message::User(s) if s.starts_with("[rupi progress check]")))
    );
    assert_eq!(
        std::fs::read_to_string(root.path().join("target.txt"))?,
        "new"
    );
    Ok(())
}

#[tokio::test]
async fn worker_progress_prefix_survives_retry_and_reassignment() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut a = agent(&root);
    a.access = Access::Write;
    a.workers = 1;
    const READS: usize = 10;
    // Both assignments, one retry, an edit and two reports.
    a.max_steps = READS + 4;
    let previous = std::sync::Mutex::new(Vec::new());
    a.model = respond(move |r| {
        if r.agent == "parser-review" {
            let mut prior = previous.lock().unwrap();
            assert_eq!(json!(r.messages[..prior.len()]), json!(*prior));
            *prior = r.messages.to_vec();
            let instruction = |prefix: &str| {
                r.messages
                    .iter()
                    .any(|m| matches!(m, Message::User(s) if s.starts_with(prefix)))
            };
            let checked = r
                .messages
                .iter()
                .filter(|m| matches!(m, Message::Results(_)))
                .count();
            let hints = r
                .messages
                .iter()
                .filter(|m| matches!(m, Message::User(s) if s.starts_with("[rupi progress check]")))
                .count();
            assert_eq!(hints, usize::from(checked >= 8));
            assert_eq!(instruction("[rupi] No tools remain"), r.tools.is_empty());
            if instruction("Apply the fix") {
                return Ok(if checked == READS {
                    call("write", json!({"path":"parser","content":"fixed"}))
                } else {
                    say("change complete")
                });
            }
            if checked == 8 && !instruction("[rupi] Your response was empty") {
                return Ok(Reply::default());
            }
            return Ok(if checked < READS {
                call("ls", json!({}))
            } else {
                say("gap identified")
            });
        }
        let history = format!("{:?}", r.messages);
        assert!(!history.contains("[rupi progress check]"));
        let assign = |task| {
            call(
                "subagent",
                json!({"tasks":[{"name":"parser-review", "task":task}]}),
            )
        };
        if r.tools.len() == 1 && r.tools[0].name == "subagent" {
            return Ok(assign("Review only"));
        }
        if history.contains("Report: change complete") {
            return Ok(say("finished"));
        }
        if history.contains("Report: gap identified") && !history.contains("Apply the fix") {
            return Ok(assign("Apply the fix in parser"));
        }
        Ok(call("board", json!({"wait":5})))
    });
    let mut session = Session::default();
    a.run(&mut session, "review then fix", Mode::Swarm).await?;
    assert!(
        !json!(session.messages)
            .to_string()
            .contains("[rupi progress check]")
    );
    assert_eq!(
        std::fs::read_to_string(root.path().join("parser"))?,
        "fixed"
    );
    Ok(())
}

#[tokio::test]
async fn a_waiting_lead_uses_worker_findings_once_until_anyone_changes_the_project() -> Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    for (access, path, expected) in [
        (Access::Read, None, 0),
        (Access::Write, None, 1),
        (Access::Write, Some("$TMPDIR/probe"), 1),
        (Access::Write, Some("tests/regression"), 0),
    ] {
        let root = tempfile::tempdir()?;
        let mut a = agent(&root);
        a.access = access;
        a.workers = 1;
        a.max_steps = 12;
        let reminders = Arc::new(AtomicUsize::new(0));
        let seen = reminders.clone();
        a.model = respond(move |r| {
            if r.agent == "audit" {
                if let Some(path) = path
                    && r.messages.len() == 1
                {
                    return Ok(call("write", json!({"path":path,"content":"checked"})));
                }
                return Ok(say("inspection complete"));
            }
            if r.tools.len() == 1 && r.tools[0].name == "subagent" {
                return Ok(call(
                    "subagent",
                    json!({"tasks":[{"name":"audit","task":"check the behavior"}]}),
                ));
            }
            let reported = format!("{:?}", r.messages).contains("Report: inspection complete");
            for message in r.messages {
                if let Message::User(hint) = message
                    && hint.starts_with("[rupi progress check]")
                {
                    assert!(
                        reported && hint.contains("owner") && hint.contains("review-only"),
                        "{hint}"
                    );
                    seen.fetch_add(1, Ordering::Relaxed);
                }
            }
            if !reported {
                return Ok(call("board", json!({"wait":5})));
            }
            if !r
                .messages
                .iter()
                .any(|m| matches!(m, Message::Results(rs) if rs[0].name == "ls"))
            {
                if path == Some("tests/regression") {
                    // Even a full round of verification should stay quiet after a worker edit.
                    return Ok(calls::<8>(std::array::from_fn(|_| ("ls", json!({})))));
                }
                return Ok(call("ls", json!({})));
            }
            Ok(call(
                "finish_persistent",
                json!({
                    "status":"user_limit", "limit":"stop after checking the report",
                    "summary":"Checked the report.", "evidence":"Reviewed workspace files."
                }),
            ))
        });
        a.run(
            &mut Session::default(),
            "inspect and stop after checking the report",
            Mode::PersistentSwarm,
        )
        .await?;
        assert_eq!(
            reminders.load(Ordering::Relaxed),
            expected,
            "{access:?}, {path:?}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn repeated_reviews_prompt_the_persistent_lead_again_after_a_file_change() -> Result<()> {
    use std::sync::Mutex;

    #[derive(Default)]
    struct Notices(Mutex<Vec<String>>);
    impl Observer for Notices {
        fn event(&self, who: &str, event: Event<'_>) {
            if let Event::Next(note) = event
                && note.contains("worker assignments")
            {
                assert_eq!(who, "lead");
                self.0.lock().unwrap().push(note.into());
            }
        }
    }
    for (mode, access, change, expected) in [
        (Mode::PersistentSwarm, Access::Write, None, vec![2, 4]),
        (Mode::PersistentSwarm, Access::Write, Some(1), vec![4]),
        (Mode::PersistentSwarm, Access::Write, Some(3), vec![2]),
        (Mode::PersistentSwarm, Access::Read, None, vec![]),
        (Mode::Swarm, Access::Write, None, vec![]),
    ] {
        let root = tempfile::tempdir()?;
        let mut a = agent(&root);
        a.access = access;
        a.workers = 1;
        a.max_steps = 24;
        let notices = Arc::new(Notices::default());
        a.observer = notices.clone();
        let seen = Arc::new(Mutex::new(vec![]));
        let hints = seen.clone();
        a.model = respond(move |r| {
            let history = format!("{:?}", r.messages);
            let done = history.matches("Report: checked").count();
            for m in r.messages {
                if let Message::User(s) = m
                    && s.starts_with("[rupi swarm check]")
                {
                    assert_eq!(r.agent, "lead");
                    let completed = done - change.filter(|&round| round < done).unwrap_or(0);
                    assert!(
                        s.contains(&format!("{completed} worker assignments")),
                        "{s}"
                    );
                    assert!(
                        s.contains("regression") && s.contains("review-only") && s.contains("Bash"),
                        "{s}"
                    );
                    hints.lock().unwrap().push(done);
                }
            }
            if r.agent == "audit" {
                // Keep the same name across short assignments. Neither a failed
                // write nor repeating identical content counts as a fresh edit.
                let round = r
                    .messages
                    .iter()
                    .filter(|m| matches!(m, Message::User(s) if s.starts_with("Check round")))
                    .count();
                if access == Access::Write
                    && matches!(r.messages.last(), Some(Message::User(s)) if s.starts_with("Check round"))
                {
                    let path = if change.is_some_and(|first| first <= round) {
                        "test"
                    } else {
                        "$TMPDIR/probe"
                    };
                    return Ok(call("write", json!({"path":path,"content":"checked"})));
                }
                return Ok(say("checked"));
            }
            let launched = history.matches("Started audit.").count();
            if done < launched {
                return Ok(call("board", json!({"wait":5})));
            }
            if done < 5 {
                return Ok(call(
                    "subagent",
                    json!({"tasks":[{
                        "name":"audit", "task":format!("Check round {}", done+1)
                    }]}),
                ));
            }
            if mode == Mode::Swarm {
                return Ok(say("done"));
            }
            Ok(call(
                "finish_persistent",
                json!({
                    "status":"user_limit", "limit":"stop after five assignments",
                    "summary":"done", "evidence":"five reports"
                }),
            ))
        });
        let mut session = Session::default();
        a.run(
            &mut session,
            "improve tests and stop after five assignments",
            mode,
        )
        .await?;
        assert_eq!(
            *seen.lock().unwrap(),
            expected,
            "{mode:?}, {access:?}, {change:?}"
        );
        assert_eq!(notices.0.lock().unwrap().len(), expected.len());
        assert!(!format!("{:?}", session.messages).contains("[rupi swarm check]"));
    }
    Ok(())
}

#[tokio::test]
async fn a_busy_swarm_checks_repeated_assignments_after_fresh_steering() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut a = agent(&root);
    a.access = Access::Write;
    a.workers = 2;
    a.max_steps = 24;
    let inbox = LeadInbox::default();
    let input = inbox.sender();
    a.model = respond(move |r| {
        let history = format!("{:?}", r.messages);
        let wait = || call("board", json!({"wait":5}));
        match r.agent {
            "long" if !history.contains("wrap up") => return Ok(wait()),
            "long" => return Ok(say("verified")),
            "c" => input.send("prioritize tests")?,
            _ => (),
        }
        if r.agent != "lead" {
            return Ok(say("checked"));
        }
        if r.messages.len() == 1 {
            return Ok(call(
                "subagent",
                json!({"tasks":[
                    {"name":"long","task":"wait for integration"},
                    {"name":"a","task":"check"}
                ]}),
            ));
        }
        let reports = history.matches("Report: checked").count();
        if matches!(r.messages.last(), Some(Message::User(s)) if s == "prioritize tests") {
            assert!(!history.contains("[rupi swarm check]"));
            return Ok(call("ls", json!({})));
        }
        if history.contains("Report: verified") {
            return Ok(call(
                "finish_persistent",
                json!({
                    "status":"user_limit", "limit":"stop after integration",
                    "summary":"done", "evidence":"verified"
                }),
            ));
        }
        if reports == 3 && !history.contains("wrap up") {
            assert!(history.contains("prioritize tests"));
            assert!(
                r.messages
                    .iter()
                    .any(|m| matches!(m, Message::Results(rs) if rs[0].name == "ls"))
            );
            assert!(history.contains("[rupi swarm check] 3 worker assignments"));
            return Ok(call("post", json!({"to":"long", "message":"wrap up"})));
        }
        assert!(!history.contains("[rupi swarm check]"));
        if reports == 3 || reports < history.matches("Started ").count() {
            return Ok(wait());
        }
        let name = if reports == 1 { "b" } else { "c" };
        Ok(call(
            "subagent",
            json!({"tasks":[{"name":name,"task":"check"}]}),
        ))
    });
    let result = a
        .run_with_inbox(
            &mut Session::default(),
            "stop after integration",
            vec![],
            Mode::PersistentSwarm,
            std::future::ready(vec![]),
            inbox,
        )
        .await?;
    assert!(result.starts_with("done"));
    Ok(())
}

#[tokio::test]
async fn verification_after_a_successful_change_does_not_ask_for_more_edits() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut a = agent(&root);
    a.access = Access::Write;
    a.model = respond(|r| {
        assert!(
            !r.messages
                .iter()
                .any(|m| matches!(m, Message::User(s) if s.starts_with("[rupi progress check]")))
        );
        Ok(
            match r
                .messages
                .iter()
                .filter(|m| matches!(m, Message::Results(_)))
                .count()
            {
                0 => call("write", json!({"path":"example","content":"ready"})),
                1..=8 => call("read", json!({"path":"example"})),
                _ => say("verified"),
            },
        )
    });
    a.run(&mut Session::default(), "write and verify", Mode::Chat)
        .await?;
    Ok(())
}

#[tokio::test]
async fn read_only_persistence_requests_evidence_without_suggesting_code_changes() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut a = agent(&root);
    a.access = Access::Read;
    a.max_steps = 3;
    a.model = respond(|r| {
        if r.tools.is_empty() {
            return Ok(say("done"));
        }
        assert!(r.system.contains("Read-only"));
        assert!(
            !r.system.contains("implement") && !r.system.contains("failing test"),
            "{}",
            r.system
        );
        if r.messages.len() == 1 {
            return Ok(say("checked the first case"));
        }
        let Some(Message::User(next)) = r.messages.last() else {
            panic!()
        };
        assert!(
            next.contains("evidence") && !next.contains("failing test"),
            "{next}"
        );
        Ok(call("ls", json!({})))
    });
    a.run(&mut Session::default(), "review only", Mode::Persistent)
        .await?;
    Ok(())
}
