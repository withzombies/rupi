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

const MIN_REFERENCE: usize = 512;

// A project excerpt can stop in the middle of a line. Only omit whole
// lines after confirming that the entire visible excerpt still matches.
fn continuation(project: &str, path: &str, text: &str) -> Option<String> {
    if project.len() < MIN_REFERENCE {
        return None;
    }
    let file = std::path::Path::new(path).file_name()?.to_str()?;
    let (before, _) = project.rsplit_once(&Workspace::excerpt_marker(file))?;
    let head = &text[..text.ceil_char_boundary(MIN_REFERENCE)];
    let excerpt = &before[before.find(head)?..];
    if !text.starts_with(excerpt) {
        return None;
    }
    let start = excerpt.rfind('\n')? + 1;
    if start < MIN_REFERENCE {
        return None;
    }
    let line = text[..start].lines().count() + 1;
    Some(format!(
        "[Read matched the project reference up to this point. Continuing from line {line}]\n{}",
        &text[start..]
    ))
}

#[derive(Default)]
struct Visible<'a> {
    project: &'a str,
    // None marks a path whose last observation cannot stand in for a full read.
    files: HashMap<&'a str, Option<(&'static str, &'a str)>>,
    searches: HashMap<(&'a str, &'a Value), &'a str>,
}

impl<'a> Visible<'a> {
    fn observe(&mut self, call: &'a Call, result: &'a ToolResult) -> Option<String> {
        if result.id != call.id || result.name != call.name {
            return None;
        }
        let path = call.args["path"].as_str();
        let text = result.content.as_str();
        let complete = || {
            !result.error
                && text.len() >= MIN_REFERENCE
                && !text.contains("[continue with ")
                && !text.contains("[result_page ")
                && !text.ends_with("[truncated at 50 KiB]")
        };
        match call.name.as_str() {
            "write" if !result.error => {
                let body = call.args["content"].as_str()?;
                // An ordinary line read omits the last line terminator.
                self.files.insert(
                    path?,
                    Some(("write", body.strip_suffix('\n').unwrap_or(body))),
                );
                None
            }
            "read" if complete() && call.args.as_object()?.len() == 1 => {
                let path = path?;
                let source = match self.files.get(path) {
                    Some(Some((source, prior))) if *prior == text => *source,
                    None if self.project.contains(text) => {
                        self.files.insert(path, Some(("project reference", text)));
                        "project reference"
                    }
                    prior => {
                        let replacement = if prior.is_none() {
                            continuation(self.project, path, text)
                        } else {
                            None
                        };
                        self.files.insert(path, Some(("read", text)));
                        return replacement;
                    }
                };
                Some(format!(
                    "Read back successfully. Lines match the earlier {source} ({} bytes of line content).",
                    text.len()
                ))
            }
            "read" | "write" | "edit" => {
                self.files.insert(path?, None);
                None
            }
            "ls" | "find" | "grep" => {
                let key = (call.name.as_str(), &call.args);
                if !complete() {
                    self.searches.remove(&key);
                    return None;
                }
                let prior = self.searches.insert(key, text)?;
                (prior == text).then(|| {
                    format!(
                        "Fresh {} matches the earlier result for the same arguments ({} bytes).",
                        call.name,
                        text.len()
                    )
                })
            }
            _ => None,
        }
    }
}

/// Fresh tool results stay in the transcript and observer events. In a worker's
/// model input, reference a matching copy that is *still visible* in this view.
/// Walk forward so appending a new observation cannot rewrite an older prefix.
pub(super) fn worker_view(history: &[Message], project: &str) -> Option<Vec<Message>> {
    let mut visible = Visible::default();
    if let Some(Message::User(first)) = history.first()
        && first.starts_with(project)
    {
        visible.project = project;
    }
    let mut view = None;
    for (index, pair) in history.windows(2).enumerate() {
        let [Message::Assistant(reply), Message::Results(results)] = pair else {
            continue;
        };
        for (slot, (call, result)) in reply.calls.iter().zip(results).enumerate() {
            let Some(replacement) = visible.observe(call, result) else {
                continue;
            };
            let messages = view.get_or_insert_with(|| history.to_vec());
            let Message::Results(batch) = &mut messages[index + 1] else {
                unreachable!()
            };
            batch[slot].content = replacement;
        }
    }
    view
}

#[cfg(test)]
mod tests;
