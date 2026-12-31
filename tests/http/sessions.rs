use super::*;

#[test]
fn cli_restores_tool_context_and_lists_sessions_offline() {
    use std::process::Command;
    let env = tempfile::tempdir().unwrap();
    let logs = env.path().join("journal");
    let catalog = json!({"data":[{"id":"mock"}]}).to_string();
    let (base,h) = server(vec![
        catalog.clone(),
        json!({"choices":[{"message":{"tool_calls":[{"id":"a","function":{"name":"ls","arguments":"{}"}}]}}]}).to_string(),
        json!({"choices":[{"message":{"content":"files listed","reasoning_content":"private thinking"}}],"usage":{"completion_tokens":133,"prompt_tokens":312,"completion_tokens_details":{"reasoning_tokens":97}}}).to_string(),
        catalog,
        json!({"choices":[{"message":{"content":"I remember"}}]}).to_string(),
    ]);
    let invoke = |args: &[&str]| {
        let mut c = Command::new(env!("CARGO_BIN_EXE_rupi"));
        c.current_dir(env.path())
            .arg("--session-dir")
            .arg(&logs)
            .args(args);
        let out = c.output().unwrap();
        assert!(
            out.status.success(),
            "{:?} {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    };
    assert_eq!(
        invoke(&["--base-url", &base, "-p", "list this project"]).trim(),
        "files listed"
    );
    let index = invoke(&["--sessions", "--base-url", "unusable"]);
    assert!(index.contains("list this project"));
    let id = index.split_whitespace().next().unwrap();
    assert_eq!(
        invoke(&["--base-url", &base, "-c", "-p", "recall"]).trim(),
        "I remember"
    );
    let requests = h.join().unwrap();
    let m = &requests[4].1["messages"];
    assert_eq!(m[1]["content"], "list this project");
    assert_eq!(m[2]["tool_calls"][0]["id"], "a");
    assert_eq!(m[3]["tool_call_id"], "a");
    assert_eq!(m[4]["content"], "files listed");
    assert_eq!(m[5]["content"], "recall");
    assert!(!m.to_string().contains("private thinking"));
    let db = rusqlite::Connection::open_with_flags(
        logs.join("sessions.sqlite3"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let saved: (String, u64, u64, u64, u64) = db
        .query_row(
            "SELECT reasoning,reasoning_tokens,input_tokens,output_tokens,request_seq
         FROM inferences WHERE session_id=?1 AND agent='lead' AND reasoning<>''",
            [id],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )
        .unwrap();
    assert_eq!(saved, ("private thinking".into(), 97, 312, 133, 2));
    let replay = invoke(&["--replay-session", id]);
    let attempts: Vec<Value> = replay
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    assert_eq!(attempts.len(), 3);
    assert!(attempts[0]["usage"]["reasoning_tokens"].is_null());
    assert_eq!(
        attempts[1]["usage"],
        json!({
            "reasoning_tokens": 97, "input_tokens": 312, "output_tokens": 133
        })
    );
    assert!(attempts[2]["usage"]["reasoning_tokens"].is_null());
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM turns WHERE session_id=?1",
            [id],
            |r| r.get::<_, usize>(0)
        )
        .unwrap(),
        2
    );
    assert!(!logs.join(format!("{id}.jsonl")).exists());
    let out = invoke(&["--show-session", id]);
    assert!(out.contains("files listed") && out.contains("I remember"));
    assert!(!out.contains("private thinking"));
    let with_reasoning = invoke(&["--show-session", id, "--show-reasoning"]);
    assert!(with_reasoning.contains("private thinking") && with_reasoning.contains("97"));
    assert_eq!(invoke(&["--sessions"]).lines().count(), 1);
}

#[test]
fn interrupted_turn_keeps_actions_without_replaying_them() {
    use std::process::Command;
    let env = tempfile::tempdir().unwrap();
    let (url,h)=server(vec![
        json!({"data":[{"id":"mock"}]}).to_string(),
        json!({"choices":[{"message":{"tool_calls":[{"id":"a","function":{"name":"write","arguments":{"path":"sample","content":"ok"}}}]}}]}).to_string(),
        json!({"choices":[{"message":{"tool_calls":[{"id":"b","function":{"name":"edit","arguments":{"path":"sample","oldText":"ok","newText":"private source"}}}]}}]}).to_string(),
        json!({"choices":[{"message":{"tool_calls":[{"id":"c","function":{"name":"bash","arguments":{"command":"cp sample generated"}}}]}}]}).to_string(),
        json!({"error":"server stopped"}).to_string(),
        json!({"data":[{"id":"mock"}]}).to_string(),
        json!({"choices":[{"message":{"content":"Review the existing file."}}]}).to_string(),
    ]);
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_rupi"))
            .current_dir(env.path())
            .args(["--session-dir", "logs"])
            .args(args)
            .output()
            .unwrap()
    };
    let out = run(&[
        "--base-url",
        &url,
        "--access",
        "yolo",
        "--verbose",
        "-p",
        "create sample",
    ]);
    assert!(!out.status.success());
    let diagnostics = String::from_utf8(out.stderr).unwrap();
    assert!(diagnostics.contains("Added generated"), "{diagnostics}");
    let file = env.path().join("sample");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "private source");
    std::fs::write(&file, "subsequent user edit").unwrap();
    let log = run(&["--show-session", "latest"]);
    let text = String::from_utf8(log.stdout).unwrap();
    assert!(
        text.contains("[interrupted]")
            && text.contains("write")
            && text.contains("sample")
            && text.contains("Added generated")
            && text.contains("concurrent edits")
            && text.contains("Wrote 2 bytes")
            && text.contains("Wrote 14 bytes")
            && !text.contains("private source"),
        "{text}"
    );
    let resumed = run(&["--base-url", &url, "--continue", "-p", "What already ran?"]);
    assert!(
        resumed.status.success(),
        "{}",
        String::from_utf8_lossy(&resumed.stderr)
    );
    let requests = h.join().unwrap();
    let messages = requests.last().unwrap().1["messages"].as_array().unwrap();
    let serialized = serde_json::to_string(messages).unwrap();
    assert!(serialized.contains("create sample") && serialized.contains("interrupted"));
    assert!(serialized.contains("Wrote 2 bytes") && serialized.contains("Wrote 14 bytes"));
    assert!(serialized.contains("Added generated"));
    assert!(!serialized.contains("private source"));
    assert!(
        messages
            .iter()
            .all(|m| m.get("tool_calls").is_none() && m["role"] != "tool")
    );
    assert_eq!(messages.last().unwrap()["content"], "What already ran?");
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "subsequent user edit"
    );
}

