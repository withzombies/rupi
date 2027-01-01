//! Run the real terminal event loop against the same loopback provider as
//! print mode. Synchronize on rendered text, never on arbitrary sleeps.
use super::*;
use anyhow::{Context, Result, ensure};
use nix::{
    poll::{PollFd, PollFlags, poll},
    pty::{Winsize, openpty},
};
use std::{
    fs::File,
    io::{Read, Write},
    os::fd::AsFd,
    path::Path,
    time::{Duration, Instant},
};

use tokio::process::{Child, Command};

struct Terminal {
    child: Child,
    input: File,
    pending: Vec<u8>,
}

impl Terminal {
    fn launch(root: &Path, url: &str, args: &[&str]) -> Result<Self> {
        Self::start(root, url, args, false)
    }

    fn start(root: &Path, url: &str, args: &[&str], stream: bool) -> Result<Self> {
        let pair = openpty(
            &Winsize {
                ws_row: 30,
                ws_col: 92,
                ws_xpixel: 0,
                ws_ypixel: 0,
            },
            None,
        )?;
        // Cloned descriptors are close-on-exec. The child should have just
        // the slave on its standard streams, with no inherited master.
        let input = File::from(pair.master.try_clone()?);
        let slave = File::from(pair.slave.try_clone()?);
        drop(pair);
        let child = Command::new(env!("CARGO_BIN_EXE_rupi"))
            .kill_on_drop(true)
            .current_dir(root)
            .env("HOME", root)
            .env("TERM", "xterm-256color")
            .args(["--base-url", url])
            .args((!stream).then_some("--no-stream"))
            .args(args)
            .stdin(slave.try_clone()?)
            .stdout(slave.try_clone()?)
            .stderr(slave)
            .spawn()?;
        Ok(Self {
            child,
            input,
            pending: vec![],
        })
    }

    fn expect(&mut self, label: &str) -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            if let Some(pos) = self
                .pending
                .windows(label.len())
                .position(|s| s == label.as_bytes())
            {
                self.pending.drain(..pos + label.len());
                return Ok(());
            }
            let left = deadline.saturating_duration_since(Instant::now());
            ensure!(
                !left.is_zero(),
                "waiting for {label:?}, got {:?}",
                String::from_utf8_lossy(&self.pending)
            );
            // Another child can exit while this test waits. Retry interrupted
            // I/O against the original deadline, without resending any keys.
            let mut fds = [PollFd::new(self.input.as_fd(), PollFlags::POLLIN)];
            match poll(&mut fds, left.as_millis().max(1) as u16) {
                Ok(0) | Err(nix::errno::Errno::EINTR) => continue,
                ready => ready?,
            };
            let mut buf = [0; 8192];
            let n = match self.input.read(&mut buf) {
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                result => result.context("terminal closed")?,
            };
            ensure!(
                n > 0,
                "unexpected EOF waiting for {label}: {:?}",
                String::from_utf8_lossy(&self.pending)
            );
            self.pending.extend_from_slice(&buf[..n]);
            // Ratatui queries the cursor when switching to an alternate screen.
            if self.pending.ends_with(b"\x1b[6n") {
                self.send("\x1b[2;1R")?;
                self.pending.truncate(self.pending.len() - 4);
            }
        }
    }

    async fn quit(mut self) -> Result<()> {
        self.expect("! shell")?;
        self.exit().await
    }

    async fn exit(mut self) -> Result<()> {
        self.send("\x04")?;
        let status = tokio::time::timeout(Duration::from_secs(5), self.child.wait()).await??;
        ensure!(status.success(), "interactive run returned {status}");
        Ok(())
    }

    fn send(&mut self, keys: &str) -> Result<()> {
        self.input.write_all(keys.as_bytes())?;
        Ok(())
    }
}

