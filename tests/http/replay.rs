use super::*;
use std::process::Command;

#[test]
fn recorded_requests_replay_system_tools_reasoning_and_results_without_running_them()
-> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let logs = dir.path().join("logs");
    let run = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_rupi"))
            .current_dir(dir.path())
            .args(["--session-dir", logs.to_str().unwrap()])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    };
    let response = sse(vec![
        json!({"choices":[{"delta":{"reasoning_content":"use file tools"}}]}),
        json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"w","function":{"name":"write","arguments":"{\"path\":\"marker\",\"content\":\"original\"}"}}]},"finish_reason":"tool_calls"}]}),
        json!({"choices":[],"usage":{"prompt_tokens":123,"prompt_tokens_details":{"cached_tokens":96},"completion_tokens":17}}),
    ]) + "data: [DONE]\n\n";
    let (base, fixture) = server(vec![
        json!({"data":[{"id":"mock"}]}).to_string(),
        response.clone(),
        json!({"choices":[{"message":{"content":"done"}}]}).to_string(),
    ]);
    run(&["--base-url", &base, "--access", "auto", "-p", "make marker"]);
    let sent = fixture.join().unwrap();
    let marker = dir.path().join("marker");
    assert_eq!(std::fs::read_to_string(&marker)?, "original");
    std::fs::write(&marker, "newer")?;
    let records = run(&["--replay-session", "latest"]);
    let frames: Vec<Value> = records
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(frames.len(), 2);
    assert_eq!(frames[0]["request"], sent[1].1);
    assert_eq!(frames[0]["response"], response);
    let db = rusqlite::Connection::open(logs.join("sessions.sqlite3"))?;
    let changed: u64 = db.query_row(
        "SELECT json_extract(data,'$.at_ns') FROM events WHERE kind='operation'
         AND json_extract(data,'$.effect')='file_changed'",
        [],
        |r| r.get(0),
    )?;
    assert!(
        (frames[0]["started_ns"].as_u64().unwrap()..=frames[1]["started_ns"].as_u64().unwrap())
            .contains(&changed)
    );
    let metrics = &frames[0]["metrics"];
    assert_eq!(metrics["cached_tokens"], 96);
    assert_eq!(metrics["queue_us"], 0);
    assert!(
        metrics["first_output_us"].as_u64().unwrap() <= frames[0]["elapsed_us"].as_u64().unwrap()
    );
    assert!(metrics["output_tokens_per_second"].as_f64().unwrap() > 0.0);
    assert!(frames[1]["metrics"].is_object());
    assert!(frames[1]["metrics"]["cached_tokens"].is_null());
    assert!(frames[1]["metrics"]["first_output_us"].is_null());
    assert!(frames[1]["metrics"]["output_tokens_per_second"].is_null());
    assert_eq!(frames[1]["request"], sent[2].1);
    assert_eq!(
        frames[1]["request"]["messages"][2]["reasoning_content"],
        "use file tools"
    );
    assert_eq!(frames[1]["request"]["messages"][3]["role"], "tool");
    let raw = run(&["--replay-session", "latest", "--replay-request", "2"]);
    assert_eq!(serde_json::from_str::<Value>(&raw)?, sent[2].1);
    let (other, receiver) = server(vec![reply(json!({
        "tool_calls": [{"id":"x","function":{"name":"write","arguments":"{}"}}]
    }))]);
    std::fs::write(dir.path().join("candidate.txt"), "new system")?;
    let compared = run(&[
        "--replay-session",
        "latest",
        "--replay-request",
        "2",
        "--replay-system",
        "candidate.txt",
        "--replay-to",
        &other,
    ]);
    let rerun = receiver.join().unwrap();
    let mut expected = sent[2].1.clone();
    expected["messages"][0]["content"] = json!("new system");
    assert_eq!(rerun[0].1, expected);
    assert!(compared.contains("tool_calls"));
    assert_eq!(std::fs::read_to_string(marker)?, "newer");
    assert_eq!(run(&["--replay-session", "latest"]), records);
    Ok(())
}