#[test]
fn both_dialects_resume_a_plan_swarm_review_and_goal_with_current_permissions() {
    for api in ["openai", "anthropic"] {
        let say = |text: &str| {
            if api == "openai" {
                json!({"choices":[{"message":{"content":text}}]})
            } else {
                json!({"content":[{"type":"text","text":text}]})
            }
            .to_string()
        };
        let call = |id: &str, name: &str, args: Value| {
            if api == "openai" {
                json!({"choices":[{"message":{"tool_calls":[{"id":id,"function":{
                    "name":name,"arguments":args.to_string()
                }}]}}]})
            } else {
                json!({"content":[{"type":"tool_use","id":id,"name":name,"input":args}]})
            }
            .to_string()
        };
        let catalog = json!({"data":[{"id":"fixture"}],"has_more":false}).to_string();
        // Limit plan and swarm to two steps so the lead waits for the report
        // immediately after launch. This keeps HTTP request order deterministic.
        let (base, handle) = server(vec![
            catalog.clone(),
            call("a", "subagent", json!({"name":"scout","task":"inspect"})),
            call("b", "write", json!({"path":"forbidden","content":"no"})),
            say("scouted"),
            say("approved design"),
            catalog.clone(),
            call(
                "c",
                "subagent",
                json!({"name":"writer","task":"make the file"}),
            ),
            call("d", "write", json!({"path":"answer","content":"draft"})),
            say("wrote draft"),
            say("integrated"),
            catalog.clone(),
            say("needs revision"),
            call(
                "e",
                "recommend",
                json!({"action":"revise answer","reason":"draft"}),
            ),
            call(
                "f",
                "edit",
                json!({"path":"answer","edits":[{"oldText":"draft","newText":"final"}]}),
            ),
            say("revised"),
            call(
                "g",
                "stop",
                json!({"status":"complete","reason":"reviewed result"}),
            ),
            catalog,
            call("h", "read", json!({"path":"answer"})),
            call(
                "i",
                "finish_goal",
                json!({"status":"complete","summary":"verified","evidence":"read final"}),
            ),
        ]);
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("project");
        std::fs::create_dir(&root).unwrap();
        let turn = |mode: &str, access: &str, prompt: &str| {
            let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_rupi"));
            command
                .current_dir(&root)
                .args([
                    "--base-url",
                    &base,
                    "--api",
                    api,
                    "--no-stream",
                    "--session-dir",
                ])
                .arg(tmp.path().join("logs"))
                .args([mode, "--access", access, "-p", prompt]);
            if mode != "--plan" {
                command.arg("--continue");
            }
            if matches!(mode, "--swarm" | "--plan") {
                command.args(["--workers", "1", "--max-steps", "2"]);
            }
            let out = command.output().unwrap();
            assert!(
                out.status.success(),
                "{api} {mode}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8(out.stdout).unwrap()
        };
        assert!(turn("--plan", "yolo", "initial requirement").contains("approved design"));
        assert!(root.read_dir().unwrap().next().is_none());
        assert!(turn("--swarm", "auto", "implement").contains("integrated"));
        let file = root.join("answer");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "draft");
        assert!(turn("--reviewed", "auto", "finish").contains("reviewed result"));
        assert_eq!(std::fs::read_to_string(file).unwrap(), "final");
        assert!(turn("--goal", "yolo", "verify").contains("read final"));

        let requests = handle.join().unwrap();
        let has_tool = |step: usize, name: &str| {
            requests[step].1["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|tool| tool.get("function").unwrap_or(tool)["name"] == name)
        };
        let messages = |step: usize| requests[step].1["messages"].to_string();
        for step in [1, 2] {
            // plan lead and scout
            assert!(has_tool(step, "read"));
            for name in ["write", "edit", "bash"] {
                assert!(!has_tool(step, name));
            }
        }
        assert!(messages(3).contains("unavailable"));
        assert!(messages(4).contains("scouted"));
        for step in [7, 13] {
            // auto swarm writer and reviewed lead
            assert!(has_tool(step, "edit") && !has_tool(step, "bash"));
        }
        assert!(messages(9).contains("wrote draft"));
        assert!(messages(13).contains("revise answer"));
        assert!(has_tool(17, "bash") && has_tool(17, "finish_goal"));
        let last = requests[18].1["messages"]
            .as_array()
            .unwrap()
            .last()
            .unwrap();
        assert!(last["content"].to_string().contains("final"));
        for text in [
            "initial requirement",
            "approved design",
            "integrated",
            "reviewed result",
        ] {
            assert!(messages(18).contains(text), "{api} dropped {text}");
        }
    }
}

#[test]
fn a_failed_review_reports_an_error_and_resumes_the_finished_work() {
    use std::process::Command;
    let (url, server) = server(vec![
        json!({"data":[{"id":"mock"}]}).to_string(),
        json!({"choices":[{"message":{"tool_calls":[{"id":"a","function":{"name":"write","arguments":{"path":"note","content":"first"}}}]}}]}).to_string(),
        json!({"choices":[{"message":{"content":"I wrote the first note."}}]}).to_string(),
        json!({"choices":[{"message":{"content":"invalid decision"}}]}).to_string(),
        json!({"choices":[{"message":{"content":"invalid again"}}]}).to_string(),
        json!({"data":[{"id":"mock"}]}).to_string(),
        json!({"choices":[{"message":{"content":"I can review the existing work."}}]}).to_string(),
    ]);
    let tmp = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_rupi"))
            .current_dir(tmp.path())
            .args([
                "--base-url",
                &url,
                "--session-dir",
                "logs",
                "--access",
                "auto",
            ])
            .args(args)
            .output()
            .unwrap()
    };
    let result = run(&["--reviewed", "-p", "create note"]);
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("review"));
    let answer = String::from_utf8(result.stdout).unwrap();
    assert!(
        answer.contains("I wrote the first note.") && answer.contains("unreviewed"),
        "{answer}"
    );
    std::fs::write(tmp.path().join("note"), "user edit").unwrap();
    let resumed = run(&["--continue", "-p", "What needs review?"]);
    assert!(resumed.status.success());
    let requests = server.join().unwrap();
    let messages = requests.last().unwrap().1["messages"].as_array().unwrap();
    assert_eq!(messages[messages.len() - 2]["content"], answer.trim());
    assert!(
        messages
            .iter()
            .any(|m| m["role"] == "tool" && m["tool_call_id"] == "a")
    );
    assert!(
        !serde_json::to_string(messages)
            .unwrap()
            .contains("invalid decision")
    );
    assert_eq!(
        std::fs::read_to_string(tmp.path().join("note")).unwrap(),
        "user edit"
    );
}

