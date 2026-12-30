//! Inspect the prompts and tool results that reach each model. A scripted
//! model checks the contract without assuming a particular provider obeys it.
use super::*;

#[tokio::test]
async fn keep_regression_tests_in_the_project_and_scratch_probes_temporary() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut a = agent(&root);
    a.access = Access::All;
    a.workers = 1;
    a.max_steps = 3;
    a.model = respond(|r| {
        if r.tools.is_empty() {
            return Ok(say("done"));
        }
        if r.tools.len() == 1 && r.tools[0].name == "subagent" {
            return Ok(call(
                "subagent",
                json!({"tasks":[{"name":"backend","task":"implement and test"}]}),
            ));
        }
        let write = r.tools.iter().find(|t| t.name == "write").unwrap();
        assert!(
            write.description.contains("$TMPDIR")
                && write.description.contains("disposable")
                && write.description.contains("project"),
            "{}",
            write.description
        );
        assert!(
            r.system.contains("project test suite") && r.system.contains("probes"),
            "{}",
            r.system
        );
        if r.agent == "lead" {
            let started = batch_reports(r.messages);
            assert!(
                started.contains("independent work") && started.contains("dependency"),
                "{started}"
            );
        } else {
            assert!(r.system.contains("assigned files"), "{}", r.system);
        }
        Ok(say("checked"))
    });
    a.run(&mut Session::default(), "fix the backend", Mode::Swarm)
        .await?;
    Ok(())
}

#[tokio::test]
async fn a_probe_and_a_failed_edit_leave_the_first_project_change_pending() -> Result<()> {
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
        assert_eq!(reminders, usize::from(results.len() >= 10));
        Ok(match results.len() {
            0..=3 | 6..=9 => call("ls", json!({})),
            4 => call(
                "write",
                json!({"path":"$TMPDIR/probe.cpp","content":"probe"}),
            ),
            5 => {
                assert!(!results[4].error);
                call(
                    "edit",
                    json!({"path":"missing.cpp","edits":[{"oldText":"a","newText":"b"}]}),
                )
            }
            _ => {
                assert!(results[5].error);
                say("checked")
            }
        })
    });
    a.run(
        &mut Session::default(),
        "investigate the missing file",
        Mode::Chat,
    )
    .await?;
    assert_eq!(std::fs::read_dir(root.path())?.count(), 0);
    Ok(())
}

#[tokio::test]
async fn launch_gives_writers_an_example_and_respects_read_only_assignments() -> Result<()> {
    for access in [Access::Write, Access::Read] {
        let root = tempfile::tempdir()?;
        let mut a = agent(&root);
        a.workers = 2;
        a.max_steps = 2;
        a.access = access;
        a.model = respond(move |r| {
            let writable = access == Access::Write;
            if r.agent != "lead" {
                assert_eq!(r.tools.iter().any(|t| t.name == "edit"), writable);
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
            assert_eq!(r.tools[0].name, "subagent");
            let task = &r.tools[0].schema["properties"]["tasks"]["items"]["properties"]["task"];
            let hint = task["description"].as_str().unwrap_or_default();
            assert!(
                hint.contains("constraints") && hint.contains("check"),
                "{task}"
            );
            if writable {
                let first = r.system.lines().next().unwrap();
                assert!(
                    first.contains("implementation") && first.contains("review-only"),
                    "{first}"
                );
                assert!(
                    r.system.contains("Example") && r.system.contains("failing test"),
                    "{}",
                    r.system
                );
                assert!(hint.contains("files"), "{hint}");
            } else {
                assert!(r.system.contains("read-only") && !r.system.contains("failing test"));
                assert!(
                    !hint.contains("implement") && !hint.contains("edit"),
                    "{hint}"
                );
            }
            Ok(call(
                "subagent",
                json!({"tasks":[
                    {"name":"api","task":"check behavior"},
                    {"name":"tests","task":"check coverage"}
                ]}),
            ))
        });
        a.run(
            &mut Session::default(),
            "review only",
            Mode::PersistentSwarm,
        )
        .await?;
        assert_eq!(std::fs::read_dir(root.path())?.count(), 0);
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
        assert_eq!(reminders.len(), usize::from(steps >= 3), "step {steps}");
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
    a.run(&mut Session::default(), "change target", Mode::Chat)
        .await?;
    assert_eq!(
        std::fs::read_to_string(root.path().join("target.txt"))?,
        "new"
    );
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
