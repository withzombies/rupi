use super::*;

#[test]
fn tool_and_failure_previews_keep_the_actionable_part() {
    let root = Path::new("/work/repo");
    let call = |name: &str, args| Call {
        id: "id".into(),
        name: name.into(),
        args,
    };
    assert_eq!(
        summary(
            &call("read", serde_json::json!({"path":"/work/repo/src/io.cpp"})),
            root
        ),
        "read  src/io.cpp"
    );
    assert_eq!(
        summary(
            &call(
                "grep",
                serde_json::json!({"path":"/work/repo","pattern":"main"})
            ),
            root
        ),
        "grep  main"
    );
    assert_eq!(
        summary(
            &call(
                "bash",
                serde_json::json!({"command":"cd /work/repo && git status"})
            ),
            root
        ),
        "bash  git status"
    );
    assert_eq!(
        summary(
            &call("write", serde_json::json!({"path":"/work/repo2/x"})),
            root
        ),
        "write  /work/repo2/x"
    );
    let mut content =
        "Error: exit status: 2\nDVTFilePathFSEvents: Failed to start fs event stream.\n".to_owned();
    content.push_str(&"building\n".repeat(700));
    content.push_str("src/lib.cpp:55: error: missing symbol\nmake: *** [build] Error 2\n");
    let error = failure(&content);
    assert!(error.contains("exit 2") && error.contains("missing symbol") && !error.contains("DVT"));
    let lines = excerpt(&content);
    assert!(lines.iter().any(|s| s.contains("missing symbol")) && lines.len() < 160);
}
