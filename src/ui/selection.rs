//! A selection is a frozen snapshot of logical lines, before terminal wrapping.
//! Native terminal selection also remains enabled throughout the application.
use super::*;
use ratatui::{
    Frame,
    layout::{Constraint::*, Layout},
    style::Style,
    widgets::Paragraph,
};
use ratatui_textarea::{CursorMove as Move, Scrolling};

pub(super) const ANSWER_HINT: &str = "  /answer or Alt-R · read in full";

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
    back: Bookmark,
    reading: bool,
}
impl Selection {
    fn text(&self) -> String {
        if self.reading {
            return self.area.lines().join("\n");
        }
        input::selected_text(&self.area)
            .unwrap_or_else(|| self.area.lines()[self.area.cursor().0].clone())
    }

    fn scroll_answer(&mut self, code: K) {
        match code {
            K::Up | K::Char('k') => self.area.scroll((-1, 0)),
            K::Down | K::Char('j') => self.area.scroll((1, 0)),
            K::PageUp | K::Char('u') => self.area.scroll(Scrolling::PageUp),
            K::PageDown | K::Char(' ') => self.area.scroll(Scrolling::PageDown),
            K::Home | K::Char('g') => {
                self.area.move_cursor(Move::Top);
                self.area.move_cursor(Move::Head);
            }
            K::End | K::Char('G') => {
                self.area.move_cursor(Move::Bottom);
                self.area.move_cursor(Move::End);
            }
            _ => (),
        }
    }
}

impl Ui {
    // Snapshot the complete answer independently of scrollback and tool
    // previews. A queued turn may finish while the user is still reading.
    pub(super) fn read_answer(&mut self) {
        if !self.inputs.is_empty() {
            self.hint = "Answer the question first".into();
            return;
        }
        if self.last_answer.is_empty() {
            self.hint = "No answer yet".into();
            return;
        }
        let mut area = TextArea::from(self.last_answer.split('\n'));
        area.set_wrap_mode(ratatui_textarea::WrapMode::WordOrGlyph);
        area.set_cursor_style(Style::default());
        area.set_cursor_line_style(Style::default());
        self.selection = Some(Selection {
            area,
            back: self.bookmark(),
            reading: true,
        });
        self.open(Panel::Select);
    }

    pub(super) fn agent_lines(&self) -> Option<Vec<String>> {
        let m = self.members.values().nth(self.index)?;
        Some(
            m.visible_lines(self.thinking)
                .map(|line| line.to_string())
                .collect(),
        )
    }
    pub(super) fn select_output(&mut self) {
        let mut lines: Vec<String> = if self.panel == Panel::Agents {
            self.agent_lines().unwrap_or_default()
        } else {
            let mut lines: Vec<_> = self.scrollback.lines.iter().cloned().collect();
            lines.extend(self.pending.iter().map(ToString::to_string));
            if let Some(m) = self.members.get("lead")
                && let Some(line) = m.transcript.preview(self.thinking, usize::MAX)
            {
                lines.push(line.to_string())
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
            back: self.bookmark(),
            reading: false,
        });
        self.open(Panel::Select);
    }
    pub(super) fn select_key(&mut self, k: KeyEvent) {
        let s = self.selection.as_mut().unwrap();
        let code = if s.reading && k.code == K::Char('r') && k.modifiers.contains(Mod::ALT) {
            K::Esc
        } else {
            k.code
        };
        match code {
            K::Esc | K::Char('q') => {
                let snapshot = self.selection.take().unwrap();
                self.return_to(snapshot.back);
            }
            K::Enter | K::Char('c' | 'y' | 'C') => {
                let text = s.text();
                self.hint = match self.clipboard.copy(&text) {
                    Ok(msg) => msg.to_owned(),
                    Err(e) => e.to_string(),
                };
            }
            code if s.reading => s.scroll_answer(code),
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
    if s.reading {
        f.render_widget(" Last answer".fg(MINT).bold(), title);
        f.render_widget(&s.area, body);
        let keys = if !ui.hint.is_empty() {
            ui.hint.as_str()
        } else if f.area().width < 64 {
            " ↑↓ scroll · PgUp/PgDn\n c copy all · q back"
        } else {
            " ↑↓ scroll   PgUp/PgDn   Home/End   c copy all   Esc back"
        };
        f.render_widget(Paragraph::new(keys).fg(MUTED), hint);
        return;
    }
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
mod tests;
