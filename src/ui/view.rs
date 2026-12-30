//! Own the terminal and switch between inline and full-screen rendering.
use super::*;
use crossterm::{
    cursor::Show,
    event::{DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste},
    execute,
    terminal::{self, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{Terminal, backend::CrosstermBackend};
mod activity_view;
mod footer;
mod panel;
mod status;
pub(super) use footer::footer;
pub(super) use panel::panel;
use status::status;
use std::io::{Stdout, stdout};
type Term = Terminal<CrosstermBackend<Stdout>>;
pub(super) const MINT: Color = Color::Rgb(77, 201, 169);
pub(super) const MUTED: Color = Color::Rgb(131, 146, 164);
pub(super) const LILAC: Color = Color::Rgb(169, 148, 240);
pub(super) const GOLD: Color = Color::Rgb(232, 172, 84);
const INK: Color = Color::Rgb(24, 34, 42);
struct Guard;
impl Drop for Guard {
    fn drop(&mut self) {
        let _ = execute!(stdout(), DisableBracketedPaste, Show);
        let _ = terminal::disable_raw_mode();
    }
}
pub(super) struct Screen {
    main: inline::Inline,
    overlay: Option<Term>,
    _guard: Guard,
}
impl Screen {
    pub fn new() -> Result<Self> {
        terminal::enable_raw_mode()?;
        let guard = Guard;
        execute!(stdout(), DisableMouseCapture, EnableBracketedPaste)?;
        Ok(Self {
            main: inline::Inline::default(),
            overlay: None,
            _guard: guard,
        })
    }
    fn close_panel(&mut self) -> Result<()> {
        if self.overlay.take().is_some() {
            execute!(stdout(), LeaveAlternateScreen)?;
            self.main.invalidate()
        }
        Ok(())
    }
    pub fn draw(&mut self, ui: &mut Ui) -> Result<()> {
        if ui.panel != Panel::None {
            if self.overlay.is_none() {
                let mut term = Terminal::new(CrosstermBackend::new(stdout()))?;
                execute!(stdout(), EnterAlternateScreen)?;
                term.clear()?;
                self.overlay = Some(term);
            }
            self.overlay.as_mut().unwrap().draw(|f| panel(f, ui))?;
            return Ok(());
        }
        self.close_panel()?;
        self.main.draw(ui)?;
        Ok(())
    }
}
impl Drop for Screen {
    fn drop(&mut self) {
        let _ = self.close_panel();
        let _ = execute!(
            stdout(),
            crossterm::style::Print("\r"),
            terminal::Clear(terminal::ClearType::FromCursorDown)
        );
    }
}

#[cfg(test)]
mod tests;
