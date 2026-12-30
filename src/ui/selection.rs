//! A selection is a frozen snapshot of logical lines, before terminal wrapping.
//! Native terminal selection also remains enabled throughout the application.
use super::*;
use ratatui::{
    Frame,
    layout::{Constraint::*, Layout},
    style::{Modifier, Style},
    widgets::Paragraph,
};
use ratatui_textarea::CursorMove as Move;

#[derive(Default)]
pub(super) struct Scrollback {
    lines: VecDeque<String>,
    bytes: usize,
}
impl Scrollback {
    pub fn push(&mut self, lines: &[Line<'_>]) {
        for line in lines {
            let text = line.to_string();
            self.bytes += text.len();
            self.lines.push_back(text);
        }
        while self.lines.len() > 5000 || self.bytes > 1024 * 1024 && self.lines.len() > 1 {
            self.bytes -= self.lines.pop_front().unwrap().len();
        }
    }
}
pub(super) struct Selection {
    area: TextArea<'static>,
    back: (Panel, usize, usize),
}
impl Selection {
    fn text(&self) -> String {
        input::selected_text(&self.area)
            .unwrap_or_else(|| self.area.lines()[self.area.cursor().0].clone())
    }
}

impl Ui {
    pub(super) fn agent_lines(&self) -> Option<Vec<String>> {
        let m = self.members.values().nth(self.index)?;
        let mut lines: Vec<_> = m
            .lines
            .iter()
            .filter(|l| self.thinking || !l.style.add_modifier.contains(Modifier::ITALIC))
            .map(ToString::to_string)
            .collect();
        if (!m.thinking || self.thinking) && !m.partial.is_empty() {
            lines.push(m.partial.clone())
        }
        Some(lines)
    }
    pub(super) fn select_output(&mut self) {
        let mut lines: Vec<String> = if self.panel == Panel::Agents {
            self.agent_lines().unwrap_or_default()
        } else {
            let mut lines: Vec<_> = self.scrollback.lines.iter().cloned().collect();
            lines.extend(self.pending.iter().map(ToString::to_string));
            if let Some(m) = self.members.get("lead")
                && (!m.thinking || self.thinking)
            {
                lines.push(m.partial.clone())
            }
            lines
        };
        while lines.last().is_some_and(String::is_empty) {
            lines.pop();
        }
        if lines.is_empty() {
            self.hint = "Nothing to select yet".into();
            return;
        }
        let mut area = TextArea::from(lines);
        area.set_wrap_mode(ratatui_textarea::WrapMode::WordOrGlyph);
        area.set_cursor_line_style(Style::new().fg(MINT));
        area.set_selection_style(Style::new().fg(Color::Black).bg(MINT));
        area.move_cursor(Move::Bottom);
        area.move_cursor(Move::Head);
        self.selection = Some(Selection {
            area,
            back: (self.panel, self.index, self.scroll),
        });
        self.open(Panel::Select);
    }
    pub(super) fn select_key(&mut self, k: KeyEvent) {
        let s = self.selection.as_mut().unwrap();
        match k.code {
            K::Esc | K::Char('q') => {
                (self.panel, self.index, self.scroll) = s.back;
                self.selection = None;
            }
            K::Enter | K::Char('c' | 'y' | 'C') => {
                let text = s.text();
                self.hint = match self.clipboard.copy(&text) {
                    Ok(msg) => msg.to_owned(),
                    Err(e) => e.to_string(),
                };
            }
            K::Char('a') => s.area.select_all(),
            K::Char('v') => {
                if s.area.is_selecting() {
                    s.area.cancel_selection()
                } else {
                    s.area.start_selection()
                }
            }
            key => {
                let (motion, n) = match key {
                    K::Up | K::Char('k') => (Move::Up, 1),
                    K::Down | K::Char('j') => (Move::Down, 1),
                    K::Left | K::Char('h') => (Move::Back, 1),
                    K::Right | K::Char('l') => (Move::Forward, 1),
                    K::Char('w') => (Move::WordForward, 1),
                    K::Char('b') => (Move::WordBack, 1),
                    K::Char('g') => (Move::Top, 1),
                    K::Char('G') => (Move::Bottom, 1),
                    K::Home | K::Char('0') => (Move::Head, 1),
                    K::End | K::Char('$') => (Move::End, 1),
                    K::PageDown | K::Char(' ') => (Move::Down, 8),
                    K::PageUp | K::Char('u') => (Move::Up, 8),
                    _ => return,
                };
                if k.modifiers.contains(Mod::SHIFT)
                    && !s.area.is_selecting()
                    && !matches!(key, K::Char(_))
                {
                    s.area.start_selection()
                }
                for _ in 0..n {
                    s.area.move_cursor(motion)
                }
            }
        }
    }
}

pub(super) fn draw(f: &mut Frame, ui: &Ui) {
    let Some(s) = &ui.selection else { return };
    let [title, body, hint] = Layout::vertical([
        Length(1),
        Min(1),
        Length(if f.area().width < 64 { 2 } else { 1 }),
    ])
    .areas(f.area());
    f.render_widget(
        format!(
            " Copy text  ·  {}/{}",
            s.area.cursor().0 + 1,
            s.area.lines().len()
        )
        .fg(MINT)
        .bold(),
        title,
    );
    f.render_widget(&s.area, body);
    let keys = if !ui.hint.is_empty() {
        ui.hint.as_str()
    } else if f.area().width < 64 {
        " hjkl move · v mark · a all\n c copy · q back"
    } else {
        " Arrows move   v mark   a all   c copy range or line   q back"
    };
    f.render_widget(Paragraph::new(keys).fg(GOLD), hint)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::{testing::ui, view::tests::render};
    #[test]
    fn copy_mode_freezes_logical_lines_and_supports_unicode_ranges() {
        let mut u = ui();
        u.scrollback.push(&[
            Line::from("First"),
            Line::from("λ雪 with a very long wrapped line of text"),
        ]);
        u.select_output();
        assert!(render(&mut u, 28, 9).contains("Copy text"));
        u.scrollback.push(&[Line::from("later update")]);
        for c in ['0', 'v', 'l', 'l'] {
            u.select_key(KeyEvent::new(K::Char(c), Mod::NONE))
        }
        let selection = u.selection.as_mut().unwrap();
        assert_eq!(selection.text(), "λ雪");
        selection.area.select_all();
        assert_eq!(
            selection.text(),
            "First\nλ雪 with a very long wrapped line of text"
        );
        u.select_key(KeyEvent::new(K::Char('y'), Mod::NONE));
        let clipboard::Content::Text(copied) = u.clipboard.paste().unwrap() else {
            panic!("expected a copied transcript");
        };
        assert_eq!(copied, "First\nλ雪 with a very long wrapped line of text");
        u.select_key(KeyEvent::new(K::Char('q'), Mod::NONE));
        assert!(u.panel == Panel::None)
    }
}
