use super::*;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

#[tokio::test]
async fn only_workers_without_shell_access_get_automatic_write_checks() -> Result<()> {
    for access in [Access::Write, Access::All] {
        let dir = tempfile::tempdir()?;
        let mut a = agent(&dir);
        a.access = access;
        a.workers = 1;
        a.model = respond(move |r| {
            let lead = r.agent == "lead";
            let file = if lead { "main" } else { "module" };
            let results = r
                .messages
                .iter()
                .filter_map(|m| match m {
                    Message::Results(rs) => rs.first(),
                    _ => None,
                })
                .collect::<Vec<_>>();
            if results.is_empty() {
                return Ok(call("write", json!({"path":file, "content":"original\n"})));
            }
            let confirmed = !lead && access == Access::Write;
            assert_eq!(results[0].content.contains("Read-back matched"), confirmed);
            if lead {
                if results.len() == 1 {
                    return Ok(call(
                        "subagent",
                        json!({"tasks":[{"name":"dev","task":"create module"}]}),
                    ));
                }
                return Ok(say("done"));
            }
            match results.len() {
                1 => Ok(call("write", json!({"path":file, "content":"original\n"}))),
                2 => {
                    assert!(results[1].content.starts_with("Unchanged"));
                    assert!(!results[1].content.contains("Read-back matched"));
                    Ok(call(
                        "edit",
                        json!({"path":file, "oldText":"original", "newText":"updated"}),
                    ))
                }
                _ => {
                    assert!(!results[2].error && !results[2].content.contains("Read-back matched"));
                    Ok(say("worker finished"))
                }
            }
        });
        a.run(&mut Session::default(), "add files", Mode::Chat)
            .await?;
        assert_eq!(std::fs::read(dir.path().join("module"))?, b"updated\n");
    }
    Ok(())
}

#[tokio::test]
async fn fresh_worker_reads_compact_only_matching_visible_content() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().to_owned();
    std::fs::write(
        root.join("AGENTS.md"),
        "project rules and constraints\n".repeat(50),
    )?;
    let mut a = agent(&dir);
    a.access = Access::Write;
    a.workers = 1;
    a.max_steps = 16;
    let steps = Arc::new(AtomicUsize::new(0));
    let n = steps.clone();
    a.model = respond(move |r| {
        if r.agent != "dev" {
            if r.messages
                .iter()
                .any(|m| matches!(m,Message::User(text) if text.contains("Report: done")))
                || r.tools.is_empty()
            {
                return Ok(say("done"));
            }
            if r.messages
                .iter()
                .any(|m| matches!(m,Message::Results(rs) if rs[0].name=="subagent"))
            {
                return Ok(call("board", json!({"wait":5})));
            }
            if r.tools.iter().any(|t| t.name == "subagent") {
                return Ok(call(
                    "subagent",
                    json!({"tasks":[{"name":"dev","task":"write and read back"}]}),
                ));
            }
            return Ok(call("ls", json!({})));
        }
        let body = "one line of source 🦀\n".repeat(120);
        let changed = body.replace("one line", "new line");
        let read = || call("read", json!({"path":"x"}));
        let last = || {
            r.messages
                .iter()
                .rev()
                .find_map(|m| match m {
                    Message::Results(rs) => rs.last(),
                    _ => None,
                })
                .unwrap()
        };
        Ok(match n.fetch_add(1, SeqCst) {
            0 => call("write", json!({"path":"x","content":body})),
            1 => {
                let result = last();
                assert_eq!(result.name, "write");
                assert!(
                    !result.error && result.content.contains("Read-back matched every byte"),
                    "{result:?}"
                );
                assert!(!result.content.contains("one line of source"));
                assert!(r.system.contains("Confirmed writes") && r.system.contains("unrun tests"));
                // A requested read still runs even after an exact comparison.
                read()
            }
            2 => {
                let result = last();
                assert!(
                    !result.error && result.content.len() < 180 && result.content.contains("write")
                );
                assert!(r.messages.iter().any(
                    |m| matches!(m,Message::Assistant(a) if a.calls[0].args["content"]==body)
                ));
                call("read", json!({"path":"x","byte_offset":0}))
            }
            3 => {
                assert_eq!(last().content, body);
                std::fs::write(root.join("x"), &changed)?;
                read()
            }
            4 => {
                assert_eq!(last().content, changed.trim_end());
                read()
            }
            5 => {
                assert!(last().content.contains("read") && last().content.len() < 180);
                std::fs::remove_file(root.join("x"))?;
                read()
            }
            6 => {
                assert!(last().error);
                call("read", json!({"path":"AGENTS.md"}))
            }
            7 => {
                assert!(last().content.contains("project reference") && last().content.len() < 180);
                std::fs::write(root.join("AGENTS.md"), "new project rules\n".repeat(100))?;
                call("read", json!({"path":"AGENTS.md"}))
            }
            8 => {
                assert_eq!(last().content, "new project rules\n".repeat(100).trim_end());
                say("done")
            }
            _ => unreachable!(),
        })
    });
    a.run(&mut Session::default(), "verify the module", Mode::Swarm)
        .await?;
    assert_eq!(steps.load(SeqCst), 9);
    Ok(())
}
