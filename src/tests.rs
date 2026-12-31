use super::*;

#[test]
fn workflow_needs_a_shared_swarm_and_can_persist() {
    let parse = |args: &[&str]| Cli::try_parse_from(["rupi", "--workflow"].iter().chain(args));
    assert_eq!(parse(&[]).unwrap().mode(), Mode::Swarm);
    assert_eq!(
        parse(&["--persistent"]).unwrap().mode(),
        Mode::PersistentSwarm
    );
    for flag in ["--plan", "--goal", "--reviewed", "--worker-worktrees"] {
        assert!(parse(&[flag]).is_err(), "{flag}");
    }
}

#[test]
fn web_key_is_never_parsed_as_the_prompt() {
    let cli = Cli::try_parse_from([
        "rupi",
        "--base-url",
        "http://127.0.0.1:8080/v1",
        "--web",
        "test-exa-key",
    ])
    .unwrap();
    assert!(cli.prompt.is_empty());
    let cli = Cli::try_parse_from(["rupi", "--web", "--", "look up this topic"]).unwrap();
    assert_eq!(cli.prompt, ["look up this topic"]);
}

#[test]
fn empty_grant_flags_never_resolve_to_the_workspace_itself() {
    for flag in ["--read-file", "--read-dir", "--add-dir", "--toolchain"] {
        assert!(Cli::try_parse_from(["rupi", flag, ""]).is_err(), "{flag}");
    }
}
