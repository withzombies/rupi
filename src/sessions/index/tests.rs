use super::*;
use std::io::{BufReader, Cursor};

fn listed(records: &str) -> Option<String> {
    let contents = format!("header\n{records}");
    let mut reader = BufReader::with_capacity(64, Cursor::new(contents.as_bytes()));
    latest_target(
        &mut reader,
        7,
        contents.len() as u64,
        Target {
            label: "first".into(),
            origin: "local".into(),
        },
    )
    .unwrap()
    .map(|t| t.label)
}

#[test]
fn legacy_sessions_use_the_header_until_a_prompt_specifies_its_own_model() {
    let old = r#"{"type":"prompt","prompt":"old"}"#;
    let new = r#"{"target":{"label":"new","origin":"local"},"type":"prompt","prompt":"changed"}"#;
    assert_eq!(listed(""), None);
    assert_eq!(listed(old), None);
    assert_eq!(listed(&format!("{old}\n{new}")).as_deref(), Some("first"));
    assert_eq!(
        listed(&format!("{old}\n{new}\n{old}\n")).as_deref(),
        Some("new")
    );
}

#[test]
fn prompt_can_span_several_blocks_behind_a_large_answer_and_a_torn_write() {
    for size in [8191, 8192, 8193, 24576] {
        let text = "λ".repeat(size);
        let lines = format!(
            "{{\"type\":\"prompt\",\"prompt\":\"{text}\",\"target\":{{\"label\":\"second\",\"origin\":\"local\"}}}}\n\
             {{\"type\":\"complete\",\"answer\":\"{text}\"}}\n\
             {{\"type\":\"prompt\",\"prompt\":\"{text}"
        );
        assert_eq!(listed(&lines).as_deref(), Some("second"));
    }
}