#[tokio::test]
async fn live_file_preview_precedes_execution_and_completed_edits_reach_scrollback() -> Result<()> {
    use tokio::{io::AsyncWriteExt, net::TcpListener, time::timeout};
    let root = tempfile::tempdir()?;
    let file = root.path().join("value.rs");
    let server = TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}/v1", server.local_addr()?);
    let mut terminal = Terminal::start(
        root.path(),
        &base,
        &["--no-log", "--access", "auto", "update value"],
        true,
    )?;
    let request = || async {
        let (mut conn, _) = timeout(Duration::from_secs(8), server.accept())
            .await
            .unwrap()
            .unwrap();
        let (_, body) = fixture::read_request(&mut conn).await;
        (conn, body)
    };
    let (mut catalog, _) = request().await;
    let models = r#"{"data":[{"id":"mock"}]}"#;
    fixture::send_headers(&mut catalog, 200, models).await;
    catalog.write_all(models.as_bytes()).await?;

    let (mut write, body) = request().await;
    assert_eq!(body["stream"], true);
    // Pause mid-escape. The completed lines should already be visible.
    let start = sse(vec![
        json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"w",
            "function":{"name":"write","arguments":r#"{"path":"value.rs","content":"let n = 3;\"#}
        }]}}]}),
    ]);
    let end = sse(vec![json!({"choices":[{"delta":{"tool_calls":[{"index":0,
        "function":{"arguments":r#"n"}"#}
    }]},"finish_reason":"tool_calls"}]})])
        + "data: [DONE]\n\n";
    fixture::send_headers(&mut write, 200, &(start.clone() + &end)).await;
    write.write_all(start.as_bytes()).await?;
    terminal.expect("+ let n = 3;")?;
    assert!(!file.exists());
    write.write_all(end.as_bytes()).await?;
    terminal.expect("· 1 line")?;
    terminal.expect("+ let n = 3;")?;

    let (mut edit, _) = request().await;
    assert_eq!(std::fs::read_to_string(&file)?, "let n = 3;\n");
    let change = reply(
        json!({"tool_calls":[{"id":"e","function":{"name":"edit","arguments":{
            "path":"value.rs","oldText":"let n = 3;","newText":"let n = 4;"
        }}}]}),
    );
    fixture::send_headers(&mut edit, 200, &change).await;
    edit.write_all(change.as_bytes()).await?;
    terminal.expect("− let n = 3;")?;
    terminal.expect("+ let n = 4;")?;
    let (mut finish, _) = request().await;
    assert_eq!(std::fs::read_to_string(&file)?, "let n = 4;\n");
    let done = reply(json!({"content":"Finished both changes."}));
    fixture::send_headers(&mut finish, 200, &done).await;
    finish.write_all(done.as_bytes()).await?;
    terminal.expect("Finished both changes.")?;
    terminal.quit().await
}

fn can_write(body: &serde_json::Value) -> bool {
    body["tools"]
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t["function"]["name"] == "write")
}

fn assert_approval(body: &serde_json::Value, proposal: &str) {
    assert!(can_write(body));
    let messages = body["messages"].as_array().unwrap();
    assert_eq!(messages[messages.len() - 2]["content"], proposal);
    assert!(
        messages.last().unwrap()["content"]
            .as_str()
            .unwrap()
            .starts_with("Implement")
    );
}

#[tokio::test]
async fn persistent_progress_is_visible_and_steering_wakes_the_same_lead() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (base, provider) = server(vec![
        json!({"data":[{"id":"mock"}]}).to_string(),
        reply(json!({"content":"First check done."})),
        reply(
            json!({"tool_calls":[{"id":"rest","function":{"name":"sleep",
                "arguments":{"duration_ms":3_600_000,"next":"Inspect build results"}
            }}]}),
        ),
        reply(
            json!({"tool_calls":[{"id":"end","function":{"name":"finish_persistent",
                "arguments":{"status":"user_limit","limit":"stop here","summary":"Stopped after the check.","evidence":"Report verified"}
            }}]}),
        ),
    ]);
    let mut terminal = Terminal::launch(
        root.path(),
        &base,
        &["--no-log", "--persistent", "watch the build"],
    )?;
    terminal.expect("First check done.")?;
    terminal.expect("Checking for more work")?;
    terminal.expect("resting")?;
    terminal.send("stop here\r")?;
    terminal.expect("Stopped after the check.")?;
    terminal.quit().await?;
    let requests = provider.join().unwrap();
    assert_eq!(requests.len(), 4);
    let messages = requests[3].1["messages"].as_array().unwrap();
    assert!(messages.iter().any(|m| m["content"] == "First check done."));
    assert_eq!(messages.last().unwrap()["content"], "stop here");
    Ok(())
}

