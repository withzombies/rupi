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
mod tests;
