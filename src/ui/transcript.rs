//! A member's transcript is built from deltas, not terminal frames. Keep
//! reasoning identifiable even when hidden or only partly received.
use super::*;
mod viewport;

struct Row {
    line: Line<'static>,
    thinking: bool,
}

impl Row {
    fn text(text: String, thinking: bool) -> Self {
        let line = if thinking {
            Line::from(format!("  ┊ {text}")).fg(MUTED).italic()
        } else {
            Line::from(text)
        };
        Self { line, thinking }
    }

    fn visible(&self, show_thinking: bool) -> Option<Line<'static>> {
        (!self.thinking || show_thinking).then(|| self.line.clone())
    }
}

#[derive(Default)]
pub(super) struct Transcript {
    rows: Vec<Row>,
    layout: viewport::Reflow,
    partial: String,
    thinking: bool,
}

impl Transcript {
    pub(super) fn line_count(&self) -> usize {
        self.rows.len() + usize::from(!self.partial.is_empty())
    }

    pub(super) fn push(&mut self, line: Line<'static>) {
        self.rows.push(Row {
            line,
            thinking: false,
        });
    }

    pub(super) fn extend(&mut self, lines: impl Iterator<Item = Line<'static>>) {
        for line in lines {
            self.push(line);
        }
    }

    fn commit(&mut self) {
        let text = std::mem::take(&mut self.partial);
        self.rows.push(Row::text(text, self.thinking));
    }

    /// Yield just the newly completed lines for the main scrollback. Split
    /// only the incoming text, even on long runs of single-token deltas.
    pub(super) fn write(
        &mut self,
        chunk: &str,
        thinking: bool,
        show_thinking: bool,
    ) -> impl Iterator<Item = Line<'static>> {
        let first = self.rows.len();
        if self.thinking != thinking && !self.partial.is_empty() {
            self.commit();
        }
        self.thinking = thinking;
        for part in chunk.split_inclusive('\n') {
            if let Some(text) = part.strip_suffix('\n') {
                self.partial.push_str(text);
                self.commit();
            } else {
                self.partial.push_str(part);
            }
        }
        self.rows[first..]
            .iter()
            .filter_map(move |line| line.visible(show_thinking))
    }

    pub(super) fn finish(&mut self, show_thinking: bool) -> Option<Line<'static>> {
        if self.partial.is_empty() {
            return None;
        }
        self.commit();
        self.rows.last()?.visible(show_thinking)
    }

    pub(super) fn preview(&self, show_thinking: bool, max_bytes: usize) -> Option<Line<'static>> {
        if self.partial.is_empty() || (self.thinking && !show_thinking) {
            return None;
        }
        let start = self
            .partial
            .ceil_char_boundary(self.partial.len().saturating_sub(max_bytes));
        Some(Row::text(self.partial[start..].to_owned(), self.thinking).line)
    }

    fn visible(&self, show_thinking: bool) -> impl Iterator<Item = Line<'static>> {
        self.rows
            .iter()
            .filter_map(move |line| line.visible(show_thinking))
    }
}

impl Member {
    pub(super) fn visible_lines(&self, show_thinking: bool) -> impl Iterator<Item = Line<'static>> {
        self.transcript
            .visible(show_thinking)
            .chain(self.live_lines(show_thinking))
    }

    pub(super) fn live_lines(&self, show_thinking: bool) -> Vec<Line<'static>> {
        let recent = self.shell().map(|s| clean(&s.recent()));
        let output = recent
            .as_deref()
            .unwrap_or_default()
            .lines()
            .map(|s| Line::from(s.to_owned()).fg(MUTED));
        self.transcript
            .preview(show_thinking, usize::MAX)
            .into_iter()
            .chain(output)
            .collect()
    }
}

#[cfg(test)]
mod tests;
