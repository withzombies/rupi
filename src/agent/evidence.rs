//! Keep large result pages local to the assignment that requested them.
//! Identifiers never alias an earlier assignment in the same process.
use super::*;
use std::{collections::VecDeque, sync::atomic::AtomicU64};

// The lead carries its opening reads through assignment into ordinary work.
// Keep one page per read for the suggested four-read inspection.
const INSPECTION_BYTES: usize = 4 * PAGE;
const BATCH_BYTES: usize = 96 * 1024;
const RETAINED: usize = 32;
const PAGE: usize = 8192;

#[derive(Default)]
pub(super) struct Evidence(VecDeque<(String, String)>);

impl Evidence {
    pub fn tool() -> Tool {
        Tool::new(
            "result_page",
            "Only for a [result_page id=…] marker from this assignment. Read 8 KiB starting at a UTF-8 byte offset or search for a literal query.",
            json!({"id":{"type":"string"},"offset":{"type":"integer","minimum":0},"query":{"type":"string"}}),
            &["id"],
        )
    }

    pub fn has_pages(&self) -> bool {
        !self.0.is_empty()
    }

    pub fn read(&self, args: &serde_json::Value) -> Result<String> {
        let id = field(args, "id")?;
        let (_, text) = self
            .0
            .iter()
            .find(|(key, _)| key == id)
            .context("Result expired. Repeat the inspection.")?;
        let offset = tools::count(args, "offset", 0)?;
        let query = tools::optional_field(args, "query")?.unwrap_or("");
        let rest = text
            .get(offset..)
            .context("Expected a valid UTF-8 byte offset")?;
        let start = offset + rest.find(query).context("No further match")?;
        let end = text.floor_char_boundary((start + PAGE).min(text.len()));
        Ok(format!(
            "[bytes {start}..{end} of {}]\n{}",
            text.len(),
            &text[start..end]
        ))
    }

    pub fn limit(&mut self, result: &mut ToolResult, stage: Stage, calls: usize) -> bool {
        let budget = if stage == Stage::Inspect {
            INSPECTION_BYTES
        } else {
            BATCH_BYTES
        };
        let share = budget / calls;
        if result.content.len() <= share {
            return false;
        }
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let id = format!("r{}", NEXT.fetch_add(1, Ordering::Relaxed));
        let text = &result.content;
        let marker = format!("\n[result_page id={id} · {} bytes, excerpt]\n", text.len());
        let half = (share - marker.len()) / 2;
        let first = &text[..text.floor_char_boundary(half)];
        let last = &text[text.ceil_char_boundary(text.len() - half)..];
        let excerpt = format!("{first}{marker}{last}");
        self.0
            .push_back((id, std::mem::replace(&mut result.content, excerpt)));
        if self.0.len() > RETAINED {
            self.0.pop_front();
        }
        true
    }
}