#[test]
fn continuing_a_later_goal_does_not_renew_one_off_commit_instructions() -> anyhow::Result<()> {
    use std::process::Command;
    let dir = tempfile::tempdir()?;
    git2::Repository::init(dir.path())?;
    std::fs::write(
        dir.path().join("AGENTS.md"),
        "Prefer one concern per commit.",
    )?;
    let catalog = json!({"data":[{"id":"mock"}]}).to_string();
    let (base, server) = server(vec![
        catalog.clone(),
        reply(json!({"content":"First task completed."})),
        catalog.clone(),
        reply(
            json!({"tool_calls":[{"id":"a","function":{"name":"write","arguments":{"path":"parser.test","content":"draft"}}}]}),
        ),
        json!({"error":"interrupted"}).to_string(),
        catalog,
        reply(json!({"content":"continued"})),
    ]);
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_rupi"))
            .current_dir(dir.path())
            .args([
                "--session-dir",
                "logs",
                "--base-url",
                &base,
                "--access",
                "yolo",
            ])
            .args(args)
            .output()
    };
    assert!(run(&["-p", "test and commit it"])?.status.success());
    assert!(
        !run(&["-c", "--goal", "-p", "implement parser tests"])?
            .status
            .success()
    );
    assert!(run(&["-c", "-p", "continue"])?.status.success());
    let requests = server.join().unwrap();
    let body = &requests.last().unwrap().1;
    let messages = body["messages"].as_array().unwrap();
    let serialized = body["messages"].to_string();
    assert!(
        serialized.contains("test and commit it") && serialized.contains("implement parser tests")
    );
    assert!(serialized.contains("parser.test") && serialized.contains("one concern per commit"));
    assert_eq!(messages.last().unwrap()["content"], "continue");
    assert_eq!(serialized.matches("one concern per commit").count(), 1);
    let system = messages[0]["content"].as_str().unwrap().to_lowercase();
    for expected in [
        "stage or commit",
        "current task",
        "standing instruction",
        "completed tasks",
    ] {
        assert!(system.contains(expected), "missing {expected} in {system}");
    }
    Ok(())
}

