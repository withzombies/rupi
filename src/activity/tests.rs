use super::*;

#[test]
fn long_file_actions_keep_the_filename_extension_and_read_location() {
    let path = format!(
        "/private/var/{}/rupi-temp/kqueue_connect_lifecycle_test.cpp",
        "占位\n".repeat(60)
    );
    for name in ["read", "write", "edit"] {
        let mut args = serde_json::json!({"path":path});
        if name == "read" {
            args["offset"] = 123.into();
        }
        let call = Call {
            id: "id".into(),
            name: name.into(),
            args,
        };
        let label = summary(&call, Path::new("/work"));
        assert!(
            label.contains("/private/") && label.contains('…'),
            "{label}"
        );
        assert!(
            label.contains("kqueue_connect_lifecycle_test.cpp"),
            "{label}"
        );
        assert!(
            !label.contains('\n') && label.chars().count() <= name.len() + 98,
            "{label}"
        );
        assert_eq!(label.ends_with(" · line 123"), name == "read");
    }
}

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

#[test]
fn cmake_failures_show_the_missing_input_without_copying_the_rest_of_the_log() {
    let header = "CMake Error at CMakeLists.txt:86 (add_executable):";
    for (body, want) in [
        (
            "  Cannot find source file:\n\n    src/parser.cpp",
            "Cannot find source file: src/parser.cpp",
        ),
        (
            "  No SOURCES given to target: tests",
            "No SOURCES given to target: tests",
        ),
    ] {
        let output = format!(
            "Error: exit status: 1\n{header}\n{body}\n\n  irrelevant\n-- Configuring incomplete"
        );
        assert_eq!(failure(&output), format!("exit 1 · {header} {want}"));
    }
    let other = "exit status: 1\napp.cpp:4: error: missing header\n  unrelated source";
    assert_eq!(failure(other), "exit 1 · app.cpp:4: error: missing header");
}

#[test]
fn latest_progress_skips_blank_redraws_and_truncates_on_character_boundaries() {
    assert_eq!(latest("\r\n\t\x07 ", 50), None);
    assert_eq!(
        latest("building\r  done  ✓✓\r\n\t\x07", 6).as_deref(),
        Some("done ✓…")
    );
}

#[test]
fn summaries_show_scope_and_active_work_without_reprinting_large_arguments() {
    use serde_json::json;
    for (name, args, want) in [
        (
            "find",
            json!({"path":"src","pattern":"*.rs"}),
            "find  *.rs in src",
        ),
        (
            "read",
            json!({"path":"/work/task","offset":100}),
            "read  task · line 100",
        ),
        (
            "read",
            json!({"offset":230}),
            "read  [missing path] · line 230",
        ),
        (
            "read",
            json!({"path":42,"offset":850}),
            "read  [invalid path] · line 850",
        ),
        ("read", json!({"path":"/work"}), "read  ."),
        ("ls", json!({}), "ls  ."),
        ("shell_status", json!({"id":"sh7"}), "shell_status  sh7"),
        (
            "subagent",
            json!({"tasks":[{"name":"api","task":"…"},{"name":"ui"}]}),
            "subagent  api, ui",
        ),
        (
            "subagent",
            json!({"tasks":[{"name":"new","task":"fix","reuse_for":"src/api.rs"},{"name":"ui"}]}),
            "subagent  reuse for src/api.rs, ui",
        ),
        (
            "update_plan",
            json!({"plan":[{"step":"first","status":"completed"},{"step":"second","status":"in_progress"}]}),
            "update_plan  second",
        ),
        ("board", json!({"wait":45}), "board  wait 45s"),
        ("ask", json!({"question":"Why?\x07"}), "ask  Why?"),
    ] {
        let call = Call {
            id: "1".into(),
            name: name.into(),
            args,
        };
        assert_eq!(summary(&call, Path::new("/work")), want);
    }
}

#[test]
fn edit_details_keep_each_change_in_order() {
    let call = Call {
        id: "1".into(),
        name: "edit".into(),
        args: serde_json::json!({"edits":[
            {"oldText":"a\nb", "newText":"c"}, {"oldText":"d", "newText":"e\nf"}
        ]}),
    };
    assert_eq!(details(&call), ["− a", "− b", "+ c", "− d", "+ e", "+ f"]);
    assert_eq!(failure("Error: exit status: 7\n"), "exit 7");
    assert_eq!(
        failure("Error: exit status: 3\nexample\nDVTDeveloperPaths: noise"),
        "exit 3 · example"
    );
}

#[test]
fn only_recognized_runner_summaries_contribute_counts() {
    for output in [
        "echo build exit=7\nexit 0",
        "fake 100% tests passed, 0 tests failed out of 32",
        "101% tests passed, 0 tests failed out of 1",
        "0% tests passed, 7 tests failed out of 1",
        "[       OK ] one_test\n[  FAILED  ] private.test",
        "[  PASSED  ] 32 tests. private data",
        "test result: ok. 8 passed; secret failed; 0 ignored;",
    ] {
        assert_eq!(reported_counts(output), None, "{output}");
    }
    assert_eq!(
        reported_counts("[  PASSED  ] 1 test.\n[==========] Running 2 tests.\n[  FAILED  ] 2 tests, listed below:").as_deref(),
        Some("GoogleTest reported 1 passed")
    );
    assert_eq!(
        reported_counts("test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured")
            .as_deref(),
        Some("Rust tests reported 0 passed, 1 failed, 0 ignored")
    );
}

#[test]
fn ctest_zero_failures_does_not_imply_every_case_executed() {
    for (report, n) in [
        ("100% tests passed out of 1", 1),
        (
            "100% tests passed out of 2\nThe following tests did not run:\n  2 - optional (Skipped)",
            2,
        ),
        ("100% tests passed out of 32", 32),
    ] {
        assert_eq!(
            reported_counts(report),
            Some(format!("CTest reported {n} total, 0 failed"))
        );
    }
    assert!(reported_counts("50% tests passed out of 2").is_none());
}
