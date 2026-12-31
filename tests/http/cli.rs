use super::*;

#[test]
fn cli_ignores_disk_and_env_and_checks_model_before_inference() {
    let d = tempfile::tempdir().unwrap();
    std::fs::create_dir(d.path().join(".rupi")).unwrap();
    std::fs::write(d.path().join(".rupi/models.json"), "invalid").unwrap();
    let (url, h) = server(vec![
        json!({"data":[{"id":"actual","context_length":32768}]}).to_string(),
    ]);
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_rupi"))
        .env("HOME", d.path())
        .env("RUPI_MODEL", "wrong")
        .env("OPENAI_API_KEY", "unused")
        .args(["--base-url", &url, "--model", "absent", "-p", "hi"])
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&output.stderr).contains("unknown model"));
    let req = h.join().unwrap();
    assert!(req[0].0.starts_with("GET /v1/models "));
    assert!(!req[0].0.contains("unused"));
}

#[test]
fn print_mode_executes_only_advertised_tools() {
    for access in ["read", "write"] {
        let dir = tempfile::tempdir().unwrap();
        let (url,h)=server(vec![
json!({"data":[{"id":"small"}]}).to_string(),
json!({"choices":[{"message":{"tool_calls":[{"id":"a","function":{"name":"write","arguments":{"path":"out","content":"hello"}}}]}}]}).to_string(),
json!({"choices":[{"message":{"content":"ok"}}]}).to_string()
]);
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_rupi"))
            .current_dir(dir.path())
            .args([
                "--base-url",
                &url,
                "--access",
                access,
                "--no-stream",
                "-p",
                "hi",
            ])
            .output()
            .unwrap();
        assert!(output.status.success(), "{:?}", output);
        assert_eq!(output.stdout, b"ok\n");
        assert_eq!(dir.path().join("out").exists(), access == "write");
        let requests = h.join().unwrap();
        let v = &requests[1].1;
        assert_eq!(v["model"], "small");
        assert_eq!(v["stream"], false);
        assert!(
            !v["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t["function"]["name"] == "bash")
        );
        assert_eq!(requests[2].1["messages"][3]["tool_call_id"], "a");
    }
}
#[cfg(feature = "cli")]
#[test]
fn cli_uses_host_git_and_environment_unless_sandbox_is_requested() {
    for sandbox in [false, true] {
        let home = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        std::fs::write(
            home.path().join(".gitconfig"),
            "[user]\n name = HostFixture\n",
        )
        .unwrap();
        let command = r#"printf '%s ' "${RUPI_TEST_SCOPE:-isolated}"; git config --global --get user.name || echo missing"#;
        let (url, server) = server(vec![
            json!({"data":[{"id":"fixture"}]}).to_string(),
            json!({"choices":[{"message":{"tool_calls":[{"id":"check","function":{
                "name":"bash","arguments":json!({"command":command}).to_string()
            }}]}}]})
            .to_string(),
            json!({"choices":[{"message":{"content":"done"}}]}).to_string(),
        ]);
        let mut cli = std::process::Command::new(env!("CARGO_BIN_EXE_rupi"));
        cli.current_dir(project.path())
            .env("HOME", home.path())
            .env("RUPI_TEST_SCOPE", "host")
            .env_remove("GIT_CONFIG_GLOBAL")
            .env_remove("BASH_ENV")
            .args([
                "--base-url",
                &url,
                "--access",
                "yolo",
                "--no-log",
                "-p",
                "check",
            ]);
        if sandbox {
            cli.arg("--sandbox");
        }
        let output = cli.output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let requests = server.join().unwrap();
        let result = requests[2].1["messages"]
            .as_array()
            .unwrap()
            .last()
            .unwrap();
        assert_eq!(
            result["content"].as_str().unwrap().trim(),
            if sandbox {
                "isolated missing"
            } else {
                "host HostFixture"
            }
        );
    }
}

#[test]
fn json_cli_distinguishes_blocked_rejected_and_recovered_runs() {
    let d = tempfile::tempdir().unwrap();
    let tool = |id: &str, name: &str, args: Value| {
        json!({"choices":[{"message":{"tool_calls":[{"id":id,"function":{"name":name,"arguments":args.to_string()}}]}}]}).to_string()
    };
    let answer = json!({"choices":[{"message":{"content":"done"}}]}).to_string();
    for (flag, code, status, replies) in [
        (
            "--goal",
            2,
            "blocked",
            vec![tool(
                "a",
                "finish_goal",
                json!({"status":"blocked","summary":"no access","evidence":"missing"}),
            )],
        ),
        (
            "--access=read",
            1,
            "failed",
            vec![
                tool("b", "write", json!({"path":"foo","content":"oops"})),
                answer.clone(),
            ],
        ),
        (
            "--access=yolo",
            1,
            "failed",
            vec![
                tool("a", "bash", json!({"command":"exit 7"})),
                tool("b", "bash", json!({"command":"pwd"})),
                answer.clone(),
            ],
        ),
        (
            "--access=yolo",
            0,
            "completed",
            vec![
                tool("c", "bash", json!({"command":"test -f ready"})),
                tool("fix", "bash", json!({"command":"touch ready"})),
                tool("d", "bash", json!({"command":"test -f ready"})),
                answer,
            ],
        ),
    ] {
        let mut responses = vec![json!({"data":[{"id":"mock"}]}).to_string()];
        responses.extend(replies);
        let (url, h) = server(responses);
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_rupi"))
            .current_dir(d.path())
            .args([
                "--base-url",
                &url,
                "--no-stream",
                "--json",
                flag,
                "-p",
                "test",
            ])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(code), "{out:?}");
        let events = String::from_utf8(out.stdout)
            .unwrap()
            .lines()
            .map(|s| serde_json::from_str::<Value>(s).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(events[0]["type"], "tool_result");
        if status == "completed" {
            assert_eq!(events[2]["resolves"][0], events[0]["check_id"]);
        }
        assert_eq!(events.last().unwrap()["status"], status);
        h.join().unwrap();
    }
    assert!(!d.path().join("foo").exists());
}

#[test]
fn image_only_invocations_use_the_same_caption_with_empty_stdin_or_print() -> anyhow::Result<()> {
    let project = tempfile::tempdir()?;
    let photo = project.path().join("picture.png");
    image::RgbaImage::new(8, 6).save(&photo)?;
    for args in [&[][..], &["-p", ""][..]] {
        let (url, provider) = server(vec![
            json!({"data":[{"id":"local","input_modalities":["text","image"]}]}).to_string(),
            reply(json!({"content":"picture received"})),
        ]);
        let result = std::process::Command::new(env!("CARGO_BIN_EXE_rupi"))
            .current_dir(project.path())
            .args(["--base-url", &url, "--no-log", "--no-stream", "--image"])
            .arg(&photo)
            .args(args)
            .output()?;
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let requests = provider.join().unwrap();
        let blocks = &requests[1].1["messages"]
            .as_array()
            .unwrap()
            .last()
            .unwrap()["content"];
        assert!(
            blocks[0]["text"]
                .as_str()
                .unwrap()
                .ends_with("Describe the attached images.")
        );
        assert_eq!(blocks[1]["type"], "image_url");
    }
    Ok(())
}

#[test]
fn persistent_can_run_on_a_swarm_and_honors_a_user_limit_without_a_reviewer() -> anyhow::Result<()>
{
    let dir = tempfile::tempdir()?;
    let (url, provider) = server(vec![
        json!({"data":[{"id":"mock"}]}).to_string(),
        reply(
            json!({"tool_calls":[{"id":"s","function":{"name":"subagent","arguments":{"tasks":[{"name":"dev","task":"check"}]}}}]}),
        ),
        reply(json!({"content":"Worker report."})),
        reply(json!({"content":"Combined report."})),
    ]);
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_rupi"))
        .current_dir(dir.path())
        .args([
            "--base-url",
            &url,
            "--no-stream",
            "--no-log",
            "--swarm",
            "--persistent",
            "--workers",
            "1",
            "--max-steps",
            "2",
            "-p",
            "check this",
        ])
        .output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("Combined report."));
    assert_eq!(provider.join().unwrap().len(), 4);
    Ok(())
}

