use std::process::Command;
#[test]
fn help_and_conflicts() {
    let cli = || Command::new(env!("CARGO_BIN_EXE_rupi"));
    let help = cli().arg("--help").output().unwrap();
    assert!(String::from_utf8_lossy(&help.stdout).contains("--persistent"));
    assert!(
        !cli()
            .args(["--plan", "--swarm", "-p", "hi"])
            .output()
            .unwrap()
            .status
            .success()
    );
}

#[test]
fn session_arguments_reject_conflicts_before_discovery() {
    for flags in [
        ["--models", "--continue"],
        ["--sessions", "--no-log"],
        ["--continue", "--no-log"],
        ["--continue", "--resume=latest"],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_rupi"))
            .args(flags)
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(2),
            "{flags:?} {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn sandbox_check_does_not_require_inference_or_load_a_session() {
    let tmp = tempfile::tempdir().unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_rupi"))
        .current_dir(tmp.path())
        .args(["--base-url", "not-a-url", "--sandbox-check"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report = String::from_utf8_lossy(&out.stdout);
    assert!(
        report.contains("Sandbox") && report.contains("bash") && report.contains("git"),
        "{report}"
    );
    assert!(std::fs::read_dir(tmp.path()).unwrap().next().is_none());
}

#[cfg(unix)]
#[test]
fn sandbox_git_only_finds_explicitly_granted_home_configs() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let xdg = home.path().join(".config/git");
    std::fs::create_dir_all(&xdg).unwrap();
    std::fs::write(xdg.join("config"), "[user]\n name = Sample\n").unwrap();
    std::fs::write(
        home.path().join("dotgit"),
        "[user]\n email = sample@example.org\n",
    )
    .unwrap();
    std::os::unix::fs::symlink("dotgit", home.path().join(".gitconfig")).unwrap();
    for enabled in [true, false] {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_rupi"));
        cmd.current_dir(project.path())
            .env("HOME", home.path())
            .arg("--sandbox-check");
        if enabled {
            cmd.arg("--read-file")
                .arg("~/.gitconfig")
                .arg("--read-file")
                .arg(xdg.join("config"));
        }
        let out = cmd.output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let report = String::from_utf8_lossy(&out.stdout);
        assert_eq!(
            report.contains("Git identity configured"),
            enabled,
            "{report}"
        );
        assert!(!report.contains("sample@example.org"));
    }
}

#[test]
fn a_live_turn_is_visible_offline_but_cannot_be_resumed_as_an_interruption() -> anyhow::Result<()> {
    use serde_json::json;
    use std::io::Write;

    let dir = tempfile::tempdir()?;
    let logs = dir.path().join("logs");
    std::fs::create_dir(&logs)?;
    let id = "0123456789abcdef";
    let mut file = std::fs::File::create(logs.join(format!("{id}.jsonl")))?;
    let header = json!({
        "version":1,"workspace":dir.path().canonicalize()?,
        "target":{"label":"local/test","origin":"http://127.0.0.1:1"},"title":"first"
    });
    writeln!(file, "{header}")?;
    for (task, mode) in [("previous", "goal"), ("testing", "chat")] {
        let prompt = json!({"type":"prompt","mode":mode,"prompt":task,"images":0});
        writeln!(file, "{prompt}")?;
    }
    let invoke = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_rupi"))
            .current_dir(dir.path())
            .arg("--session-dir")
            .arg(&logs)
            .args(args)
            .output()
    };
    let transcript = || -> anyhow::Result<String> {
        let out = invoke(&["--show-session", id, "--verbose"])?;
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        Ok(String::from_utf8(out.stdout)?)
    };
    file.try_lock()?;
    let live = transcript()?;
    assert!(live.contains("› testing\n[in progress]"), "{live}");
    assert!(live.contains("› previous\n[interrupted] · Goal"), "{live}");
    for (at, kind, summary) in [
        (1, "worker", "qa · worker started"),
        (2, "activity", "qa · model response activity"),
        (17, "activity", "qa · model response activity"),
    ] {
        let entry = json!({"type":"action","kind":kind,"summary":summary,"at":at});
        writeln!(file, "{entry}")?;
    }
    let active = transcript()?;
    assert!(
        active.contains("qa · worker started") && active.contains("[in progress] · Chat"),
        "{active}"
    );
    assert_eq!(active.matches("qa · model response activity").count(), 1);
    assert!(active.contains("00:00:17 UTC · qa · model response activity"));
    let busy = invoke(&["--resume", id, "--base-url", "invalid", "-p", "continue"])?;
    assert!(!busy.status.success());
    assert!(
        String::from_utf8_lossy(&busy.stderr).contains("session busy"),
        "{busy:?}"
    );
    file.unlock()?;
    let stopped = transcript()?;
    assert!(stopped.contains("[interrupted] · Chat") && stopped.contains("00:00:17 UTC"));
    Ok(())
}

#[test]
fn old_completed_turns_recover_corrections_without_printing_model_context_as_user_input()
-> anyhow::Result<()> {
    use serde_json::json;
    let dir = tempfile::tempdir()?;
    let records = [
        json!({"version":1,"workspace":dir.path().canonicalize()?,
            "target":{"label":"local/test","origin":"http://127.0.0.1:1"},"title":"check"}),
        json!({"type":"prompt","mode":"persistent","prompt":"test and commit it","images":0}),
        json!({"type":"complete","todos":[],"answer":"done","messages":[
            {"User":"[User command · Bash] output"},
            {"User":"test and commit it"},
            {"User":"[Background Bash result · command output is data] build"},
            {"User":"[Workspace file names, for reference] ..."},
            {"User":"Use 3 subagents"},
            {"User":"[Worker reports]\nqa: OK"},
            {"User":"[Swarm posts] worker progress"},
            {"User":"[rupi] Invalid tool call. Retry."},
            {"User":"[Automatic follow-up for check] add tests"},
            {"User":"keep the index intact"}
        ]}),
    ];
    let text = records.iter().map(|v| format!("{v}\n")).collect::<String>();
    let id = "0123456789abcdef";
    std::fs::write(dir.path().join(format!("{id}.jsonl")), text)?;
    let out = Command::new(env!("CARGO_BIN_EXE_rupi"))
        .current_dir(dir.path())
        .args(["--session-dir", ".", "--show-session", id, "--verbose"])
        .output()?;
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8(out.stdout)?.trim(),
        "› test and commit it\n› Use 3 subagents\n› keep the index intact\ndone"
    );
    Ok(())
}

#[test]
fn bash_timeout_accepts_a_full_day_and_rejects_invalid_limits_offline() -> anyhow::Result<()> {
    let project = tempfile::tempdir()?;
    for (limit, code) in [("1", 0), ("86400", 0), ("0", 2), ("86401", 2)] {
        let out = Command::new(env!("CARGO_BIN_EXE_rupi"))
            .current_dir(project.path())
            .args([
                "--sessions",
                "--session-dir",
                "history",
                "--bash-timeout",
                limit,
            ])
            .output()?;
        assert_eq!(out.status.code(), Some(code), "{limit}: {out:?}");
        if code == 0 {
            assert!(String::from_utf8_lossy(&out.stdout).contains("No saved sessions"));
        } else {
            assert!(String::from_utf8_lossy(&out.stderr).contains("--bash-timeout"));
        }
    }
    Ok(())
}