#[tokio::test]
async fn stopping_a_resting_lead_keeps_the_edit_and_recovers_context_for_chat() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (base, provider) = server(vec![
        json!({"data":[{"id":"mock"}]}).to_string(),
        reply(
            json!({"tool_calls":[{"id":"edit","function":{"name":"write",
                "arguments":{"path":"progress.txt","content":"ready"}
            }}]}),
        ),
        reply(
            json!({"tool_calls":[{"id":"wait","function":{"name":"sleep",
                "arguments":{"duration_ms":3_600_000,"next":"Check deployment"}
            }}]}),
        ),
        reply(json!({"content":"Recovered the last action."})),
    ]);
    let mut term = Terminal::launch(
        root.path(),
        &base,
        &[
            "--session-dir",
            "logs",
            "--access",
            "auto",
            "--persistent",
            "write a progress update",
        ],
    )?;
    term.expect("resting")?;
    term.send("/stop\r")?;
    term.expect("completed edits remain")?;
    term.expect("! shell")?;
    assert_eq!(
        std::fs::read_to_string(root.path().join("progress.txt"))?,
        "ready"
    );
    term.send("/chat what was done?\r")?;
    term.expect("Recovered the last action.")?;
    term.quit().await?;
    let requests = provider.join().unwrap();
    assert_eq!(requests.len(), 4);
    let messages = requests[3].1["messages"].as_array().unwrap();
    assert!(messages.iter().any(|m| {
        m["role"] == "assistant"
            && m["content"]
                .as_str()
                .is_some_and(|s| s.contains("interrupted") && s.contains("progress.txt"))
    }));
    assert!(messages.iter().all(|m| m["role"] != "tool"));
    Ok(())
}

#[tokio::test]
async fn up_repeats_a_one_shot_goal_instead_of_starting_a_chat() -> Result<()> {
    let root = tempfile::tempdir()?;
    let finish = |summary| {
        reply(json!({"tool_calls":[{"id":"g","function":{
            "name":"finish_goal",
            "arguments":{"status":"answered","summary":summary,"evidence":"from the conversation"}
        }}]}))
    };
    let (base, provider) = server(vec![
        json!({"data":[{"id":"mock"}]}).to_string(),
        finish("first goal finished"),
        finish("second goal finished"),
    ]);
    let mut terminal = Terminal::launch(root.path(), &base, &["--no-log", "/goal check it"])?;
    terminal.expect("first goal finished")?;
    terminal.send("\x1b[A")?;
    terminal.expect("/goal check it")?;
    terminal.send("\r")?;
    terminal.expect("second goal finished")?;
    terminal.quit().await?;
    let requests = provider.join().unwrap();
    for (_, body) in &requests[1..] {
        assert!(
            body["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|tool| tool["function"]["name"] == "finish_goal")
        );
        assert_eq!(
            body["messages"].as_array().unwrap().last().unwrap()["content"],
            "check it"
        );
    }
    Ok(())
}

#[tokio::test]
async fn interactive_plan_workers_use_the_nemo_project_cache_boundary() -> Result<()> {
    let root = tempfile::tempdir()?;
    std::fs::write(root.path().join("AGENTS.md"), "Keep the API stable.")?;
    let (base, provider) = server(vec![
        json!({"data":[{"id":"nemochonk-nano","owned_by":"superalloy","max_concurrency":32}]})
            .to_string(),
        reply(
            json!({"tool_calls":[{"id":"a","function":{"name":"subagent","arguments":{
                "tasks":[{"name":"scout","task":"inspect the interface"}]
            }}}]}),
        ),
        reply(json!({"content":"findings"})),
        reply(json!({"content":"proposal"})),
    ]);
    let mut terminal = Terminal::launch(
        root.path(),
        &base,
        &["--no-log", "--max-steps", "2", "--plan", "design a change"],
    )?;
    terminal.expect("Plan ready")?;
    terminal.send("\x1b")?;
    terminal.expect("Plan kept")?;
    terminal.exit().await?;
    let requests = provider.join().unwrap();
    let worker = &requests[2].1["messages"];
    assert_eq!(
        worker[2],
        json!({"role":"assistant","content":"[Team] lead, scout"})
    );
    assert!(
        worker[3]["content"]
            .as_str()
            .unwrap()
            .contains("inspect the interface")
    );
    Ok(())
}

#[tokio::test]
async fn revise_then_approve_the_plan_from_the_terminal() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (base, provider) = server(vec![
        json!({"data":[{"id":"mock"}]}).to_string(),
        reply(json!({"content":"initial rough draft"})),
        reply(json!({"content":"First proposal"})),
        reply(json!({"content":"revision rough draft"})),
        reply(json!({"content":"Revised proposal"})),
        reply(
            json!({"tool_calls":[{"id":"w","function":{"name":"write","arguments":{"path":"approved.txt","content":"works"}}}]}),
        ),
        reply(json!({"content":"Finished implementation"})),
    ]);
    let file = root.path().join("approved.txt");
    let mut terminal =
        Terminal::launch(root.path(), &base, &["--no-log", "--plan", "make a file"])?;
    terminal.expect("First proposal")?;
    terminal.expect("Plan ready")?;
    terminal.send("keep it small\r")?;
    terminal.expect("Revised proposal")?;
    terminal.expect("Plan ready")?;
    assert!(!file.exists());
    terminal.send("\r")?;
    terminal.expect("Create file?")?;
    terminal.expect("approved.txt")?;
    assert!(!file.exists());
    terminal.send("y")?;
    terminal.expect("Finished implementation")?;
    assert_eq!(std::fs::read_to_string(file)?, "works");
    terminal.quit().await?;
    let requests = provider.join().unwrap();
    for (i, (_, body)) in requests.iter().enumerate().skip(1) {
        if matches!(i, 2 | 4) {
            assert!(body.get("tools").is_none());
            assert!(body["messages"].to_string().contains("self-review"));
        } else {
            assert_eq!(can_write(body), i >= 5);
        }
    }
    assert!(
        requests[4].1["messages"]
            .to_string()
            .contains("keep it small")
    );
    assert_approval(&requests[5].1, "Revised proposal");
    assert!(
        !requests[5].1["messages"]
            .to_string()
            .contains("rough draft")
    );
    Ok(())
}

