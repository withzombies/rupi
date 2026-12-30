//! Large pastes stay out of the editor's wrapping and undo hot paths. The
//! history and model see the original text, including significant whitespace.
use super::*;
use ratatui_textarea::CursorMove;
use std::collections::BTreeMap;

pub const THRESHOLD: usize = 1024;

#[derive(Default)]
pub(super) struct Pastes {
    bodies: BTreeMap<String, String>,
    seq: usize,
}

impl Pastes {
    pub fn fold(&mut self, text: String) -> String {
        if text.len() <= THRESHOLD && !text.contains("[pasted ") {
            return text;
        }
        // Keep the action and its visibility visible. Folding a private
        // command into a plain prompt would send it to the model on Enter.
        let prefix = if text.starts_with("!!") {
            "!!"
        } else if text.starts_with('!') {
            "!"
        } else {
            ""
        };
        if !prefix.is_empty() {
            return format!("{prefix}{}", self.marker(text[prefix.len()..].to_owned()));
        }
        self.marker(text)
    }
    fn marker(&mut self, text: String) -> String {
        if let Some((marker, _)) = self.bodies.iter().find(|(_, body)| **body == text) {
            return marker.clone();
        }
        self.seq += 1;
        let lines = 1 + text.matches('\n').count();
        let marker = format!("[pasted {lines} lines #{}]", self.seq);
        self.bodies.insert(marker.clone(), text);
        marker
    }
    pub fn expand(&self, text: &str) -> String {
        // Only expand the original markers once. A quoted marker inside a
        // pasted document is data and must never refer to a different paste.
        let mut out = String::new();
        let mut rest = text;
        while let Some((prefix, tail)) = rest.split_once("[pasted ") {
            out.push_str(prefix);
            rest = &rest[prefix.len()..];
            if let Some(end) = rest.find(']')
                && let Some(body) = self.bodies.get(&rest[..=end])
            {
                out.push_str(body);
                rest = &rest[end + 1..];
            } else {
                out.push_str("[pasted ");
                rest = tail;
            }
        }
        out.push_str(rest);
        out
    }
    /// History contains expanded text. A marker in it is always literal,
    /// even if the current editor happens to know a marker with that name.
    pub fn recall(&mut self, text: &str) -> TextArea<'static> {
        if input::unquote_prompt(text) != text
            && (text.len() > THRESHOLD || text.contains("[pasted "))
        {
            // A marker already protects the command prefix. Keep only the
            // message inside it, since expansion happens after dispatch.
            return editor(&self.marker(input::unquote_prompt(text).to_owned()));
        }
        if text.contains("[pasted ") {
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
        let pos = edit.cursor();
        let before: String = edit.lines()[pos.0].chars().take(pos.1).collect();
        let Some(start) = before.rfind("[pasted ") else {
            return false;
        };
        let marker = &before[start..];
        if !self.bodies.contains_key(marker) {
            return false;
        }
        for _ in 0..marker.len() {
            edit.move_cursor(CursorMove::Back);
        }
        edit.delete_str(marker.len())
    }
}

#[test]
fn nested_or_unknown_markers_remain_literal() {
    let mut p = Pastes::default();
    let one = p.fold("x".repeat(1025));
    let two = p.fold(format!("{one} literal"));
    assert_eq!(p.expand(&two), format!("{one} literal"));
    assert_eq!(p.expand("[pasted 1 lines #999]"), "[pasted 1 lines #999]");
    assert_eq!(p.fold("a".repeat(1024)), "a".repeat(1024));
}

#[test]
fn history_quotes_command_prefixes_once_even_for_folded_prompts() {
    let mut pastes = Pastes::default();
    for prefix in ["!", "!!", "/plan ", "  /tmp/", r"\!", r"\/", "regular "] {
        for suffix in [
            "a".to_owned(),
            "λ".repeat(2000),
            "[pasted 1 lines #1]".into(),
        ] {
            let text = format!("{prefix}{suffix}");
            let draft = pastes
                .recall(&input::quote_prompt(&text))
                .lines()
                .join("\n");
            assert!(!draft.trim_start().starts_with(['/', '!']));
            assert_eq!(pastes.expand(input::unquote_prompt(&draft)), text);
        }
    }
}

pub const MAX_BYTES: usize = 4 * 1024 * 1024;

fn literal(e: &event::Event) -> Option<char> {
    let event::Event::Key(k) = e else {
        return None;
    };
    if k.kind == event::KeyEventKind::Release {
        return None;
    }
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
    let mut pending = VecDeque::new();
    let mut text = String::new();
    loop {
        let e = event::read()?;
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
        let delay = if text.len() >= 64 {
            Duration::from_millis(20)
        } else {
            Duration::ZERO
        };
        if !event::poll(delay)? {
            break;
        }
    }
    if text.len() >= THRESHOLD {
        pending.push_front(event::Event::Paste(text));
    }
    Ok(pending)
}
