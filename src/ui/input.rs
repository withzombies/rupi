use ratatui::style::{Color, Modifier, Style};
use ratatui_textarea::{TextArea, WrapMode};

pub(super) fn released(event: &super::event::Event) -> bool {
    matches!(event, super::event::Event::Key(k) if k.kind == super::event::KeyEventKind::Release)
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

#[derive(Default)]
pub(super) struct History {
    items: Vec<String>,
    at: Option<usize>,
    draft: String,
}
impl History {
    pub fn older(&mut self, newest_first: Vec<String>) {
        let mut seen = std::collections::HashSet::new();
        let mut all = std::mem::take(&mut self.items)
            .into_iter()
            .rev()
            .chain(newest_first.into_iter().map(|s| quote_prompt(&s)))
            .filter(|s| seen.insert(s.clone()))
            .collect::<Vec<_>>();
        all.reverse();
        self.items = all;
    }
    pub fn push(&mut self, s: &str) {
        self.remember(s);
        self.reset()
    }
    // Automatic starts can arrive while the user is browsing older prompts.
    // The cursor and the draft they left behind still belong to that editor.
    pub fn remember(&mut self, s: &str) {
        self.record(quote_prompt(s));
    }
    pub fn push_shell(&mut self, command: &str) {
        self.record(format!("!{command}"));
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
#[test]
fn up_down_and_reverse_search() {
    let mut h = History::default();
    h.push("read file");
    h.push("test");
    h.push("read more");
    assert_eq!(h.recall(true, "draft".into()), "read more");
    assert_eq!(h.recall(true, "read more".into()), "test");
    assert_eq!(h.recall(false, "test".into()), "read more");
    assert_eq!(h.recall(false, "read more".into()), "draft");
    assert_eq!(h.search("READ"), ["read more", "read file"]);
}

#[test]
fn older_prompts_are_deduplicated_and_never_displace_the_draft() {
    let mut h = History::default();
    h.push("recent");
    h.older(vec![
        "recent".into(),
        "prior".into(),
        "prior".into(),
        "old".into(),
    ]);
    assert_eq!(h.search(""), ["recent", "prior", "old"]);
    assert_eq!(h.recall(true, "unfinished".into()), "recent");
    assert_eq!(h.recall(false, "".into()), "unfinished");
}

#[cfg(test)]
mod navigation {
    use super::super::*;
    use crate::ui::{testing::ui, view::tests::render};

    #[test]
    fn control_a_e_move_to_logical_line_edges_while_wrapped() {
        let mut ui = ui();
        let second = "λ雪 hello world ".repeat(6);
        ui.edit = editor(&format!("first\n{second}"));
        render(&mut ui, 32, 6);
        ui.key(KeyEvent::new(K::Char('a'), Mod::CONTROL));
        assert_eq!((ui.edit.cursor().0, ui.edit.cursor().1), (1, 0));
        ui.key(KeyEvent::new(K::Char('f'), Mod::CONTROL));
        assert_eq!(ui.edit.cursor().1, 1);
        ui.key(KeyEvent::new(K::Char('e'), Mod::CONTROL));
        assert_eq!(
            (ui.edit.cursor().0, ui.edit.cursor().1),
            (1, second.chars().count())
        );
        ui.key(KeyEvent::new(K::Char('b'), Mod::CONTROL));
        assert_eq!(ui.edit.cursor().1, second.chars().count() - 1);
    }
    #[test]
    fn control_a_e_edit_a_live_command_at_both_ends() {
        let mut ui = ui();
        ui.commands.set_live("post ping");
        for (c, m) in [
            ('a', Mod::CONTROL),
            ('/', Mod::NONE),
            ('e', Mod::CONTROL),
            ('!', Mod::NONE),
        ] {
            ui.key(KeyEvent::new(K::Char(c), m));
        }
        assert_eq!(ui.commands.live(), "/post ping!");
    }
}