#[tokio::test]
async fn approval_keeps_the_complete_plan_when_the_provider_rejects_the_history() -> Result<()> {
    let root = tempfile::tempdir()?;
    let plan = format!(
        "{}\nPreserve existing files.\n{}",
        "first ".repeat(120),
        "finally ".repeat(110)
    );
    let (base, provider) = status_server(vec![
        (200, json!({"data":[{"id":"mock"}]}).to_string()),
        (200, reply(json!({"content":"draft migration"}))),
        (200, reply(json!({"content":plan}))),
        (
            400,
            json!({"error":{"code":"context_length_exceeded"}}).to_string(),
        ),
        (
            200,
            reply(json!({"content":"Implemented with the full plan"})),
        ),
    ]);
    let mut terminal = Terminal::launch(
        root.path(),
        &base,
        &["--no-log", "--plan", "plan the migration"],
    )?;
    terminal.expect("Plan ready")?;
    terminal.send("\r")?;
    terminal.expect("Implemented with the full plan")?;
    terminal.quit().await?;
    let requests = provider.join().unwrap();
    for (_, request) in &requests[3..] {
        let messages = request["messages"].as_array().unwrap();
        let complete = messages
            .iter()
            .filter(|m| m["role"] == "assistant" && m["content"] == plan)
            .count();
        assert_eq!(
            complete, 1,
            "the implementation lost part of the approved plan"
        );
    }
    Ok(())
}

#[tokio::test]
async fn a_saved_proposal_can_be_reviewed_and_approved_after_relaunching_rupi() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().join("workspace");
    std::fs::create_dir(&root)?;
    let models = json!({"data":[{"id":"mock"}]}).to_string();
    let (base, provider) = server(vec![
        models.clone(),
        reply(json!({"content":"draft parser"})),
        reply(json!({"content":"Use the existing parser"})),
        models,
        reply(json!({"content":"Parser updated"})),
    ]);
    let mut first = Terminal::launch(
        &root,
        &base,
        &["--session-dir", "../logs", "--plan", "update parsing"],
    )?;
    first.expect("Use the existing parser")?;
    first.expect("Plan ready")?;
    first.send("\x1bOQ")?;
    first.expect("F2 review")?;
    first.exit().await?;

    let mut second = Terminal::launch(&root, &base, &["--session-dir", "../logs", "-c"])?;
    second.expect("Use the existing parser")?;
    second.expect("F2 review")?;
    second.send("\x1bOQ")?;
    second.expect("Implement now")?;
    second.send("\r")?;
    second.expect("Parser updated")?;
    second.quit().await?;

    let requests = provider.join().unwrap();
    assert_approval(&requests[4].1, "Use the existing parser");
    assert!(
        !requests[4].1["messages"]
            .to_string()
            .contains("draft parser")
    );
    Ok(())
}