#[test]
fn recorded_requests_include_failed_attempts_and_partial_streams() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let partial = sse(vec![
        json!({"choices":[{"delta":{"reasoning_content":"partial"}}]}),
    ]);
    let (base, fixture) = status_server(vec![
        (200, json!({"data":[{"id":"mock"}]}).to_string()),
        (503, "busy".into()),
        (200, partial.clone()),
    ]);
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_rupi"))
            .current_dir(dir.path())
            .args(["--session-dir", "logs"])
            .args(args)
            .output()
            .unwrap()
    };
    assert!(
        !run(&["--base-url", &base, "-p", "inspect"])
            .status
            .success()
    );
    fixture.join().unwrap();
    let out = run(&["--replay-session", "latest"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let frames: Vec<Value> = String::from_utf8(out.stdout)?
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    assert_eq!(frames.len(), 2);
    assert_eq!(frames[0]["status"], 503);
    assert_eq!(frames[0]["state"], "retry");
    assert_eq!(frames[1]["state"], "failed");
    assert_eq!(frames[1]["response"], partial);
    assert!(frames[0]["metrics"]["first_output_us"].is_null());
    assert_eq!(frames[1]["metrics"]["queue_us"], 0);
    assert!(frames[1]["metrics"]["first_output_us"].is_number());
    Ok(())
}

#[test]
fn recorded_requests_keep_worker_scope_and_rejections() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let logs = tempfile::tempdir()?;
    let (url, server) = status_server(vec![
        (200, json!({"data":[{"id":"mock"}]}).to_string()),
        (
            200,
            reply(
                json!({"tool_calls":[{"id":"a","function":{"name":"subagent","arguments":{"tasks":[{"name":"audit","task":"check files"}]}}}]}),
            ),
        ),
        (500, "failed on worker".into()),
        (200, reply(json!({"content":"try again"}))),
    ]);
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_rupi"))
            .current_dir(dir.path())
            .arg("--session-dir")
            .arg(logs.path())
            .args(args)
            .output()
            .unwrap()
    };
    let out = run(&[
        "--base-url",
        &url,
        "--swarm",
        "--workers",
        "1",
        "--max-steps",
        "2",
        "-p",
        "review files",
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let actual = server.join().unwrap();
    let replay = run(&["--replay-session", "latest"]);
    let frames: Vec<Value> = String::from_utf8(replay.stdout)?
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    assert_eq!(frames.len(), 3);
    for (i, agent) in ["lead", "audit", "lead"].iter().enumerate() {
        assert_eq!(frames[i]["agent"], *agent);
        assert_eq!(frames[i]["seq"], i + 1);
        assert_eq!(frames[i]["request"], actual[i + 1].1);
    }
    assert_eq!(frames[1]["response"], "failed on worker");
    assert_eq!(frames[1]["status"], 500);
    assert_eq!(frames[1]["state"], "failed");
    Ok(())
}

#[test]
fn recorded_requests_omit_image_bytes_and_reject_inexact_exports() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let photo = root.path().join("photo.png");
    image::RgbaImage::new(9, 6).save(&photo)?;
    let (base, fixture) = server(vec![
        json!({"data":[{"id":"local","input_modalities":["text","image"]}]}).to_string(),
        reply(json!({"content":"done"})),
    ]);
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_rupi"))
            .current_dir(root.path())
            .args(["--session-dir", "logs"])
            .args(args)
            .output()
            .unwrap()
    };
    assert!(
        run(&["--base-url", &base, "--image", "photo.png", "-p", "caption"])
            .status
            .success()
    );
    let sent = fixture.join().unwrap();
    assert!(sent[1].1.to_string().contains(";base64,"));
    let replay = run(&["--replay-session", "latest"]);
    let json: Value = serde_json::from_slice(&replay.stdout)?;
    assert_eq!(json["images_omitted"], 1);
    assert!(!json.to_string().contains(";base64,"));
    let raw = run(&["--replay-session", "latest", "--replay-request", "1"]);
    assert!(!raw.status.success());

    // Even if the first body is replayable, reject this mixed recording
    // before sending anything when a later request needs omitted images.
    let db = rusqlite::Connection::open(root.path().join("logs/sessions.sqlite3"))?;
    db.execute("UPDATE requests SET seq=2", [])?;
    db.execute("INSERT INTO requests(session_id,seq,turn,agent,origin,path,started_ns,body,images_omitted)
                SELECT session_id,1,turn,agent,origin,path,started_ns,json_set(body,'$.messages',json('[]')),0 FROM requests",[])?;
    let (other, receiver) = server(vec!["{}".to_owned()]);
    let out = run(&["--replay-session", "latest", "--replay-to", &other]);
    assert!(String::from_utf8_lossy(&out.stderr).contains("omitted images"));
    assert!(receiver.join().is_err(), "sent the first request");
    Ok(())
}

