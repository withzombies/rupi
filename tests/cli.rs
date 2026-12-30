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
                .arg(home.path().join(".gitconfig"))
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
