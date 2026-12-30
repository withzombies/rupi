use rupi::tools::{Workspace, definitions};
use serde_json::json;
use std::fs;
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
    assert!(w.execute("edit",&json!({"path":"src/a","edits":[{"oldText":"one","newText":"two"},{"oldText":"ne","newText":"!"}]})).await.is_err());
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
