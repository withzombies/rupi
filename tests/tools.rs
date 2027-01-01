use rupi::tools::{Workspace, definitions};
use serde_json::json;
use std::fs;

#[tokio::test]
async fn edit_shows_resulting_lines_with_new_numbers_and_surrounding_values() {
    let d = tempfile::tempdir().unwrap();
    let w = Workspace::new(d.path()).unwrap();
    fs::write(
        d.path().join("fee"),
        "α\nfee\nif cents > 5000:\n  return 0\n",
    )
    .unwrap();
    let outcome = w
        .execute(
            "edit",
            &json!({"path":"fee","edits":[
                {"oldText":">","newText":">="},
                {"oldText":"α\nfee","newText":"α\n# domestic\nfee"}
            ]}),
        )
        .await
        .unwrap();
    assert!(outcome.starts_with("Wrote "), "{outcome}");
    assert!(outcome.contains("2 | # domestic"), "{outcome}");
    assert!(outcome.contains("4 | if cents >= 5000:"), "{outcome}");
    assert!(!outcome.contains("1 | α"));

    let huge = format!("{}WAS{}", "🧪".repeat(3000), "✔".repeat(3000));
    fs::write(d.path().join("wide"), &huge).unwrap();
    let outcome = w
        .execute(
            "edit",
            &json!({"path":"wide","oldText":"WAS","newText":"NOW"}),
        )
        .await
        .unwrap();
    assert!(outcome.contains("NOW") && outcome.len() < 512, "{outcome}");
    assert_eq!(
        fs::read_to_string(d.path().join("wide")).unwrap(),
        huge.replace("WAS", "NOW")
    );
}

#[tokio::test]
async fn edit_does_not_claim_to_have_written_identical_content() {
    let d = tempfile::tempdir().unwrap();
    let w = Workspace::new(d.path()).unwrap();
    fs::write(d.path().join("fee"), "cents > 5000\n").unwrap();
    let args = json!({"path":"fee","oldText":"5000","newText":"5000"});
    assert!(w.preview("edit", &args).is_err());
    let error = w.execute("edit", &args).await.unwrap_err().to_string();
    assert!(error.contains("unchanged"), "{error}");
    assert_eq!(
        fs::read_to_string(d.path().join("fee")).unwrap(),
        "cents > 5000\n"
    );
}

#[tokio::test]
async fn file_errors_explain_which_path_to_create() {
    let d = tempfile::tempdir().unwrap();
    let w = Workspace::new(d.path()).unwrap();
    for name in ["read", "edit"] {
        let error = w
            .execute(name, &json!({"path":"missing/file.cpp"}))
            .await
            .unwrap_err();
        let error = format!("{error:#}");
        assert!(
            error.contains("missing/file.cpp")
                && error.contains("write")
                && !error.contains("os error 2"),
            "{error}"
        );
    }
}

async fn rejected_edit(src: &str, edits: serde_json::Value) -> String {
    let d = tempfile::tempdir().unwrap();
    let w = Workspace::new(d.path()).unwrap();
    fs::write(d.path().join("shared"), src).unwrap();
    let args = json!({"path":"shared","edits":edits});
    let preview = w.preview("edit", &args).err().unwrap().to_string();
    let apply = w.execute("edit", &args).await.unwrap_err().to_string();
    assert_eq!(preview, apply);
    assert_eq!(fs::read_to_string(d.path().join("shared")).unwrap(), src);
    apply
}

#[tokio::test]
async fn ambiguous_edits_detect_overlapping_matches_on_the_same_line() {
    let error = rejected_edit(
        "start\nAAA\nend\n",
        json!([
            {"oldText":"start","newText":"begin"},
            {"oldText":"AA","newText":"B"}
        ]),
    )
    .await;
    assert!(
        error.contains("edit 2")
            && error.contains("unique")
            && error.contains("surrounding")
            && error.contains("line 2"),
        "{error}"
    );
}

