use super::*;
use std::process::Command;

fn models() -> (u16, String) {
    (200, json!({"data":[{"id":"mock"}]}).to_string())
}
fn answer(s: &str) -> (u16, String) {
    (200, reply(json!({"content":s})))
}
#[test]
fn a_worker_provider_failure_is_machine_visible() {
    let temp = tempfile::tempdir().unwrap();
    let (url, server) = status_server(vec![
        models(),
        (
            200,
            reply(
                json!({"tool_calls":[{"id":"a","function":{"name":"subagent","arguments":{"tasks":[{"name":"audit","task":"check files"}]}}}]}),
            ),
        ),
        (500, "worker failed".into()),
        answer("all good"),
    ]);
    let result = Command::new(env!("CARGO_BIN_EXE_rupi"))
        .current_dir(temp.path())
        .args([
            "--base-url",
            &url,
            "--json",
            "--swarm",
            "--workers",
            "1",
            "--max-steps",
            "2",
            "-p",
            "review files",
        ])
        .output()
        .unwrap();
    let req = server.join().unwrap();
    assert!(req[3].1["messages"].to_string().contains("FAILED:"));
    let stdout = String::from_utf8(result.stdout).unwrap();
    let events: Vec<Value> = stdout
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    let failure = events
        .iter()
        .find(|e| e["type"] == "worker_result")
        .unwrap();
    assert_eq!(failure["agent"], "audit");
    assert_eq!(failure["status"], "failed");
    assert!(failure["error"].as_str().unwrap().contains("worker failed"));
    let last = events.last().unwrap();
    assert_eq!(last["unresolved_workers"][0][1], failure["id"]);
    assert_eq!(last["status"], "failed");
    assert_eq!(result.status.code(), Some(1));
}

#[test]
fn continue_after_overflow_preserves_user_request() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(
        temp.path().join("AGENTS.md"),
        format!("KEEP_BOUNDARY {} END_BOUNDARY", "rules ".repeat(120)),
    )
    .unwrap();
    let logs = tempfile::tempdir().unwrap();
    let (url, server) = status_server(vec![
        models(),
        answer("I have a plan."),
        models(),
        (400, "context_length_exceeded".into()),
        answer("ready"),
    ]);
    for (extra, prompt) in [
        (vec![], "Preserve API_ALPHA and update the parser"),
        (vec!["-c"], "continue"),
    ] {
        let result = Command::new(env!("CARGO_BIN_EXE_rupi"))
            .current_dir(temp.path())
            .args(["--base-url", &url, "--session-dir"])
            .arg(logs.path())
            .args(extra)
            .args(["-p", prompt])
            .output()
            .unwrap();
        assert!(result.status.success(), "{result:?}");
    }
    let req = server.join().unwrap();
    assert!(req[3].1["messages"].to_string().contains("API_ALPHA"));
    assert_eq!(req[1].1["messages"][1], req[3].1["messages"][1]);
    let retry = &req[4].1["messages"];
    let text = retry.to_string();
    for mark in ["KEEP_BOUNDARY", "END_BOUNDARY", "API_ALPHA", "continue"] {
        assert_eq!(text.matches(mark).count(), 1, "retry {retry:?}");
    }
}

#[test]
fn a_provider_error_finish_is_not_a_completed_action() {
    let temp = tempfile::tempdir().unwrap();
    let partial = json!({"choices":[{
        "delta":{"tool_calls":[{"id":"a","index":0,"function":{
            "name":"write","arguments":{"path":"draft","content":"unfinished"}
        }}]}, "finish_reason":null
    }]});
    let failed = json!({"choices":[{"delta":{"content":"capacity failure"},"finish_reason":"error_finish"}]});
    let (url, server) = status_server(vec![
        models(),
        (200, sse(vec![partial, failed]) + "data: [DONE]\n\n"),
        answer("ok"),
    ]);
    let result = Command::new(env!("CARGO_BIN_EXE_rupi"))
        .current_dir(temp.path())
        .args([
            "--base-url",
            &url,
            "--json",
            "--access=auto",
            "-p",
            "create draft",
        ])
        .output()
        .unwrap();
    drop(server);
    assert!(!result.status.success());
    assert!(
        !temp.path().join("draft").exists(),
        "{}",
        String::from_utf8_lossy(&result.stdout)
    );
}

