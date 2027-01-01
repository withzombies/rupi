mod keys;
use super::{K, KeyEvent, Mod, Mode, sessions};
use ratatui::style::{Color, Modifier, Style};
use ratatui_textarea::{TextArea, WrapMode};

pub(super) fn released(event: &super::event::Event) -> bool {
    matches!(event, super::event::Event::Key(k) if k.kind == super::event::KeyEventKind::Release)
}

/// Switch between a decision and the draft. Phone keyboards have no function
/// keys, so this only adds to the typed /decide and /draft.
pub(super) fn switch(key: KeyEvent) -> bool {
    key.code == K::Char('g') && key.modifiers == Mod::CONTROL
}

/// Recognize newline chords before any picker or approval can handle Enter.
pub(super) fn newline(key: KeyEvent) -> bool {
    match key.code {
        K::Char('j') => key.modifiers == Mod::CONTROL,
        K::Enter => key
            .modifiers
            .intersects(Mod::ALT | Mod::SHIFT | Mod::CONTROL),
        _ => false,
    }
}

pub(super) fn editor(text: &str) -> TextArea<'static> {
    let mut e = TextArea::default();
    e.set_wrap_mode(WrapMode::WordOrGlyph);
    e.set_cursor_line_style(Style::default());
    e.set_cursor_style(Style::default().add_modifier(Modifier::REVERSED));
    e.set_placeholder_text("Ask rupi or type /help");
    e.set_placeholder_style(Style::default().fg(Color::DarkGray));
    e.insert_str(text);
    e
}
/// TextArea counts characters, while string slices use byte offsets.
pub(super) fn cursor_line<'a>(area: &'a TextArea<'_>) -> (&'a str, &'a str) {
    let cursor = area.cursor();
    let line = &area.lines()[cursor.0];
    let split = line
        .char_indices()
        .nth(cursor.1)
        .map_or(line.len(), |(i, _)| i);
    line.split_at(split)
}

/// Only the main editor owns folded pastes. Commands and answers are literal
/// even when it happens to mention a marker in another draft.
pub(super) enum Source {
    Composer,
    Literal,
}
impl Source {
    pub(super) fn text(&self, pastes: &super::paste::Pastes, text: &str) -> String {
        match self {
            Self::Composer => pastes.expand(text),
            Self::Literal => text.to_owned(),
        }
    }
}

/// Copy consumes the selection in ratatui-textarea. Use a snapshot so a
/// second Ctrl-C cannot turn into cancellation or copy a different line.
pub(super) fn selected_text(area: &TextArea<'_>) -> Option<String> {
    let (start, end) = area.selection_range()?;
    if start == end {
        return None;
    }
    let mut snapshot = area.clone();
    snapshot.copy();
    Some(snapshot.yank_text())
}

/// An editable prompt must stay a prompt if submitted again. Quote command
/// prefixes visibly, including the slash after leading whitespace. An extra
/// backslash protects an existing escape when a message is recalled.
fn command_prefix(text: &str) -> bool {
    text.trim_start_matches('\\')
        .trim_start()
        .starts_with(['!', '/'])
}
pub(super) fn quote_prompt(text: &str) -> String {
    if command_prefix(text) {
        format!("\\{text}")
    } else {
        text.to_owned()
    }
}
pub(super) fn unquote_prompt(draft: &str) -> &str {
    draft
        .strip_prefix('\\')
        .filter(|s| command_prefix(s))
        .unwrap_or(draft)
}

pub(super) fn history_draft(text: &str, command: Option<Mode>) -> String {
    match command {
        Some(mode) => format!("/{} {text}", sessions::mode_name(mode)),
        None => quote_prompt(text),
    }
}

#[derive(Default)]
pub(super) struct History {
    items: Vec<String>,
    at: Option<usize>,
    draft: String,
}
impl History {
    pub fn older(&mut self, newest_first: Vec<(String, Option<Mode>)>) {
        let mut seen = std::collections::HashSet::new();
        let mut all = std::mem::take(&mut self.items)
            .into_iter()
            .rev()
            .chain(
                newest_first
                    .into_iter()
                    .map(|(s, cmd)| history_draft(&s, cmd)),
            )
            .filter(|s| seen.insert(s.clone()))
            .collect::<Vec<_>>();
        all.reverse();
        self.items = all;
    }
    pub fn push(&mut self, s: &str) {
        self.remember(s, None);
        self.reset()
    }
    // Automatic starts can arrive while the user is browsing older prompts.
    // The cursor and the draft they left behind still belong to that editor.
    pub fn remember(&mut self, s: &str, command: Option<Mode>) {
        self.record(history_draft(s, command));
    }
    pub fn push_shell(&mut self, command: &str) {
        self.record(format!(
            "{}{command}",
            super::shell::Sharing::Shared.prefix()
        ));
        self.reset();
    }
    fn record(&mut self, draft: String) {
        if !draft.is_empty() && self.items.last() != Some(&draft) {
            self.items.push(draft);
        }
    }
    pub fn reset(&mut self) {
        self.at = None;
        self.draft.clear()
    }
    pub fn browsing(&self) -> bool {
        self.at.is_some()
    }
    pub fn recall(&mut self, up: bool, current: String) -> String {
        if self.items.is_empty() {
            return current;
        }
        let last = self.items.len() - 1;
        self.at = match (up, self.at) {
            (true, None) => {
                self.draft = current;
                Some(last)
            }
            (false, None) => return current,
            (true, Some(i)) => Some(i.saturating_sub(1)),
            (false, Some(i)) => (i < last).then_some(i + 1),
        };
        self.at
            .map(|i| self.items[i].clone())
            .unwrap_or_else(|| self.draft.clone())
    }
    pub fn search(&self, query: &str) -> Vec<&str> {
        let q = query.to_lowercase();
        self.items
            .iter()
            .rev()
            .filter(|s| s.to_lowercase().contains(&q))
            .map(String::as_str)
            .collect()
    }
}

#[cfg(test)]
mod tests;
