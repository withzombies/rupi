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
