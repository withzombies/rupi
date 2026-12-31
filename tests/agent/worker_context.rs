use super::*;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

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
            1 => read(),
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