#[test]
fn continue_recovers_an_interrupted_followup_once_before_any_tool_runs() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let catalog = json!({"data":[{"id":"mock"}]}).to_string();
    let (url, seen) = server(vec![
        catalog.clone(),
        reply(json!({"content":"READY"})),
        catalog.clone(),
        json!({"error":"interrupted"}).to_string(),
        catalog.clone(),
        reply(json!({"content":"DONE"})),
        catalog,
        reply(json!({"content":"still 9"})),
    ]);
    let run = |args: &[&str]| {
        std::process::Command::new(env!("CARGO_BIN_EXE_rupi"))
            .current_dir(dir.path())
            .args(["--session-dir", "logs", "--base-url", &url])
            .args(args)
            .output()
    };
    assert!(run(&["-p", "name green and limit 7"])?.status.success());
    assert!(!run(&["-c", "-p", "Correction: limit 9"])?.status.success());
    assert!(run(&["-c", "-p", "continue"])?.status.success());
    assert!(run(&["-c", "-p", "show values"])?.status.success());
    let requests = seen.join().unwrap();
    for n in [5, 7] {
        let messages = requests[n].1["messages"].as_array().unwrap();
        let users: Vec<_> = messages
            .iter()
            .filter(|m| m["role"] == "user")
            .map(|m| m["content"].as_str().unwrap())
            .collect();
        assert_eq!(
            users[..users.len().min(3)],
            ["name green and limit 7", "Correction: limit 9", "continue"]
        );
        assert_eq!(
            users
                .iter()
                .filter(|s| **s == "Correction: limit 9")
                .count(),
            1
        );
    }
    Ok(())
}