#[test]
fn failed_job_survives_retention_limit() {
    let temp = tempfile::tempdir().unwrap();
    let mut responses = vec![models()];
    for n in 1..=65 {
        let command = if n == 1 { "exit 7" } else { ":" };
        for (name, arguments) in [
            ("bash", json!({"command":command,"background":true})),
            ("shell_status", json!({"id":format!("#{n}"),"wait":5})),
        ] {
            let message = json!({"tool_calls":[{
                "id":format!("{n}-{name}"),
                "function":{"name":name,"arguments":arguments}
            }]});
            responses.push((200, reply(message)));
        }
    }
    responses.push(answer("done"));
    let (url, server) = status_server(responses);
    let result = Command::new(env!("CARGO_BIN_EXE_rupi"))
        .current_dir(temp.path())
        .args([
            "--base-url",
            &url,
            "--json",
            "--access=yolo",
            "--max-steps",
            "132",
            "-p",
            "run background checks",
        ])
        .output()
        .unwrap();
    server.join().unwrap();
    let stdout = String::from_utf8(result.stdout).unwrap();
    let launch: Value = serde_json::from_str(stdout.lines().next().unwrap()).unwrap();
    assert_eq!(launch["effect"], "backgrounded");
    let job = stdout
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .find(|row| row["type"] == "background_result" && row["id"] == "#1")
        .unwrap();
    assert_eq!(job["turn_id"], launch["turn_id"]);
    let first = stdout.lines().nth(1).unwrap();
    assert!(first.contains("exit status: 7"), "{first}");
    let last = stdout.lines().last().unwrap();
    let summary: Value = serde_json::from_str(last).unwrap();
    assert_eq!(summary["unresolved_tools"], json!([["background", "#1"]]));
    assert!(
        !result.status.success(),
        "first status {first}, final {last}"
    );
}

#[test]
fn buffered_provider_failure_is_not_an_answer() {
    for reason in ["error", "error_finish"] {
        let temp = tempfile::tempdir().unwrap();
        let (url, server) = status_server(vec![models(), (200,json!({"choices":[{"message":{"content":"capacity failure"},"finish_reason":reason}]}).to_string())]);
        let result = Command::new(env!("CARGO_BIN_EXE_rupi"))
            .current_dir(temp.path())
            .args(["--base-url", &url, "--no-stream", "--json", "-p", "inspect"])
            .output()
            .unwrap();
        server.join().unwrap();
        assert!(!result.status.success(), "{reason}");
        assert!(String::from_utf8_lossy(&result.stdout).contains("capacity failure"));
    }
}

#[test]
fn controls_request_cap_prevents_an_overflow_retry() {
    let t = tempfile::tempdir().unwrap();
    let (url, server) = status_server(vec![models(), (400, "context_length_exceeded".into())]);
    let result = Command::new(env!("CARGO_BIN_EXE_rupi"))
        .current_dir(t.path())
        .args([
            "--base-url",
            &url,
            "--max-requests",
            "1",
            "--json",
            "-p",
            "hello",
        ])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(1), "{result:?}");
    assert_eq!(server.join().unwrap().len(), 2);
    let summary: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(summary["requests"], 1);
    assert!(summary["error"].as_str().unwrap().contains("request limit"));
}

#[test]
fn controls_stop_a_persistent_lead_repeating_itself() {
    let t = tempfile::tempdir().unwrap();
    let ls = || {
        (
            200,
            reply(json!({"tool_calls":[{"id":"check","function":{"name":"ls","arguments":{}}}]})),
        )
    };
    let (url, server) = status_server(vec![models(), ls(), ls(), ls()]);
    let result = Command::new(env!("CARGO_BIN_EXE_rupi"))
        .current_dir(t.path())
        .args([
            "--base-url",
            &url,
            "--persistent",
            "--max-idle-steps",
            "2",
            "--json",
            "-p",
            "keep going",
        ])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(1), "{result:?}");
    assert_eq!(server.join().unwrap().len(), 4);
    assert!(String::from_utf8_lossy(&result.stdout).contains("no new evidence"));
}

