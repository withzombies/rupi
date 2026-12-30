use super::*;

#[test]
fn rex_composer_paths_and_punctuation() {
    let (p, text) = uploads("'/tmp/one two.png' /tmp/my\\ pic.WeBp\nWhat's this?\nNext line");
    assert_eq!(
        p,
        [
            PathBuf::from("/tmp/one two.png"),
            PathBuf::from("/tmp/my pic.WeBp")
        ]
    );
    assert_eq!(text, "What's this?\nNext line");
    assert!(uploads("read /tmp/test.png").0.is_empty());
    assert!(uploads("/tmp/file.txt").0.is_empty());
}
#[test]
fn exact_clipboard_text() {
    assert_eq!(normalize("a\r\nb\rc\t\x1b"), "a\nb\nc\t");
    assert_eq!(osc52("abc"), "\x1b]52;c;YWJj\x07");
    assert_eq!(
        code_block("hello\n```rs\n  layout\n```"),
        Some("  layout\n")
    );
}

#[test]
fn copy_code_returns_the_complete_first_fence_even_with_literal_fences_inside() {
    let nested = "```rust\nlet message = \"hello\";\n```\n";
    let answer = format!("intro\n````markdown\n{nested}````\nend");
    assert_eq!(code_block(&answer), Some(nested));
    assert_eq!(
        code_block("~~~text\n  example\n~~~~ \n"),
        Some("  example\n")
    );
    assert_eq!(code_block("```rs\nabc\n```still inside"), None);
    assert_eq!(code_block("no fenced code"), None);
}

#[test]
fn upload_detection_stops_after_one_extra_image_for_limit_validation() {
    let paths = "/tmp/file.png ".repeat(MAX_IMAGES + 2);
    let (files, tail) = uploads(&paths);
    assert_eq!(files.len(), MAX_IMAGES + 1);
    assert_eq!(tail, "/tmp/file.png ");
    assert_eq!(
        uploads("file:///tmp/a.png don't split me").1,
        "don't split me"
    );
}

#[test]
fn remote_sessions_use_only_the_terminal_even_when_rex_is_also_present() -> Result<()> {
    for variable in ["SSH_CONNECTION", "SSH_CLIENT", "SSH_TTY", "MOSH_CONNECTION"] {
        let route = Route::detect(|k| k == variable || k == "REX_SESSION");
        let mut output = Vec::new();
        let status = route.copy(
            "雪",
            |_| panic!("remote native copy"),
            |s| terminal_copy(s, true, &mut output),
        )?;
        assert_eq!(status, "Sent to terminal clipboard");
        assert_eq!(output, b"\x1b]52;c;6Zuq\x07");
        let error = route.paste(|| panic!("remote native read")).err().unwrap();
        assert!(error.to_string().contains("terminal Paste"));
    }
    Ok(())
}

#[test]
fn local_and_mirrored_terminal_copies_report_which_clipboard_succeeded() -> Result<()> {
    let local = Route::detect(|_| false);
    assert_eq!(
        local.copy(
            "draft",
            |s| s == "draft",
            |_| panic!("unexpected terminal output")
        )?,
        "Copied"
    );
    assert!(
        matches!(local.paste(||Ok(Content::Text("draft".into())))?,Content::Text(s) if s=="draft")
    );
    assert_eq!(
        local.copy("test", |_| false, |_| Ok(()))?,
        "Sent to terminal clipboard"
    );
    assert!(
        local
            .copy("test", |_| false, |_| bail!("no terminal"))
            .is_err()
    );
    assert!(
        local
            .copy("", |_| panic!("empty"), |_| panic!("empty"))
            .is_err()
    );
    for key in ["REX_BLOCK", "REX_SESSION"] {
        let route = Route::detect(|k| k == key);
        let mut copies = vec![];
        assert_eq!(
            route.copy(
                "test",
                |_| true,
                |s| {
                    copies.push(s.to_owned());
                    Ok(())
                }
            )?,
            "Copied"
        );
        assert_eq!(copies, ["test"]);
        assert_eq!(
            route.copy("test", |_| true, |_| bail!("too long"))?,
            "Copied locally · terminal copy failed"
        );
    }
    Ok(())
}

#[test]
fn terminal_clipboard_size_limit_applies_to_the_encoded_payload_before_writing() -> Result<()> {
    let mut out = Vec::new();
    assert!(terminal_copy("private", false, &mut out).is_err());
    assert!(terminal_copy(&"a".repeat(75001), true, &mut out).is_err());
    assert!(out.is_empty());
    terminal_copy(&"a".repeat(75000), true, &mut out)?;
    assert_eq!(out.len(), 100000 + b"\x1b]52;c;\x07".len());
    Ok(())
}