#[test]
fn resumed_requests_preserve_prefixes_and_reflect_current_permissions_and_rules() {
    // Restart the actual CLI against the same journal after every operation.
    // Visit every combination, including a no-op restart and a return to a
    // previous setup. Compare the provider's requests, not the prompt builder.
    check_restarts(&[
        ("initial", 2, "write"),
        ("initial", 2, "write"),
        ("updated", 2, "write"),
        ("updated", 5, "write"),
        ("initial", 5, "write"),
        ("initial", 5, "read"),
        ("updated", 5, "read"),
        ("updated", 2, "read"),
        ("initial", 2, "read"),
        ("initial", 2, "write"),
    ]);
}

#[test]
fn seeded_restarts_keep_the_transcript_and_rebuild_only_changed_instructions() {
    for seed in [7, 23, 73] {
        random_restarts(seed, 12);
    }
}

#[test]
#[ignore = "starts 256 CLI processes against one SQLite journal"]
fn sustained_restarts() {
    random_restarts(20261231, 256);
}

type Setup = (&'static str, u32, &'static str);

fn random_restarts(seed: u64, turns: usize) {
    // Use a reproducible sequence of operations, including restoring old
    // configurations in a different order and restarting without a change.
    eprintln!("restart seed {seed}");
    let mut rng = seed;
    let mut state = ("initial", 2, "write");
    let mut states = vec![state];
    while states.len() < turns {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        let index = (rng >> 8) as usize;
        match rng % 5 {
            0 => state.0 = ["initial", "updated", "unicode 🐈"][index % 3],
            1 => state.1 = [1, 2, 8, 31][index % 4],
            2 => state.2 = if state.2 == "write" { "read" } else { "write" },
            3 => state = states[index % states.len()],
            _ => (),
        }
        states.push(state);
    }
    check_restarts(&states)
}

fn check_restarts(states: &[Setup]) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("project");
    std::fs::create_dir(&root).unwrap();
    let catalog = json!({"data":[{"id":"fixture"}]}).to_string();
    let (base, handle) = server(
        states
            .iter()
            .flat_map(|_| [catalog.clone(), reply(json!({"content":"noted"}))])
            .collect(),
    );
    for (turn, (rule, workers, access)) in states.iter().copied().enumerate() {
        std::fs::write(root.join("AGENTS.md"), format!("project-rule-{rule}")).unwrap();
        let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_rupi"));
        command
            .current_dir(&root)
            .args(["--base-url", &base, "--session-dir"])
            .arg(temp.path().join("journal"))
            .args([
                "--workers",
                &workers.to_string(),
                "--access",
                access,
                "-p",
                &format!("question {turn}"),
            ]);
        if turn != 0 {
            command.arg("--continue");
        }
        let out = command.output().unwrap();
        assert!(out.status.success(), "turn {turn}: {out:?}");
    }
    let requests = handle.join().unwrap();
    assert_eq!(requests.len(), states.len() * 2);
    let mut headers = std::collections::HashMap::new();
    let mut instructions = std::collections::HashMap::new();
    let mut history = vec![];
    for (turn, (pair, (rule, workers, access))) in requests
        .chunks_exact(2)
        .zip(states.iter().copied())
        .enumerate()
    {
        let request = &pair[1].1;
        let messages = request["messages"].as_array().unwrap();
        let tools = request["tools"].as_array().unwrap();
        let tool = |name| tools.iter().find(|t| t["function"]["name"] == name);
        assert_eq!(tool("write").is_some(), access == "write");
        assert!(tool("ask_user").is_none() && tool("ask_user_async").is_none());
        assert_eq!(
            tool("subagent").unwrap()["function"]["parameters"]["properties"]["tasks"]["maxItems"],
            workers
        );
        let header = (&messages[0], tools);
        assert_eq!(*headers.entry((workers, access)).or_insert(header), header);
        let rules = messages[1]["content"].as_str().unwrap();
        assert!(rules.contains(&format!("project-rule-{rule}")));
        assert_eq!(*instructions.entry(rule).or_insert(rules), rules);
        assert_eq!(
            request["messages"]
                .to_string()
                .matches("project-rule-")
                .count(),
            1
        );
        assert!(rules.ends_with("question 0"));
        if turn > 0 {
            history.push(json!({"role":"assistant","content":"noted"}));
            history.push(json!({"role":"user","content":format!("question {turn}")}));
        }
        assert_eq!(messages[2..], history, "rewrote history on turn {turn}");
    }
}
