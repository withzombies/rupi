//! Large pastes stay out of the editor's wrapping and undo hot paths. The
//! history and model see the original text, including significant whitespace.
use super::*;
use ratatui_textarea::CursorMove;
use std::collections::BTreeMap;

pub(super) const PREFIX: &str = "[pasted ";
pub const THRESHOLD: usize = 1024;

fn needs_marker(text: &str) -> bool {
    text.len() > THRESHOLD || text.contains(PREFIX)
}

#[derive(Default)]
pub(super) struct Pastes {
    bodies: BTreeMap<String, String>,
    seq: usize,
}

impl Pastes {
    pub fn fold(&mut self, text: String) -> String {
        if !needs_marker(&text) {
            return text;
        }
        // Keep the action and its visibility visible. Folding a private
        // command into a plain prompt would send it to the model on Enter.
        if let Some(sharing) = shell::Sharing::parse(&text) {
            let prefix = sharing.prefix();
            return format!("{prefix}{}", self.marker(text[prefix.len()..].to_owned()));
        }
        self.marker(text)
    }
    pub(super) fn marker(&mut self, text: String) -> String {
        if let Some((marker, _)) = self.bodies.iter().find(|(_, body)| **body == text) {
            return marker.clone();
        }
        self.seq += 1;
        let lines = 1 + text.matches('\n').count();
        let marker = format!("{PREFIX}{lines} lines #{}]", self.seq);
        self.bodies.insert(marker.clone(), text);
        marker
    }
    pub fn expand(&self, text: &str) -> String {
        // Only expand the original markers once. A quoted marker inside a
        // pasted document is data and must never refer to a different paste.
        let mut out = String::new();
        let mut rest = text;
        while let Some((prefix, tail)) = rest.split_once(PREFIX) {
            out.push_str(prefix);
            rest = &rest[prefix.len()..];
            if let Some(end) = rest.find(']')
                && let Some(body) = self.bodies.get(&rest[..=end])
            {
                out.push_str(body);
                rest = &rest[end + 1..];
            } else {
                out.push_str(PREFIX);
                rest = tail;
            }
        }
        out.push_str(rest);
        out
    }
    /// Recognize prefixes only at the start of the draft. The composer
    /// dispatches before expanding markers, so quote that prefix just once.
    pub(super) fn folded_prefix(&mut self, text: &str) -> Option<String> {
        if !needs_marker(text) {
            return None;
        }
        let prompt = input::unquote_prompt(text);
        if prompt != text {
            return Some(self.marker(prompt.to_owned()));
        }
        let (command, argument) = text.split_once(char::is_whitespace)?;
        Mode::from_str(command.strip_prefix('/')?, false).ok()?;
        if argument.trim().is_empty() {
            return None;
        }
        Some(format!("{command} {}", self.marker(argument.to_owned())))
    }

    /// History contains expanded text. A marker in it is always literal,
    /// even if the current editor happens to know a marker with that name.
    pub fn recall(&mut self, text: &str) -> TextArea<'static> {
        if let Some(draft) = self.folded_prefix(text) {
            return editor(&draft);
        }
        if text.contains(PREFIX) {
            return editor(&self.fold(text.to_owned()));
        }
        let mut draft = text.to_owned();
        for (marker, body) in &self.bodies {
            if body.len() > THRESHOLD && draft.contains(body) {
                draft = draft.replace(body, marker);
            }
        }
        if draft.len() > THRESHOLD {
            return editor(&self.fold(text.to_owned()));
        }
        editor(&draft)
    }
    pub fn backspace(&self, edit: &mut TextArea<'_>) -> bool {
        if self.bodies.is_empty() || edit.selection_range().is_some() {
            return false;
        }
        let (before, _) = input::cursor_line(edit);
        let Some(start) = before.rfind(PREFIX) else {
            return false;
        };
        let marker = &before[start..];
        if !self.bodies.contains_key(marker) {
            return false;
        }
        let count = marker.chars().count();
        for _ in 0..count {
            edit.move_cursor(CursorMove::Back);
        }
        edit.delete_str(count)
    }
}

pub const MAX_BYTES: usize = 4 * 1024 * 1024;

fn literal(e: &event::Event) -> Option<char> {
    let event::Event::Key(k) = e else {
        return None;
    };
    match k.code {
        K::Char('j') if k.modifiers == Mod::CONTROL => Some('\n'),
        K::Char(c) if (k.modifiers - Mod::SHIFT).is_empty() => Some(c),
        K::Enter if k.modifiers.is_empty() => Some('\r'),
        K::Tab if k.modifiers.is_empty() => Some('\t'),
        _ => None,
    }
}

/// Some terminal clients send a paste as many keypresses. Preserve ordinary
/// keystrokes exactly. Only wait for the next chunk once a burst is underway.
pub(super) fn read_batch() -> io::Result<VecDeque<event::Event>> {
    collect_batch(event::read()?, |delay| {
        event::poll(delay)?.then(event::read).transpose()
    })
}

fn collect_batch(
    mut e: event::Event,
    mut next: impl FnMut(Duration) -> io::Result<Option<event::Event>>,
) -> io::Result<VecDeque<event::Event>> {
    let mut pending = VecDeque::new();
    let mut text = String::new();
    loop {
        if !input::released(&e) {
            let Some(c) = literal(&e) else {
                pending.push_back(e);
                break;
            };
            if text.len() <= MAX_BYTES {
                text.push(c);
            }
            if text.len() < THRESHOLD {
                pending.push_back(e)
            } else if !pending.is_empty() {
                pending.clear()
            }
        }
        let delay = if text.len() >= 64 {
            Duration::from_millis(20)
        } else {
            Duration::ZERO
        };
        let Some(event) = next(delay)? else { break };
        e = event;
    }
    if text.len() >= THRESHOLD {
        pending.push_front(event::Event::Paste(text));
    }
    Ok(pending)
}

#[cfg(test)]
mod tests;