#[test]
fn a_declined_persistent_stop_is_neither_a_failure_nor_a_blocked_exit() -> anyhow::Result<()> {
    let workspace = tempfile::tempdir()?;
    let tool = |id, name, args| {
        reply(json!({"tool_calls":[
            {"id":id,"function":{"name":name,"arguments":args}}
        ]}))
    };
    let (url, provider) = server(vec![
        json!({"data":[{"id":"mock"}]}).to_string(),
        tool(
            "first",
            "write",
            json!({"path":"feature","content":"works"}),
        ),
        tool(
            "stop",
            "finish_persistent",
            json!({
                "status":"blocked","summary":"Tests passed","evidence":"Missing Linux VM",
                "alternatives":"No local Linux support"
            }),
        ),
        tool(
            "next",
            "write",
            json!({"path":"regression","content":"verified"}),
        ),
        reply(json!({"content":"Reached the configured step limit"})),
    ]);
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_rupi"))
        .current_dir(workspace.path())
        .args([
            "--base-url",
            &url,
            "--no-stream",
            "--no-log",
            "--json",
            "--access=auto",
            "--persistent",
            "--max-steps",
            "4",
            "-p",
            "improve the project",
        ])
        .output()?;
    let stdout = String::from_utf8(output.stdout)?;
    assert_eq!(output.status.code(), Some(0), "{stdout}");
    let status: Value = serde_json::from_str(stdout.lines().last().unwrap())?;
    assert_eq!(status["status"], "completed");
    assert_eq!(status["answer"], "Reached the configured step limit");
    let stop: Value = serde_json::from_str(stdout.lines().nth(1).unwrap())?;
    assert_eq!(stop["decision"], "continue");
    assert!(status.get("completion").unwrap().is_null());
    assert_eq!(
        std::fs::read_to_string(workspace.path().join("regression"))?,
        "verified"
    );
    let requests = provider.join().unwrap();
    assert!(requests[3].1["messages"].to_string().contains("regression"));
    assert!(requests[4].1.get("tools").is_none());
    Ok(())
}