#[tokio::test]
async fn a_missing_edit_locates_an_exact_unique_replacement_without_claiming_success() {
    let error = rejected_edit(
        "α\r\nheading\r\nassert(\"\\u2003\")\r\nnext\r\n",
        json!([
            {"oldText":"heading","newText":"one\ntwo\nthree"},
            {"oldText":"assert(\"\\u200b\")\r\nnext","newText":"assert(\"\\u2003\")\r\nnext"}
        ]),
    )
    .await;
    assert!(
        error.contains("edit 2 oldText missing")
            && error.contains("newText")
            && error.contains("line 3")
            && error.contains("Nothing written")
            && !error.contains("assert("),
        "{error}"
    );

    // Do not single out a position for deletions, absent replacements,
    // or repeated text, including overlapping matches.
    for new in ["", "absent", "head", "aa"] {
        let error = rejected_edit(
            "head\nhead\naaa",
            json!([{"oldText":"missing", "newText":new}]),
        )
        .await;
        assert!(
            error.contains("oldText missing") && !error.contains("newText"),
            "{error}"
        );
    }
}

#[tokio::test]
async fn ambiguous_edits_locate_the_first_and_last_match_in_the_original_file() {
    let apply = rejected_edit(
        "α\r\nA λ\r\nend\r\nB λ\r\nend\r\nC λ\r\nend\r\n",
        json!([
            {"oldText":"α","newText":"more\nlines"},
            {"oldText":"λ\r\nend","newText":"done"}
        ]),
    )
    .await;
    assert!(
        apply.contains("edit 2") && apply.contains("line 2") && apply.contains("line 6"),
        "{apply}"
    );
}

#[tokio::test]
async fn overlapping_edits_report_request_numbers_and_only_the_shared_original_lines() {
    let error = rejected_edit(
        "header\r\nα first\r\nλ second\r\nδ third\r\nβ last",
        json!([
            {"oldText":"λ second\r\nδ third\r\nβ","newText":"tail"},
            {"oldText":"header","newText":"two\nlines"},
            {"oldText":"α first\r\nλ second\r\nδ third\r\n","newText":"head"}
        ]),
    )
    .await;
    assert!(
        error.contains("edits 1 and 3 overlap on lines 3–4"),
        "{error}"
    );
    assert!(
        error.contains("Nothing written")
            && error.contains("original file")
            && error.contains("Merge")
            && error.contains("separate calls"),
        "{error}"
    );
}

#[tokio::test]
async fn overlapping_edits_locate_nested_identical_and_newline_only_intersections() {
    for (left, right) in [
        ("one\ntwo\nthree", "wo"),
        ("two", "two"),
        ("two\n", "\nthree"),
    ] {
        let error = rejected_edit(
            "one\ntwo\nthree",
            json!([
                {"oldText":left,"newText":"merged"},
                {"oldText":right,"newText":"!"}
            ]),
        )
        .await;
        assert!(
            error.contains("edits 1 and 2 overlap on line 2."),
            "{error}"
        );
    }
}