#[tokio::test]
async fn live_timeout_controls_reach_an_approved_untimed_bash_and_keep_partial_output() -> Result<()>
{
    let root = tempfile::tempdir()?;
    let (base, provider) = server(vec![
        json!({"data":[{"id":"mock"}]}).to_string(),
        reply(json!({"tool_calls":[{"id":"long-check","function":{
            "name":"bash","arguments":{"command":"printf 'check-%s' ready; sleep 30"}
        }}]})),
        reply(json!({"content":"Check stopped safely"})),
    ]);
    let mut terminal = Terminal::launch(root.path(), &base, &["--no-log", "run a check"])?;
    terminal.expect("Run Bash")?;
    terminal.expect("no timeout")?;
    terminal.send("y")?;
    terminal.expect("check-ready")?;
    terminal.send("/timeout lead 1800\r")?;
    terminal.expect("lead · 1800s left")?;
    terminal.send("/timeout lead off\r")?;
    terminal.expect("lead · no timeout")?;
    terminal.send("/kill lead\r")?;
    terminal.expect("Check stopped safely")?;
    terminal.quit().await?;
    let requests = provider.join().unwrap();
    let messages = requests[2].1["messages"].as_array().unwrap();
    let result = messages.last().unwrap()["content"].as_str().unwrap();
    assert!(
        result.contains("stopped by user") && result.contains("check-ready"),
        "{result}"
    );
    Ok(())
}

#[tokio::test]
async fn activity_tabs_return_to_the_same_composer() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (base, _provider) = server(vec![json!({"data":[{"id":"mock"}]}).to_string()]);
    let mut t = Terminal::launch(root.path(), &base, &["--no-log"])?;
    t.expect("! shell")?;
    t.send("keep this draft")?;
    t.expect("keep this draft")?;
    t.send("\x0f")?;
    t.expect("Activity")?;
    t.send("\t")?;
    // Ratatui only repaints cells that changed from the previous tab.
    t.expect("jobs yet.")?;
    t.send("3")?;
    t.expect("posts")?;
    t.send("\x0f")?;
    t.expect("keep this draft")?;
    t.send("\x1b")?;
    t.expect("Draft cleared")?;
    t.exit().await
}

/// Ask for a long host command and wait until it is running.
fn long_command() -> Vec<String> {
    let command = "echo $$ > pid.tmp && mv pid.tmp pid && sleep 300; echo late > late";
    vec![
        json!({"data":[{"id":"mock"}]}).to_string(),
        reply(json!({"tool_calls":[{"id":"b","function":{"name":"bash",
            "arguments":{"command":command}}}]})),
    ]
}