#[test]
fn budget_counts_capacity_retries_and_downgrades() {
    for (limit, status, message, plan) in [
        ("1", 503, "busy", false),
        ("2", 503, "busy", false),
        ("1", 400, "tool_choice is unsupported", true),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let mut responses = vec![models(), (status, message.into())];
        if limit == "2" {
            responses.push(answer("after retry"));
        }
        let (url, server) = status_server(responses);
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_rupi"));
        if plan {
            cmd.args(["--swarm", "--workers", "1", "--max-steps", "2"]);
        }
        let out = cmd
            .current_dir(temp.path())
            .args([
                "--base-url",
                &url,
                "--json",
                "--max-requests",
                limit,
                "--session-dir",
                "logs",
                "-p",
                "inspect",
            ])
            .output()
            .unwrap();
        let actual = server.join().unwrap();
        if plan {
            assert!(actual[1].1.get("tool_choice").is_some());
        }
        let summary: Value =
            serde_json::from_str(String::from_utf8_lossy(&out.stdout).lines().last().unwrap())
                .unwrap();
        assert_eq!(summary["requests"], actual.len() - 1, "{summary}");
        if limit == "1" {
            assert!(!out.status.success());
            assert!(
                summary["error"].as_str().unwrap().contains("request limit"),
                "{summary}"
            );
        } else {
            assert!(out.status.success(), "{summary}");
            assert_eq!(summary["answer"], "after retry");
        }
    }
}

#[test]
fn shared_events_match_json_and_sqlite_across_reused_call_ids() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let tool = |name: &str, args: Value| {
        (
            200,
            reply(json!({
                "tool_calls":[{"id":"same","function":{"name":name,"arguments":args}}]
            })),
        )
    };
    let (url, fixture) = status_server(vec![
        models(),
        tool("ls", json!({})),
        tool(
            "subagent",
            json!({"tasks":[{"name":"audit","task":"inspect files"}]}),
        ),
        tool("ls", json!({})),
        tool("ls", json!({})),
        answer("checked"),
        answer("done"),
    ]);
    let out = Command::new(env!("CARGO_BIN_EXE_rupi"))
        .current_dir(dir.path())
        .args([
            "--base-url",
            &url,
            "--json",
            "--session-dir",
            "logs",
            "--swarm",
            "--workers",
            "1",
            "--max-steps",
            "3",
            "-p",
            "review files",
        ])
        .output()?;
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    fixture.join().unwrap();
    let events: Vec<Value> = String::from_utf8(out.stdout)?
        .lines()
        .map(serde_json::from_str)
        .collect::<serde_json::Result<_>>()?;
    let worker = events
        .iter()
        .find(|e| e["type"] == "worker_result")
        .unwrap();
    let tools: Vec<_> = events
        .iter()
        .filter(|e| e["type"] == "tool_result" && e["agent"] == "audit")
        .collect();
    assert_eq!(tools.len(), 2, "{events:?}");
    assert_ne!(tools[0]["operation_id"], tools[1]["operation_id"]);
    let db = rusqlite::Connection::open(dir.path().join("logs/sessions.sqlite3"))?;
    for e in events
        .iter()
        .filter(|e| e["type"] == "tool_result" || e["type"] == "worker_result")
    {
        assert!(e["turn_id"].is_string(), "{e}");
        assert_eq!(e["turn_id"], events.last().unwrap()["turn_id"]);
        if e["agent"] == "audit" {
            assert_eq!(e["assignment_id"], worker["id"]);
        }
        let record:String=db.query_row(
            "SELECT data FROM events WHERE kind='operation' AND json_extract(data,'$.operation_id')=? AND json_extract(data,'$.status')=?",
            rusqlite::params![e["operation_id"].as_str(), e["status"].as_str()], |r|r.get(0)
        )?;
        let row: Value = serde_json::from_str(&record)?;
        for field in [
            "turn_id",
            "assignment_id",
            "operation_id",
            "agent",
            "status",
            "effect",
        ] {
            assert_eq!(e[field], row[field], "{field} {row}");
        }
        assert_eq!(e["status"], "completed");
    }
    Ok(())
}

