//! Like ajent, give committed lines to the terminal intact. Only the small
//! Ratatui footer is mutable. The hidden cursor rests at its top-left cell
//! so a resize never requires guessing how many rows of history reflowed.
use super::*;
use crossterm::{
    cursor::{Hide, MoveDown, MoveUp},
    queue,
    style::{ResetColor, SetStyle},
    terminal::{BeginSynchronizedUpdate, Clear, ClearType, EndSynchronizedUpdate},
};
use ratatui::{
    Terminal,
    backend::{IntoCrossterm, TestBackend},
    buffer::{Cell, CellWidth},
    style::Style,
};
use std::io::Write;

#[derive(Default)]
pub(super) struct Inline {
    size: (u16, u16),
    surface: Option<Terminal<TestBackend>>,
    previous: Vec<Vec<u8>>,
}
impl Inline {
    pub fn invalidate(&mut self) {
        self.previous.clear()
    }

    pub fn draw(&mut self, ui: &mut Ui) -> Result<()> {
        let (cols, rows) = crossterm::terminal::size()?;
        let size = (cols.saturating_sub(1).max(1), rows.clamp(1, 6));
        if self.size != size || self.surface.is_none() {
            self.surface = Some(Terminal::new(TestBackend::new(size.0, size.1))?);
            self.size = size;
            self.invalidate();
        }
        let frame = self
            .surface
            .as_mut()
            .unwrap()
            .draw(|f| view::footer(f, ui))?;
        let rows = frame
            .buffer
            .content
            .chunks(size.0 as usize)
            .map(render_row)
            .collect::<io::Result<Vec<_>>>()?;
        let out = paint(&ui.pending, &self.previous, &rows)?;
        if !out.is_empty() {
            let mut stdout = io::stdout().lock();
            stdout.write_all(&out)?;
            stdout.flush()?;
            self.previous = rows;
            ui.scrollback.push(&ui.pending);
            ui.pending.clear();
        }
        Ok(())
    }
}

fn history(out: &mut Vec<u8>, lines: &[Line<'_>]) -> io::Result<()> {
    for line in lines {
        for span in &line.spans {
            let style = line.style.patch(span.style);
            if style != Style::default() {
                queue!(out, SetStyle(style.into_crossterm()))?;
            }
            // Even if an upstream tool missed sanitizing terminal escapes,
            // model text can never emit control sequences or move the cursor.
            for ch in span.content.chars() {
                match ch {
                    '\t' => out.extend_from_slice(b"    "),
                    '\n' => out.extend_from_slice(b"\r\n"),
                    c if c.is_control() => (),
                    c => out.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes()),
                }
            }
            if style != Style::default() {
                queue!(out, ResetColor)?;
            }
        }
        out.extend_from_slice(b"\r\n");
    }
    Ok(())
}

fn render_row(cells: &[Cell]) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut active = None;
    let mut x = 0;
    let end = cells
        .iter()
        .rposition(|c| c.symbol() != " " || c.bg != Color::Reset || !c.modifier.is_empty())
        .map_or(0, |x| x + 1);
    while x < end {
        let cell = &cells[x];
        let style = cell.style();
        if active != Some(style) {
            queue!(out, ResetColor, SetStyle(style.into_crossterm()))?;
            active = Some(style);
        }
        let text = cell.symbol();
        if text.chars().any(char::is_control) {
            out.push(b' ');
        } else {
            out.extend_from_slice(text.as_bytes());
        }
        x += usize::from(cell.cell_width().max(1));
    }
    if active.is_some() {
        queue!(out, ResetColor)?;
    }
    Ok(out)
}

fn paint(lines: &[Line<'_>], previous: &[Vec<u8>], rows: &[Vec<u8>]) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    if lines.is_empty() && rows == previous {
        return Ok(out);
    }
    queue!(out, BeginSynchronizedUpdate, Hide)?;
    out.push(b'\r');
    let mut y = 0;
    if !lines.is_empty() || previous.len() != rows.len() {
        queue!(out, Clear(ClearType::FromCursorDown))?;
        history(&mut out, lines)?;
        for (i, row) in rows.iter().enumerate() {
            if i > 0 {
                out.extend_from_slice(b"\r\n");
            }
            out.extend_from_slice(row);
            y = i;
        }
    } else {
        for (i, row) in rows.iter().enumerate() {
            if *row == previous[i] {
                continue;
            }
            if i > y {
                queue!(out, MoveDown((i - y) as u16))?;
            }
            out.push(b'\r');
            queue!(out, Clear(ClearType::CurrentLine))?;
            out.extend_from_slice(row);
            y = i;
        }
    }
    out.push(b'\r');
    if y > 0 {
        queue!(out, MoveUp(y as u16))?;
    }
    queue!(out, EndSynchronizedUpdate)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn logical_history_survives_terminal_wrap_without_padding_or_control_bytes() {
        let long = "a long paragraph 雪 and λ ".repeat(50);
        let mut out = Vec::new();
        history(
            &mut out,
            &[
                Line::from(long.clone()),
                Line::from("a\tb\u{1b}[2J\rc"),
                Line::default(),
            ],
        )
        .unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            format!("{long}\r\na    b[2Jc\r\n\r\n")
        );
    }
    #[test]
    fn diff_never_replays_history_or_idle_frames() {
        let first = vec![b"footer".to_vec(), b"busy".to_vec(), vec![]];
        let mut next = first.clone();
        next[1] = b"reply".to_vec();
        let frame = paint(&[Line::from("once")], &[], &first).unwrap();
        assert!(String::from_utf8(frame).unwrap().contains("once\r\nfooter"));
        assert!(paint(&[], &first, &first).unwrap().is_empty());
        let changed = String::from_utf8(paint(&[], &first, &next).unwrap()).unwrap();
        assert!(!changed.contains("footer") && !changed.contains("once"));
        assert!(changed.contains("reply"));
        assert!(!changed.contains('\n'));
    }
    #[test]
    fn wide_glyph_has_no_spurious_space_and_blank_cursor_survives() {
        let mut row = vec![
            Cell::new("雪"),
            Cell::default(),
            Cell::new("x"),
            Cell::default(),
        ];
        assert!(
            String::from_utf8(render_row(&row).unwrap())
                .unwrap()
                .contains("雪x\x1b")
        );
        row[3].set_style(Style::new().reversed());
        assert!(
            String::from_utf8(render_row(&row).unwrap())
                .unwrap()
                .contains("m \x1b")
        );
    }
}