#[test]
fn recorded_requests_replay_anthropic_system_and_protocol_without_credentials() -> anyhow::Result<()>
{
    let root = tempfile::tempdir()?;
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_rupi"))
            .current_dir(root.path())
            .args(["--session-dir", "logs"])
            .args(args)
            .output()
            .unwrap()
    };
    let answer = sse(vec![
        json!({"type":"message_start","message":{"usage":{"input_tokens":12,"cache_read_input_tokens":42,"cache_creation_input_tokens":8}}}),
        json!({"type":"content_block_delta","delta":{"text":"done"}}),
        json!({"type":"message_delta","usage":{"output_tokens":3}}),
        json!({"type":"message_stop"}),
    ]);
    let (url, original) = server(vec![
        json!({"data":[{"id":"mock"}],"has_more":false}).to_string(),
        answer.clone(),
    ]);
    assert!(
        run(&["--base-url", &url, "--api", "anthropic", "-p", "inspect"])
            .status
            .success()
    );
    let mut expected = original.join().unwrap()[1].1.clone();
    let (url, target) = server(vec![answer.clone()]);
    std::fs::write(root.path().join("candidate.txt"), "try this")?;
    let out = run(&[
        "--replay-session",
        "latest",
        "--replay-request",
        "1",
        "--replay-system",
        "candidate.txt",
        "--replay-to",
        &url,
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let frame: Value = serde_json::from_slice(&out.stdout)?;
    let sent = target.join().unwrap();
    expected["system"] = json!("try this");
    assert_eq!(sent[0].1, expected);
    assert_eq!(frame["candidate"]["response"], answer);
    assert_eq!(frame["usage"]["input_tokens"], 62);
    assert_eq!(frame["metrics"]["cached_tokens"], 42);
    assert!(frame["metrics"]["first_output_us"].is_number());
    let headers = sent[0].0.to_ascii_lowercase();
    assert!(headers.starts_with("post /v1/messages "));
    assert!(headers.contains("anthropic-version: 2023-06-01"));
    assert!(!headers.contains("x-api-key") && !headers.contains("authorization"));
    Ok(())
}

#[test]
fn metadata_is_not_output_and_old_captures_stay_readable() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let logs = dir.path().join("logs");
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_rupi"))
            .current_dir(dir.path())
            .arg("--session-dir")
            .arg(&logs)
            .args(args)
            .output()
            .unwrap()
    };
    let (url, server) = server(vec![
        json!({"data":[{"id":"mock"}]}).to_string(),
        sse(vec![
            json!({"choices":[{"delta":{"role":"assistant","content":""}}]}),
            json!({"choices":[],"usage":{"prompt_tokens_details":{"cached_tokens":0}}}),
        ]),
    ]);
    assert!(!run(&["--base-url", &url, "-p", "inspect"]).status.success());
    server.join().unwrap();
    let export = || serde_json::from_slice::<Value>(&run(&["--replay-session", "latest"]).stdout);
    let frame = export()?;
    assert_eq!(frame["metrics"]["cached_tokens"], 0);
    assert!(frame["metrics"]["first_output_us"].is_null());
    let db = rusqlite::Connection::open(logs.join("sessions.sqlite3"))?;
    db.execute("DROP TABLE request_metrics", [])?;
    let old = export()?;
    assert!(old["metrics"].is_null());
    assert_eq!(old["request"], frame["request"]);
    assert!(db.prepare("SELECT * FROM request_metrics").is_err());
    let (url, fixture) = super::server(vec![
        json!({"data":[{"id":"mock"}]}).to_string(),
        json!({"choices":[{"message":{"content":"done"}}],"usage":{"prompt_tokens_details":{"cached_tokens":33}}}).to_string(),
    ]);
    assert!(run(&["--base-url", &url, "-p", "second"]).status.success());
    fixture.join().unwrap();
    assert_eq!(export()?["metrics"]["cached_tokens"], 33);
    Ok(())
}
