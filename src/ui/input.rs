use ratatui::style::{Color, Modifier, Style};
use ratatui_textarea::{TextArea, WrapMode};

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
            .chain(newest_first)
            .filter(|s| seen.insert(s.clone()))
            .collect::<Vec<_>>();
        all.reverse();
        self.items = all;
    }
    pub fn push(&mut self, s: &str) {
        if !s.is_empty() && self.items.last().is_none_or(|last| last != s) {
            self.items.push(s.into())
        }
        self.reset()
    }
    pub fn reset(&mut self) {
        self.at = None;
        self.draft.clear()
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
