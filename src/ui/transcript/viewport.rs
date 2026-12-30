//! Committed transcript rows are append-only. Remember their wrapped positions
//! so a refresh or a scroll only has to lay out the visible lines again.
use super::*;
use ratatui::{
    layout::Rect,
    text::Text,
    widgets::{Paragraph, Wrap},
};

#[derive(Default)]
pub(super) struct Reflow {
    width: u16,
    thinking: bool,
    measured: usize,
    // Exclusive bottom of each visible line and the original logical row.
    ends: Vec<(usize, usize)>,
}

fn wrapped(lines: impl Into<Text<'static>>) -> Paragraph<'static> {
    Paragraph::new(lines).wrap(Wrap { trim: false })
}

impl Reflow {
    fn height(&self) -> usize {
        self.ends.last().map_or(0, |&(end, _)| end)
    }

    fn update(&mut self, rows: &[Row], thinking: bool, width: u16) {
        if (self.width, self.thinking) != (width, thinking) {
            self.width = width;
            self.thinking = thinking;
            self.measured = 0;
            self.ends.clear();
        }
        for (index, row) in rows.iter().enumerate().skip(self.measured) {
            if let Some(line) = row.visible(thinking) {
                let end = self.height() + wrapped(line).line_count(width);
                self.ends.push((end, index));
            }
        }
        self.measured = rows.len();
    }
}

impl Transcript {
    pub(in crate::ui) fn viewport(
        &mut self,
        thinking: bool,
        area: Rect,
        scroll: &mut Scroll,
        tail: Vec<Line<'static>>,
    ) -> Paragraph<'static> {
        let width = area.width.max(1);
        let height = usize::from(area.height);
        let layout = &mut self.layout;
        layout.update(&self.rows, thinking, width);
        // Incomplete deltas and shell previews can change without committing a row.
        let total = layout.height() + wrapped(tail.clone()).line_count(width);
        let top = scroll.position(total.saturating_sub(height));
        let bottom = top + height;
        let start = layout.ends.partition_point(|&(end, _)| end <= top);
        let origin = layout.ends[..start].last().map_or(0, |&(end, _)| end);
        let mut lines = Vec::new();
        for &(end, i) in &layout.ends[start..] {
            lines.push(self.rows[i].line.clone());
            if end >= bottom {
                break;
            }
        }
        if bottom > layout.height() {
            lines.extend(tail);
        }
        // Only the offset within the first visible line uses terminal coordinates.
        wrapped(lines).scroll(((top - origin).try_into().unwrap_or(u16::MAX), 0))
    }
}