#[test]
fn persistent_blockers_have_a_distinct_exit_status_in_text_and_json() -> anyhow::Result<()> {
    for json in [false, true] {
        let dir = tempfile::tempdir()?;
        let (url, provider) = server(vec![
            json!({"data":[{"id":"mock"}]}).to_string(),
            reply(
                json!({"tool_calls":[{"id":"list","function":{"name":"ls","arguments":{"path":"."}}}]}),
            ),
            reply(
                json!({"tool_calls":[{"id":"end","function":{"name":"finish_persistent","arguments":{
                    "status":"blocked","summary":"Need a project","evidence":"No files present","alternatives":"No alternate project specified"
                }}}]}),
            ),
        ]);
        let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_rupi"));
        if json {
            cmd.arg("--json");
        }
        let output = cmd
            .current_dir(dir.path())
            .args([
                "--base-url",
                &url,
                "--no-stream",
                "--no-log",
                "--persistent",
                "-p",
                "improve the project",
            ])
            .output()?;
        let stdout = String::from_utf8(output.stdout)?;
        assert_eq!(output.status.code(), Some(2), "{stdout}");
        if json {
            let record: Value = serde_json::from_str(stdout.lines().last().unwrap())?;
            assert_eq!(record["status"], "blocked");
            let stop: Value = serde_json::from_str(stdout.lines().nth(1).unwrap())?;
            assert_eq!(stop["decision"], json!({"stop":"blocked"}));
            assert_eq!(record["completion"], "blocked");
            assert!(
                record["answer"]
                    .as_str()
                    .unwrap()
                    .contains("No files present")
            );
        } else {
            assert!(stdout.contains("No files present"), "{stdout}");
        }
        assert_eq!(provider.join().unwrap().len(), 3);
    }
    Ok(())
}

#[test]
fn verbose_reviewed_runs_explain_why_they_stopped_without_polluting_json() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let (url, provider) = server(vec![
        json!({"data":[{"id":"mock"}]}).to_string(),
        reply(json!({"content":"The checks pass."})),
        reply(
            json!({"tool_calls":[{"id":"s","function":{"name":"stop","arguments":{"status":"complete","reason":"No further action needed"}}}]}),
        ),
    ]);
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_rupi"))
        .current_dir(dir.path())
        .args([
            "--base-url",
            &url,
            "--no-stream",
            "--reviewed",
            "--json",
            "--verbose",
            "-p",
            "check this",
        ])
        .output()?;
    let progress = String::from_utf8(output.stderr)?;
    assert!(output.status.success(), "{progress}");
    let record: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(record["status"], "completed");
    assert!(
        progress.contains("reviewing") && progress.contains("No further action needed"),
        "{progress}"
    );
    assert_eq!(provider.join().unwrap().len(), 3);
    Ok(())
}

#[test]
fn the_bash_timeout_flag_reaches_the_provider_even_above_ten_minutes() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    for (args, ceiling) in [(&[][..], 86_400), (&["--bash-timeout", "1800"][..], 1800)] {
        let (base, provider) = server(vec![
            json!({"data":[{"id":"fixture"}]}).to_string(),
            reply(json!({"content":"done"})),
        ]);
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_rupi"))
            .current_dir(root.path())
            .args(["--base-url", &base, "--access", "yolo", "--no-log"])
            .args(args)
            .args(["-p", "test"])
            .output()?;
        assert!(output.status.success(), "{output:?}");
        let requests = provider.join().unwrap();
        let bash = requests[1].1["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| &tool["function"])
            .find(|tool| tool["name"] == "bash")
            .unwrap();
        assert_eq!(
            bash["parameters"]["properties"]["timeout"]["maximum"],
            ceiling
        );
    }
    Ok(())
}
