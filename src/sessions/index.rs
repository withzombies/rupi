//! Read the model used on resume without replaying the conversation. Scan
//! complete lines newest first so old turns and a torn append can be skipped.
use super::Target;
use serde::Deserialize;
use std::io::{self, BufRead, Read, Seek, SeekFrom};

#[derive(Deserialize)]
struct Metadata {
    #[serde(rename = "type")]
    kind: String,
    target: Option<Target>,
}

/// Skip payloads emitted by our writer without parsing potentially large
/// arrays. Other field orders still go through the normal JSON parser.
pub(super) fn is_payload(bytes: &[u8]) -> bool {
    bytes.starts_with(br#"{"type":"complete","#) || bytes.starts_with(br#"{"type":"queue","#)
}

fn metadata(
    reader: &mut (impl BufRead + Seek),
    start: u64,
    end: u64,
) -> io::Result<Option<Metadata>> {
    reader.seek(SeekFrom::Start(start))?;
    let mut line = reader.take(end - start);
    let bytes = line.fill_buf()?;
    if is_payload(bytes) {
        return Ok(None);
    }
    if bytes.len() as u64 == end - start {
        Ok(serde_json::from_slice(bytes).ok())
    } else {
        Ok(serde_json::from_reader(line).ok())
    }
}

pub(super) fn latest_target(
    reader: &mut (impl BufRead + Seek),
    after_header: u64,
    len: u64,
    original: Target,
) -> io::Result<Option<Target>> {
    let mut block = [0; 8192];
    let mut pos = len;
    let mut newline = None;
    let mut legacy = false;
    // Include the header's terminating newline to delimit the first record.
    let floor = after_header - 1;
    while pos > floor {
        let size = (pos - floor).min(block.len() as u64) as usize;
        pos -= size as u64;
        reader.seek(SeekFrom::Start(pos))?;
        reader.read_exact(&mut block[..size])?;
        for (i, &byte) in block[..size].iter().enumerate().rev() {
            if byte != b'\n' {
                continue;
            }
            let at = pos + i as u64;
            if let Some(end) = newline.replace(at)
                && let Some(record) = metadata(reader, at + 1, end)?
                && record.kind == "prompt"
            {
                if record.target.is_some() {
                    return Ok(record.target);
                }
                legacy = true;
            }
        }
    }
    Ok(legacy.then_some(original))
}

#[cfg(test)]
mod tests {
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
        let new =
            r#"{"target":{"label":"new","origin":"local"},"type":"prompt","prompt":"changed"}"#;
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
}