#[test]
fn goal_challenges_a_missing_file_claim_and_reports_blocked_at_the_limit() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let claim = |id| {
        reply(json!({"tool_calls":[{"id":id,"function":{
            "name":"finish_goal","arguments":{"status":"complete","summary":"Created result","evidence":"Verified the file"}
        }}]}))
    };
    let (url, seen) = status_server(vec![
        models(),
        (200, claim("first")),
        (200, claim("second")),
    ]);
    let output = Command::new(env!("CARGO_BIN_EXE_rupi"))
        .current_dir(dir.path())
        .args([
            "--base-url",
            &url,
            "--no-log",
            "--goal",
            "--json",
            "--access=auto",
            "--max-steps",
            "2",
            "-p",
            "Create result and verify it",
        ])
        .output()?;
    seen.join().unwrap();
    let stdout = String::from_utf8(output.stdout)?;
    let rows: Vec<Value> = stdout
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()?;
    let decisions: Vec<_> = rows.iter().filter_map(|row| row.get("decision")).collect();
    assert_eq!(
        decisions,
        [&json!("continue"), &json!({"stop":"blocked"})],
        "{stdout}"
    );
    let final_row = rows.last().unwrap();
    assert_eq!(output.status.code(), Some(2), "{stdout}");
    assert_eq!(final_row["completion"], "blocked");
    assert_eq!(final_row["file_changes"], 0);
    assert!(!dir.path().join("result").exists());
    Ok(())
}

#[test]
fn goal_cannot_report_success_with_an_open_plan_at_the_limit() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let (url, seen) = server(vec![
        json!({"data":[{"id":"mock"}]}).to_string(),
        reply(
            json!({"tool_calls":[{"id":"p","function":{"name":"update_plan","arguments":{"plan":[{"step":"check HTTP","status":"in_progress"}]}}}]}),
        ),
        reply(
            json!({"tool_calls":[{"id":"f","function":{"name":"finish_goal","arguments":{"status":"complete","summary":"done","evidence":"could not bind socket"}}}]}),
        ),
    ]);
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_rupi"))
        .current_dir(temp.path())
        .args([
            "--base-url",
            &url,
            "--session-dir",
            "logs",
            "--goal",
            "--json",
            "--max-steps",
            "2",
            "-p",
            "check HTTP",
        ])
        .output()?;
    seen.join().unwrap();
    let lines = String::from_utf8(output.stdout)?;
    let record: Value = serde_json::from_str(lines.lines().last().unwrap())?;
    assert_eq!(record["status"], "blocked", "{lines}");
    assert_eq!(output.status.code(), Some(2));
    assert!(record["answer"].as_str().unwrap().contains("check HTTP"));
    Ok(())
}

#[test]
fn goal_never_cancels_a_running_check_and_reports_success() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let (url, seen) = server(vec![
        models().1,
        reply(
            json!({"tool_calls":[{"id":"s","function":{"name":"bash","arguments":{"command":"sleep 15","background":true}}}]}),
        ),
        reply(
            json!({"tool_calls":[{"id":"f","function":{"name":"finish_goal","arguments":{"status":"complete","summary":"done","evidence":"started"}}}]}),
        ),
    ]);
    let out = Command::new(env!("CARGO_BIN_EXE_rupi"))
        .current_dir(dir.path())
        .args([
            "--base-url",
            &url,
            "--no-log",
            "--access=yolo",
            "--goal",
            "--max-steps",
            "2",
            "-p",
            "verify",
        ])
        .output()?;
    seen.join().unwrap();
    let text = String::from_utf8(out.stdout)?;
    assert_eq!(out.status.code(), Some(2), "{text}");
    assert!(text.contains("background"), "{text}");
    Ok(())
}