async fn running(root: &Path) -> Result<nix::unistd::Pid> {
    for _ in 0..400 {
        if let Ok(text) = std::fs::read_to_string(root.join("pid")) {
            return Ok(nix::unistd::Pid::from_raw(text.trim().parse()?));
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    anyhow::bail!("command did not start")
}

async fn assert_gone(pid: nix::unistd::Pid) -> Result<()> {
    for _ in 0..250 {
        if nix::sys::signal::kill(pid, None).is_err() {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let _ = nix::sys::signal::killpg(pid, nix::sys::signal::SIGKILL);
    anyhow::bail!("command {pid} outlived rupi")
}

fn signal(child: &Child, signal: nix::sys::signal::Signal) -> Result<()> {
    let id = nix::unistd::Pid::from_raw(child.id().context("already exited")? as i32);
    Ok(nix::sys::signal::kill(id, signal)?)
}

#[tokio::test]
async fn termination_signals_stop_commands_and_restore_the_terminal() -> Result<()> {
    use nix::sys::signal::{SIGHUP, SIGTERM};
    for sig in [SIGTERM, SIGHUP] {
        let root = tempfile::tempdir()?;
        let (base, provider) = server(long_command());
        let args = ["--no-log", "--access", "yolo", "run it"];
        let mut terminal = Terminal::launch(root.path(), &base, &args)?;
        let pid = running(root.path()).await?;
        signal(&terminal.child, sig)?;
        terminal.expect("\x1b[?2004l")?;
        let status = tokio::time::timeout(Duration::from_secs(5), terminal.child.wait()).await??;
        assert_eq!(status.code(), Some(1), "{sig}");
        assert_gone(pid).await?;
        provider.join().unwrap();
    }
    // An idle terminal must notice as well.
    let root = tempfile::tempdir()?;
    let (base, _provider) = server(vec![json!({"data":[{"id":"mock"}]}).to_string()]);
    let mut terminal = Terminal::launch(root.path(), &base, &["--no-log"])?;
    terminal.expect("! shell")?;
    signal(&terminal.child, SIGTERM)?;
    terminal.expect("\x1b[?2004l")?;
    tokio::time::timeout(Duration::from_secs(5), terminal.child.wait()).await??;
    Ok(())
}

#[tokio::test]
async fn one_shot_runs_stop_their_commands_on_signals_but_respect_nohup() -> Result<()> {
    use nix::sys::signal::{SIGHUP, SIGTERM};
    for (sig, nohup) in [(SIGTERM, false), (SIGHUP, false), (SIGHUP, true)] {
        let root = tempfile::tempdir()?;
        let (base, provider) = server(long_command());
        let trap = if nohup { "trap '' HUP; " } else { "" };
        let mut child = Command::new("sh")
            .args(["-c", &format!("{trap}exec \"$@\""), "sh"])
            .arg(env!("CARGO_BIN_EXE_rupi"))
            .args(["--base-url", &base, "--no-stream", "--no-log"])
            .args(["--access", "yolo", "-p", "run it"])
            .current_dir(root.path())
            .env("HOME", root.path())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        let pid = running(root.path()).await?;
        signal(&child, sig)?;
        if nohup {
            let early = tokio::time::timeout(Duration::from_millis(400), child.wait()).await;
            assert!(early.is_err(), "nohup must survive a hangup");
            signal(&child, SIGTERM)?;
        }
        let status = tokio::time::timeout(Duration::from_secs(5), child.wait()).await??;
        let gone = assert_gone(pid).await;
        assert_eq!(status.code(), Some(130), "{sig}");
        gone?;
        provider.join().unwrap();
    }
    Ok(())
}

#[tokio::test]
async fn a_failed_session_save_still_reports_the_answer() -> Result<()> {
    use tokio::{io::AsyncWriteExt, net::TcpListener};
    for json_mode in [false, true] {
        let root = tempfile::tempdir()?;
        let server = TcpListener::bind("127.0.0.1:0").await?;
        let base = format!("http://{}/v1", server.local_addr()?);
        let child = Command::new(env!("CARGO_BIN_EXE_rupi"))
            .args(["--base-url", &base, "--no-stream", "--session-dir", "logs"])
            .args(json_mode.then_some("--json"))
            .args(["--log", "-p", "explain"])
            .current_dir(root.path())
            .env("HOME", root.path())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        for body in [
            json!({"data":[{"id":"mock"}]}).to_string(),
            reply(json!({"content":"the finished answer"})),
        ] {
            let (mut conn, _) =
                tokio::time::timeout(Duration::from_secs(8), server.accept()).await??;
            fixture::read_request(&mut conn).await;
            if body.contains("finished") {
                // The prompt is saved. Every later write fails.
                let db = rusqlite::Connection::open(root.path().join("logs/sessions.sqlite3"))?;
                db.execute_batch(
                    "CREATE TRIGGER full BEFORE INSERT ON events
                     BEGIN SELECT RAISE(ABORT, 'disk full'); END",
                )?;
            }
            fixture::send_headers(&mut conn, 200, &body).await;
            conn.write_all(body.as_bytes()).await?;
        }
        let output =
            tokio::time::timeout(Duration::from_secs(8), child.wait_with_output()).await??;
        let stdout = String::from_utf8(output.stdout)?;
        let stderr = String::from_utf8(output.stderr)?;
        assert_eq!(output.status.code(), Some(1), "{stdout}\n{stderr}");
        assert!(stdout.contains("the finished answer"), "{stdout}\n{stderr}");
        assert!(
            format!("{stdout}{stderr}").contains("disk full"),
            "{stderr}"
        );
    }
    Ok(())
}
