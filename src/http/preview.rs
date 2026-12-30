//! Opt-in display of code while a tool is still being generated. Never
//! modify the provider buffer that finish() validates and dispatches.
use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileField {
    Content,
    OldText,
    NewText,
}

/// A provisional, possibly incomplete string for display only.
pub struct FilePreview<'a> {
    pub path: &'a str,
    pub field: FileField,
    pub text: &'a str,
}

pub(super) type Listener = Arc<dyn Fn(&str, FilePreview<'_>) + Send + Sync>;

impl HttpModel {
    /// Preview file fields in streamed write and edit calls. Discard these
    /// drafts when the request ends, including on error or cancellation.
    pub fn with_file_preview(
        mut self,
        listener: impl Fn(&str, FilePreview<'_>) + Send + Sync + 'static,
    ) -> Self {
        self.preview = Some(Arc::new(listener));
        self
    }
}

// A provider delta may end inside a backslash escape, even between the
// two halves of a UTF-16 surrogate pair. Keep every complete character.
fn complete_prefix(mut raw: &str) -> &str {
    for _ in 0..2 {
        let Some((before, escape)) = raw.rsplit_once('\\') else {
            break;
        };
        if escape.len() > 5 || before.bytes().rev().take_while(|&b| b == b'\\').count() % 2 != 0 {
            break;
        }
        if escape.is_empty()
            || escape.strip_prefix('u').is_some_and(|hex| {
                hex.len() < 4 || matches!(u16::from_str_radix(hex, 16), Ok(0xd800..=0xdbff))
            })
        {
            raw = before;
        } else {
            break;
        }
    }
    raw
}

impl PartialCall {
    pub(super) fn preview(&mut self, agent: &str, listener: &Listener) {
        if !matches!(self.name.as_str(), "write" | "edit") || self.args.len() < self.next_preview {
            return;
        }
        // Sample by bytes, increasing the interval on long generations to
        // avoid quadratic work. Leave short calls responsive.
        let bytes = self.args.len();
        self.next_preview = bytes + if bytes < 48 { 1 } else { (bytes / 512).max(32) };

        // Close just the open string and its enclosing containers. The
        // only nested form is edit's edits array. Serde handles decoding.
        let prefix = complete_prefix(&self.args);
        let mut buffer = String::with_capacity(bytes + 4);
        buffer.push_str(prefix);
        for suffix in ["\"}", "\"}]}"] {
            buffer.truncate(prefix.len());
            buffer.push_str(suffix);
            let Ok(args) = serde_json::from_str::<Value>(&buffer) else {
                continue;
            };
            let target = if self.name == "edit"
                && let Some(edits) = args["edits"].as_array()
            {
                edits.last().unwrap_or(&Value::Null)
            } else {
                &args
            };
            let Some((key, value)) = target.as_object().and_then(|o| o.iter().next_back()) else {
                return;
            };
            let field = match (self.name.as_str(), key.as_str()) {
                ("write", "content") => FileField::Content,
                ("edit", "oldText") => FileField::OldText,
                ("edit", "newText") => FileField::NewText,
                _ => return,
            };
            if let Some(text) = value.as_str().filter(|s| !s.is_empty()) {
                listener(
                    agent,
                    FilePreview {
                        path: args["path"].as_str().unwrap_or_default(),
                        field,
                        text,
                    },
                );
            }
            return;
        }
    }
}