#[test]
fn json_edit_retry_can_correct_context_after_a_fresh_read() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("case.txt");
    std::fs::write(&path, "        example\n        old\n")?;
    let mut replies = vec![models().1];
    let mut request = |id: &str, name: &str, args: Value| {
        replies.push(reply(
            json!({"tool_calls":[{"id":id,"function":{"name":name,"arguments":args}}]}),
        ));
    };
    request(
        "bad",
        "edit",
        json!({"path":"case.txt","edits":[
            {"oldText":"    example\n    old","newText":"    example\n    new"}
        ]}),
    );
    request("look", "read", json!({"path":"case.txt"}));
    request(
        "corrected",
        "edit",
        json!({"path":"case.txt","supersedes":"bad","edits":[
            {"oldText":"        example\n        old","newText":"        example\n        new"}
        ]}),
    );
    replies.push(reply(json!({"content":"Corrected."})));
    let (url, seen) = server(replies);
    let out = Command::new(env!("CARGO_BIN_EXE_rupi"))
        .current_dir(dir.path())
        .args([
            "--base-url",
            &url,
            "--no-log",
            "--json",
            "--access=auto",
            "-p",
            "update case.txt",
        ])
        .output()?;
    let requests = seen.join().unwrap();
    let edit = requests[1].1["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["function"]["name"] == "edit")
        .unwrap();
    assert_eq!(
        edit["function"]["parameters"]["properties"]["supersedes"]["type"],
        "string"
    );
    let failure = requests[2].1["messages"]
        .as_array()
        .unwrap()
        .last()
        .unwrap();
    assert!(
        failure["content"]
            .as_str()
            .unwrap()
            .contains(r#""supersedes":"bad""#)
    );
    let text = String::from_utf8(out.stdout)?;
    let rows = text
        .lines()
        .map(serde_json::from_str::<Value>)
        .collect::<Result<Vec<_>, _>>()?;
    assert!(out.status.success(), "{text}");
    assert_eq!(rows[0]["status"], "failed");
    assert_eq!(rows[2]["resolves"], json!(["check-1"]));
    assert_eq!(rows.last().unwrap()["unresolved_tools"], json!([]));
    assert_eq!(
        std::fs::read_to_string(path)?,
        "        example\n        new\n"
    );
    Ok(())
}

#[test]
fn explicit_replacement_clears_the_same_goal_and_json_check() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let mut replies = vec![models().1];
    for (name, args) in [
        ("bash", json!({"command":"test -f verified.txt"})),
        ("write", json!({"path":"verified.txt","content":"ok"})),
        (
            "bash",
            json!({"command":"test -s verified.txt","supersedes":"test -f verified.txt"}),
        ),
        (
            "finish_goal",
            json!({"status":"complete","summary":"verified","evidence":"both passed"}),
        ),
    ] {
        replies.push(reply(
            json!({"tool_calls":[{"id":"x","function":{"name":name,"arguments":args}}]}),
        ));
    }
    let (url, seen) = server(replies);
    let out = Command::new(env!("CARGO_BIN_EXE_rupi"))
        .current_dir(dir.path())
        .args([
            "--base-url",
            &url,
            "--no-log",
            "--json",
            "--access=yolo",
            "--goal",
            "--max-steps",
            "4",
            "-p",
            "verify",
        ])
        .output()?;
    seen.join().unwrap();
    let text = String::from_utf8(out.stdout)?;
    assert!(out.status.success(), "{text}");
    let rows = text
        .lines()
        .map(serde_json::from_str::<Value>)
        .collect::<Result<Vec<Value>, _>>()?;
    assert_eq!(rows[2]["resolves"], json!(["check-1"]));
    assert_eq!(rows.last().unwrap()["completion"], "complete");
    Ok(())
}