#[tokio::test]
async fn pi_surface_and_atomic_edits() {
    let d = tempfile::tempdir().unwrap();
    let w = Workspace::new(d.path()).unwrap();
    let defs = definitions(true);
    assert_eq!(
        defs.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(),
        ["read", "bash", "edit", "write", "grep", "find", "ls"]
    );
    assert_eq!(defs[2].schema["required"], json!(["path", "edits"]));
    w.execute(
        "write",
        &json!({"path":"src/a","content":"one\ntwo\nthree"}),
    )
    .await
    .unwrap();
    w.execute("edit",&json!({"path":"src/a","edits":[{"oldText":"one","newText":"two"},{"oldText":"two","newText":"NEW"}]})).await.unwrap();
    assert_eq!(
        w.execute("read", &json!({"path":"src/a","offset":2,"limit":1}))
            .await
            .unwrap(),
        "NEW\n[continue with offset=3]"
    );
    w.execute(
        "edit",
        &json!({"path":"src/a","oldText":"NEW","newText":"two"}),
    )
    .await
    .unwrap();
    assert!(
        w.execute(
            "edit",
            &json!({"path":"src/a","oldText":"two","newText":"x"})
        )
        .await
        .is_err()
    );
    assert_eq!(
        w.execute("find", &json!({"pattern":"a"})).await.unwrap(),
        "src/a"
    );
    assert!(
        w.execute(
            "grep",
            &json!({"pattern":"THR","ignoreCase":true,"glob":"src/*"})
        )
        .await
        .unwrap()
        .contains("src/a:3: three")
    );
    assert_eq!(w.execute("ls", &json!({})).await.unwrap(), "src/");
}
#[tokio::test]
async fn reject_escape_and_ambiguous_inputs() {
    let d = tempfile::tempdir().unwrap();
    let root = d.path().join("root");
    fs::create_dir(&root).unwrap();
    std::os::unix::fs::symlink(d.path(), root.join("up")).unwrap();
    let w = Workspace::new(root).unwrap();
    for path in ["../escape", "up/escape", "up/sub/escape"] {
        assert!(
            w.execute("write", &json!({"path":path,"content":"bad"}))
                .await
                .is_err()
        );
    }
    assert!(!d.path().join("sub").exists());
    assert!(w.execute("ls", &json!({"path":"up"})).await.is_err());
    assert!(
        w.execute("bash", &json!({"command":"exit 9"}))
            .await
            .is_err()
    );
    assert_eq!(
        w.execute("bash", &json!({"command":"printf ok"}))
            .await
            .unwrap(),
        "ok"
    );
}
#[tokio::test]
async fn completed_shell_does_not_wait_on_inherited_pipes() {
    let d = tempfile::tempdir().unwrap();
    let w = Workspace::new(d.path()).unwrap();
    // A helper inherited both pipes. The command itself finished successfully.
    let output = tokio::time::timeout(
        std::time::Duration::from_secs(4),
        w.execute(
            "bash",
            &json!({"command":"sleep 15 & printf built; printf ' and checked' >&2","timeout":2}),
        ),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(output, "built and checked");
}

#[tokio::test]
async fn shell_reports_the_process_status_even_if_a_build_log_says_otherwise() {
    let dir = tempfile::tempdir().unwrap();
    let w = Workspace::new(dir.path()).unwrap();
    let pipeline = r#"set -o pipefail; (exit 7) | tail -30; status=$?; echo "build exit=$status""#;
    let output = w.run_bash(pipeline, |_| {}).await.unwrap();
    assert_eq!(output, "build exit=7\n");
    let propagated = format!(r#"{pipeline}; exit "$status""#);
    let err = w.run_bash(&propagated, |_| {}).await.unwrap_err();
    assert_eq!(err.to_string(), format!("exit status: 7\n{output}"));
}

#[tokio::test]
async fn shell_deadline_and_large_output_are_bounded() {
    let d = tempfile::tempdir().unwrap();
    let w = Workspace::new(d.path()).unwrap();
    let r = tokio::time::timeout(
        std::time::Duration::from_secs(4),
        w.execute("bash", &json!({"command":"sleep 12","timeout":1})),
    )
    .await
    .unwrap()
    .unwrap_err();
    assert!(r.to_string().contains("timed out"));
    let result = w
        .execute("bash", &json!({"command":"printf '%060000d' 1"}))
        .await
        .unwrap();
    assert!(result.contains("truncated"));
    assert!(result.len() < 52000);
    let err = w
        .execute(
            "bash",
            &json!({"command":"printf '%060000d' 1; echo 'link failed at end' >&2; exit 2"}),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("link failed at end") && err.contains("truncated"));
}

#[tokio::test]
async fn shell_stays_inside_grants() {
    let d = tempfile::tempdir().unwrap();
    let root = d.path().join("root");
    let sibling = d.path().join("sibling");
    fs::create_dir(&root).unwrap();
    fs::create_dir(&sibling).unwrap();
    fs::write(sibling.join("outside"), "private").unwrap();
    let w = Workspace::new(root).unwrap();
    let run = |cmd: &str| json!({"command":cmd});
    assert!(
        w.execute("bash", &run("cat ../sibling/outside"))
            .await
            .is_err()
    );
    assert!(
        w.execute("bash", &run("printf x > ../sibling/file"))
            .await
            .is_err()
    );
    assert!(!sibling.join("file").exists());
    assert_eq!(
        w.execute("bash", &run("printf ok > file; cat file"))
            .await
            .unwrap(),
        "ok"
    );
}
#[tokio::test]
async fn grants_are_explicit_and_revocable() {
    let d = tempfile::tempdir().unwrap();
    let extra = tempfile::tempdir().unwrap();
    let mut w = Workspace::new(d.path()).unwrap();
    let path = extra.path().canonicalize().unwrap().join("extra");
    let args = json!({"path":path,"content":"ok"});
    assert!(w.execute("write", &args).await.is_err());
    w.grant(extra.path()).unwrap();
    w.execute("write", &args).await.unwrap();
    let cmd = json!({"command":format!("cat '{}'",path.display())});
    assert_eq!(w.execute("bash", &cmd).await.unwrap(), "ok");
    w.reset_grants();
    assert!(w.execute("read", &args).await.is_err());
    assert!(w.execute("bash", &cmd).await.is_err());
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn sandbox_honors_existing_xcode_license_and_builds_a_program() {
    // CI machines with only Command Line Tools may lack a full licensed Xcode.
    // Never attempt first-launch setup or modify the machine's license state.
    if !std::path::Path::new("/Library/Preferences/com.apple.dt.Xcode.plist").is_file()
        || !std::process::Command::new("/usr/bin/xcodebuild")
            .arg("-checkFirstLaunchStatus")
            .output()
            .is_ok_and(|r| r.status.success())
    {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let w = Workspace::new(d.path()).unwrap();
    let result = w
        .execute(
            "bash",
            &json!({"command":r#"set -e
/usr/bin/git --version
/usr/bin/xcrun --find clang
printf 'int main(void) {return 0;}\n' >demo.c
/usr/bin/cc demo.c -o demo
./demo
echo compiled"#}),
        )
        .await
        .unwrap();
    assert!(
        result.contains("git version") && result.contains("compiled"),
        "{result}"
    );
    if std::process::Command::new("/usr/bin/xcode-select")
        .arg("-p")
        .output()
        .is_ok_and(|r| {
            r.stdout
                .starts_with(b"/Applications/Xcode.app/Contents/Developer")
        })
    {
        let result = w
            .execute(
                "bash",
                &json!({"command":r#"set -e
git --version
printf '#include <iostream>\nint main(){std::cout << 123;}' > test.cpp
c++ test.cpp -o test
./test"#}),
            )
            .await
            .unwrap();
        assert!(
            result.ends_with("123") && !result.contains("DVTFilePathFSEvents"),
            "{result}"
        );
    }
}

#[tokio::test]
async fn bash_deadlines_are_opt_in_and_explicit_caps_are_shared_by_workers() {
    use rupi::tools::Preview;
    let dir = tempfile::tempdir().unwrap();
    let lead = Workspace::new(dir.path()).unwrap();
    let worker = lead.clone();
    let seconds = |args| match worker.preview("bash", &args).unwrap() {
        Preview::Shell { timeout, .. } => timeout,
        _ => unreachable!(),
    };
    assert_eq!(seconds(json!({"command":"make"})), 0);
    assert_eq!(seconds(json!({"command":"ctest","timeout":null})), 0);
    assert_eq!(seconds(json!({"command":"ctest","timeout":3600})), 3600);
    assert_eq!(seconds(json!({"command":"make","timeout":99999})), 86_400);
    assert_eq!(seconds(json!({"command":"make","timeout":1.2})), 2);
    assert_eq!(seconds(json!({"command":"make","timeout":0})), 0);
    assert!(
        worker
            .preview("bash", &json!({"command":"make","timeout":-1}))
            .is_err()
    );
    lead.set_bash_timeout(Some(3)).unwrap();
    assert_eq!(seconds(json!({"command":"make","timeout":0})), 3);
    assert_eq!(seconds(json!({"command":"make","timeout":30})), 3);
    assert_eq!(seconds(json!({"command":"make","timeout":1})), 1);
    assert!(lead.set_bash_timeout(Some(86401)).is_err());
    assert!(lead.set_bash_timeout(Some(0)).is_err());
    assert_eq!(seconds(json!({"command":"make"})), 3);
    lead.set_bash_timeout(None).unwrap();
    assert_eq!(worker.bash_limits(), (0, 86_400));
}

#[tokio::test]
async fn timed_out_build_keeps_diagnostics_and_stops_its_process_group() {
    let dir = tempfile::tempdir().unwrap();
    let ws = Workspace::new(dir.path()).unwrap();
    ws.set_bash_timeout(Some(1)).unwrap();
    let cmd = json!({"command":"echo compiling >&2; sleep 20 & echo child=$!; wait", "timeout":20});
    let output = tokio::time::timeout(std::time::Duration::from_secs(5), ws.execute("bash", &cmd))
        .await
        .expect("user ceiling must win")
        .unwrap_err()
        .to_string();
    assert!(
        output.contains("timed out") && output.contains("compiling"),
        "{output}"
    );
    // A pid reported inside bubblewrap is local to its PID namespace.
    #[cfg(target_os = "macos")]
    {
        let child = output
            .lines()
            .find_map(|s| s.strip_prefix("child="))
            .unwrap()
            .parse()
            .unwrap();
        let pid = nix::unistd::Pid::from_raw(child);
        for _ in 0..100 {
            if nix::sys::signal::kill(pid, None) == Err(nix::errno::Errno::ESRCH) {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("child {pid} still running");
    }
}

#[tokio::test]
async fn read_grants_and_toolchains_are_revocable_without_write_access() {
    let parent = tempfile::tempdir().unwrap();
    let project = parent.path().join("project");
    let sdk = parent.path().join("sdk");
    let docs = parent.path().join("docs");
    for path in [&project, &sdk.join("bin"), &docs] {
        fs::create_dir_all(path).unwrap()
    }
    fs::write(docs.join("README"), "doc").unwrap();
    fs::write(sdk.join("bin/hello"), "echo tool").unwrap();
    let project = project.canonicalize().unwrap();
    let sdk = sdk.canonicalize().unwrap();
    let docs = docs.canonicalize().unwrap();
    let file = json!({"path":docs.join("README"),"content":"changed"});
    let mut ws = Workspace::new(&project).unwrap();
    assert!(
        ws.grant_read(parent.path()).is_err(),
        "ambiguous mixed grants"
    );
    assert!(ws.grant_toolchain(&docs).is_err(), "missing bin");
    ws.grant_read(&docs).unwrap();
    ws.grant_toolchain(&sdk).unwrap();
    assert!(ws.grant(&docs).is_err());
    assert!(ws.grant(sdk.join("bin")).is_err());
    assert_eq!(ws.execute("read", &file).await.unwrap(), "doc");
    assert!(ws.preview("write", &file).is_err());
    assert!(ws.execute("write", &file).await.is_err());
    let script = json!({"command":format!(r#"set -e
source hello
cat "{}/README"
"#,docs.display())});
    assert_eq!(ws.execute("bash", &script).await.unwrap(), "tool\ndoc");
    for path in [docs.join("README"), sdk.join("bin/hello")] {
        let cmd = json!({"command":format!("echo changed > '{}'",path.display())});
        assert!(ws.execute("bash", &cmd).await.is_err());
    }
    ws.reset_grants();
    assert!(ws.execute("read", &file).await.is_err());
    assert!(ws.execute("bash", &script).await.is_err());
    assert_eq!(fs::read_to_string(docs.join("README")).unwrap(), "doc");
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn local_server_tests_are_opt_in_and_resettable() {
    let dir = tempfile::tempdir().unwrap();
    let mut ws = Workspace::new(dir.path()).unwrap();
    let command = json!({"command":r#"python3 -IS - <<'PY'
import socket
s=socket.socket()
s.settimeout(2)
s.bind(('127.0.0.1',0))
s.listen(1)
c=socket.create_connection(s.getsockname(),2)
conn,_=s.accept()
conn.sendall(b'hello')
print(c.recv(5).decode())
PY"#,"timeout":12});
    assert!(ws.execute("bash", &command).await.is_err());
    ws.allow_loopback(true);
    assert_eq!(ws.execute("bash", &command).await.unwrap().trim(), "hello");
    ws.reset_grants();
    assert!(!ws.loopback());
    assert!(ws.execute("bash", &command).await.is_err());
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn sandboxed_test_runner_can_reap_its_own_server() {
    let dir = tempfile::tempdir().unwrap();
    let mut ws = Workspace::new(dir.path()).unwrap();
    ws.allow_loopback(true);
    let script = r#"python3 -IS - <<'PY'
import signal, subprocess
proc = subprocess.Popen(["sleep","10"])
proc.terminate()
assert proc.wait(timeout=3) == -signal.SIGTERM
print("reaped")
PY"#;
    let result = ws
        .execute("bash", &json!({"command":script,"timeout":8}))
        .await
        .unwrap();
    assert_eq!(result.trim(), "reaped");
    // Signal 0 checks permission without sending a signal to the test harness.
    let probe = format!("kill -0 {}", std::process::id());
    let blocked = ws
        .execute("bash", &json!({"command":probe}))
        .await
        .unwrap_err();
    assert!(
        blocked.to_string().to_lowercase().contains("not permitted"),
        "{blocked}"
    );
}

#[tokio::test]
async fn single_file_grants_scope_file_tools_and_shells_and_reset() -> anyhow::Result<()> {
    let parent = tempfile::tempdir()?;
    let home = parent.path().canonicalize()?;
    let project = home.join("project");
    fs::create_dir(&project)?;
    let mut ws = Workspace::new(project)?;
    let config = home.join(".gitconfig");
    let other = home.join("other");
    fs::write(&config, "example")?;
    fs::write(&other, "private")?;
    ws.grant_read(&config)?;
    assert!(ws.grant(&home).is_err());
    let file = json!({"path":config,"content":"changed"});
    let command = json!({"command":format!("cat '{}'",config.display())});
    assert_eq!(ws.execute("read", &file).await?, "example");
    assert_eq!(ws.execute("bash", &command).await?, "example");
    assert!(ws.execute("read", &json!({"path":other})).await.is_err());
    assert!(ws.execute("write", &file).await.is_err());
    for cmd in [
        format!("cat '{}'", other.display()),
        format!("echo changed > '{}'", config.display()),
    ] {
        assert!(ws.execute("bash", &json!({"command":cmd})).await.is_err());
    }
    ws.reset_grants();
    assert!(ws.execute("read", &file).await.is_err());
    assert!(ws.execute("bash", &command).await.is_err());
    assert_eq!(fs::read_to_string(config)?, "example");
    Ok(())
}

#[tokio::test]
async fn grep_merges_overlapping_context_without_losing_matches() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let ws = Workspace::new(root.path())?;
    fs::write(
        root.path().join("a"),
        "before\nhit\nhit again\nshared\nhit third\nafter\nskip\nbefore\nhit\n",
    )?;
    fs::write(root.path().join("b"), "hit\nafter\n")?;
    let result = ws
        .execute("grep", &json!({"pattern":"hit","context":1}))
        .await?;
    assert_eq!(
        result,
        "a-1- before\na:2: hit\na:3: hit again\na-4- shared\na:5: hit third\na-6- after\n\
         a-8- before\na:9: hit\nb:1: hit\nb-2- after"
    );
    Ok(())
}

#[tokio::test]
async fn grep_limit_counts_hits_and_keeps_the_last_window() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let ws = Workspace::new(root.path())?;
    fs::write(root.path().join("x"), "hit\n🌲\nhit\nhit\nend\nextra")?;
    let result = ws
        .execute("grep", &json!({"pattern":"hit","limit":2,"context":2}))
        .await?;
    assert_eq!(
        result,
        "x:1: hit\nx-2- 🌲\nx:3: hit\nx-4- hit\nx-5- end\n\n\
         [result limit reached, narrow the search or raise limit]"
    );
    Ok(())
}

#[tokio::test]
async fn invalid_grep_filters_cannot_silently_broaden_a_search() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    std::fs::write(root.path().join("unrelated.txt"), "match")?;
    let w = Workspace::new(root.path())?;
    for (name, value) in [
        ("glob", json!(["*.rs"])),
        ("ignoreCase", json!(1)),
        ("literal", json!("true")),
    ] {
        let err = w
            .execute("grep", &json!({"pattern":"match", (name):value}))
            .await
            .unwrap_err();
        assert!(err.to_string().contains(name), "{err}");
    }
    Ok(())
}

#[test]
fn count_schemas_only_offer_values_accepted_by_the_parser() {
    for t in definitions(true) {
        for key in ["limit", "context", "offset", "byte_offset", "timeout"] {
            if let Some(prop) = t.schema["properties"].get(key) {
                assert_eq!(prop["type"], "integer", "{} {key}", t.name);
                assert_eq!(
                    prop["minimum"],
                    u64::from(key == "offset"),
                    "{} {key}",
                    t.name
                );
            }
        }
    }
}
#[tokio::test]
async fn limited_search_warns_about_missing_results() {
    let root = tempfile::tempdir().unwrap();
    let ws = Workspace::new(root.path()).unwrap();
    fs::write(root.path().join("two"), "hit\nhit").unwrap();
    let result = ws
        .execute("grep", &json!({"pattern":"hit","limit":1}))
        .await
        .unwrap();
    assert!(result.contains("limit reached"), "{result}");
}

#[tokio::test]
async fn edits_and_overwrites_keep_crlf_and_the_byte_order_mark() -> anyhow::Result<()> {
    let d = tempfile::tempdir()?;
    let w = Workspace::new(d.path())?;
    let file = d.path().join("win");
    fs::write(&file, "\u{feff}one\r\ntwo\r\nthree\r\n")?;
    let edit = |old: &str, new: &str| json!({"path":"win","oldText":old,"newText":new});
    w.execute("edit", &edit("one\ntwo\n", "one\n1.5\n2\n"))
        .await?;
    w.execute("edit", &edit("three", "three\nfour")).await?;
    assert_eq!(
        fs::read_to_string(&file)?,
        "\u{feff}one\r\n1.5\r\n2\r\nthree\r\nfour\r\n"
    );
    let result = w
        .execute("write", &json!({"path":"win","content":"new\nfile\n"}))
        .await?;
    assert!(result.contains("line endings"), "{result}");
    assert_eq!(fs::read_to_string(&file)?, "\u{feff}new\r\nfile\r\n");
    // Explicit carriage returns are deliberate.
    w.execute("edit", &edit("new\r\n", "new\n")).await?;
    assert_eq!(fs::read_to_string(&file)?, "\u{feff}new\nfile\r\n");
    // A mixed file keeps the ending of the lines being replaced.
    fs::write(&file, "a\r\nb\r\nc\r\nd\ne\n")?;
    w.execute("edit", &edit("d\ne\n", "D\nE\n")).await?;
    assert_eq!(fs::read_to_string(&file)?, "a\r\nb\r\nc\r\nD\nE\n");
    Ok(())
}

#[tokio::test]
async fn searches_continue_past_problem_files_and_say_what_they_skipped() -> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let d = tempfile::tempdir()?;
    let w = Workspace::new(d.path())?;
    fs::write(d.path().join("latin"), b"caf\xe9 needle\n")?;
    fs::write(d.path().join("z"), "needle\n")?;
    fs::File::create(d.path().join("huge"))?.set_len(33 * 1024 * 1024)?;
    let locked = d.path().join("locked");
    fs::create_dir(&locked)?;
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000))?;
    let root = fs::read_dir(&locked).is_ok();
    let grep = w.execute("grep", &json!({"pattern":"needle"})).await;
    let find = w.execute("find", &json!({"pattern":"z"})).await;
    let direct = w
        .execute("grep", &json!({"pattern":"needle","path":"locked"}))
        .await;
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755))?;
    let (grep, find) = (grep?, find?);
    assert!(grep.contains("latin:1:") && grep.contains("z:1:"), "{grep}");
    assert!(grep.contains("1 over 32 MiB"), "{grep}");
    assert!(find.starts_with("z\n") || root, "{find}");
    if !root {
        assert!(grep.contains("1 unreadable"), "{grep}");
        assert!(find.contains("1 unreadable"), "{find}");
        assert!(direct.is_err());
    }
    let listing = w.execute("ls", &json!({"path":".","limit":2})).await?;
    assert!(listing.contains("showing 2 of 4"), "{listing}");
    Ok(())
}
