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
