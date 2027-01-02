//! Worker messages, drawn like pi's custom messages: a padded box with a
//! label above Markdown. Lines stay logical until the terminal width is known.
use super::*;
use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::Style,
    text::Span,
    widgets::{Paragraph, Widget, Wrap},
};

// The colors of pi's dark theme.
const BOX: Color = Color::Rgb(58, 48, 85);
const TEXT: Color = Color::Rgb(157, 165, 169);
const ACCENT: Color = Color::Rgb(167, 152, 215);
const HEADING: Color = Color::Rgb(205, 154, 34);
const LINK: Color = Color::Rgb(105, 173, 208);
const CODE: Color = Color::Rgb(104, 183, 141);
const ERROR: Color = Color::Rgb(234, 127, 129);
const QUOTE: &str = "│ ";

/// The first span of every line in a box is its gutter: an indent, a bullet or
/// a quote border. Wrapped text lines up after it.
fn row(gutter: impl Into<Span<'static>>, text: Vec<Span<'static>>) -> Line<'static> {
    let mut spans = vec![gutter.into()];
    spans.extend(text);
    Line::from(spans).style(Style::new().fg(TEXT).bg(BOX))
}

pub(super) fn boxed(label: &str, text: &str, failed: bool) -> Vec<Line<'static>> {
    let color = if failed { ERROR } else { ACCENT };
    let label = format!("[{}]", clean(label)).fg(color).bold();
    let mut lines = vec![
        Line::default(),
        row("", vec![]),
        row("", vec![label]),
        row("", vec![]),
    ];
    lines.extend(markdown(&clean(text).replace('\t', "    ")));
    lines.push(row("", vec![]));
    lines
}

fn markdown(text: &str) -> Vec<Line<'static>> {
    let mut lines = vec![];
    let mut fence: Option<&str> = None;
    for line in text.trim().lines() {
        let body = line.trim_start();
        let indent = &line[..line.len() - body.len()];
        let ticks = &body[..body.len() - body.trim_start_matches('`').len()];
        if let Some(open) = fence {
            if ticks.len() >= open.len() && body.trim_end() == ticks {
                fence = None;
                lines.push(row(indent.to_owned(), vec![ticks.to_owned().fg(TEXT)]));
            } else {
                lines.push(row("  ", vec![line.to_owned().fg(CODE)]));
            }
            continue;
        }
        if ticks.len() >= 3 && !body[ticks.len()..].contains('`') {
            fence = Some(ticks);
            lines.push(row(indent.to_owned(), vec![body.to_owned().fg(TEXT)]));
            continue;
        }
        let level = body.len() - body.trim_start_matches('#').len();
        let style = Style::new();
        if (1..=6).contains(&level) && body[level..].starts_with(' ') {
            let mut style = style.fg(HEADING).bold();
            if level == 1 {
                style = style.underlined();
            }
            let title = if level < 3 { &body[level + 1..] } else { body };
            lines.push(row("", inline(title.trim(), style)));
        } else if matches!(body.trim_end(), "---" | "***" | "___") {
            lines.push(row("", vec!["───".fg(TEXT)]));
        } else if let Some(quote) = body.strip_prefix('>') {
            lines.push(row(QUOTE, inline(quote.trim_start(), style.italic())));
        } else if let Some(n) = bullet(body) {
            let marker = if body.starts_with(['-', '*', '+']) {
                "- "
            } else {
                &body[..n]
            };
            lines.push(row(
                format!("{indent}{marker}").fg(ACCENT),
                inline(&body[n..], style),
            ));
        } else {
            lines.push(row(indent.to_owned(), inline(body, style)));
        }
    }
    lines
}

/// The length of a list marker, including the space after it.
fn bullet(text: &str) -> Option<usize> {
    if ["- ", "* ", "+ "].iter().any(|s| text.starts_with(s)) {
        return Some(2);
    }
    let digits = text.bytes().take_while(u8::is_ascii_digit).count();
    let rest = &text[digits..];
    ((1..=9).contains(&digits) && (rest.starts_with(". ") || rest.starts_with(") ")))
        .then_some(digits + 2)
}

/// Style the spans that have a clear end. Anything else, such as a glob or an
/// unfinished marker, stays exactly as the worker wrote it.
fn inline(text: &str, style: Style) -> Vec<Span<'static>> {
    let mut out = vec![];
    let mut plain = 0;
    let mut at = 0;
    while at < text.len() {
        let rest = &text[at..];
        let before = text[..at].chars().next_back();
        let found = if rest.starts_with('`') {
            code(rest, style)
        } else if rest.starts_with("**") {
            emphasis(rest, "**", before, style.bold())
        } else if rest.starts_with('*') {
            emphasis(rest, "*", before, style.italic())
        } else if rest.starts_with('[') {
            link(rest, style)
        } else {
            None
        };
        if let Some((spans, len)) = found {
            if plain < at {
                out.push(Span::styled(text[plain..at].to_owned(), style));
            }
            out.extend(spans);
            at += len;
            plain = at;
        } else {
            // Skip a whole run, so "**" is never retried as "*".
            let c = rest.chars().next().unwrap();
            at += if matches!(c, '`' | '*') {
                rest.len() - rest.trim_start_matches(c).len()
            } else {
                c.len_utf8()
            };
        }
    }
    if plain < text.len() {
        out.push(Span::styled(text[plain..].to_owned(), style));
    }
    out
}

type Found = Option<(Vec<Span<'static>>, usize)>;

fn code(text: &str, style: Style) -> Found {
    let n = text.len() - text.trim_start_matches('`').len();
    let mut at = n;
    loop {
        let start = at + text[at..].find('`')?;
        let run = text[start..].len() - text[start..].trim_start_matches('`').len();
        at = start + run;
        if run == n {
            let body = &text[n..start];
            let inner = body
                .strip_prefix(' ')
                .and_then(|s| s.strip_suffix(' '))
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(body);
            return Some((vec![Span::styled(inner.to_owned(), style.fg(ACCENT))], at));
        }
    }
}

fn emphasis(text: &str, mark: &str, before: Option<char>, style: Style) -> Found {
    let word = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
    let body = &text[mark.len()..];
    if word(before) || body.starts_with(|c: char| c.is_whitespace() || matches!(c, '*' | '/' | '.'))
    {
        return None;
    }
    let end = body.match_indices(mark).map(|(i, _)| i).find(|&i| {
        let last = body[..i].chars().next_back();
        let next = body[i + mark.len()..].chars().next();
        last.is_some_and(|c| !c.is_whitespace() && !matches!(c, '*' | '/'))
            && !word(next)
            && next != Some('*')
    })?;
    Some((inline(&body[..end], style), end + 2 * mark.len()))
}

fn link(text: &str, style: Style) -> Found {
    let (label, rest) = text[1..].split_once("](")?;
    let (url, _) = rest.split_once(')')?;
    if label.is_empty() || label.contains(['[', ']']) || url.contains(char::is_whitespace) {
        return None;
    }
    let mut spans = inline(label, style.fg(LINK).underlined());
    if label != url {
        spans.push(Span::styled(format!(" ({url})"), style.fg(TEXT)));
    }
    Some((spans, label.len() + url.len() + 4))
}

/// Lay out one line of a box at the current width, with a column of padding on
/// each side. Other lines return None and are left for the terminal to wrap.
pub(super) fn layout(line: &Line<'_>, width: u16) -> Option<Buffer> {
    if line.style.bg != Some(BOX) {
        return None;
    }
    let (gutter, text) = line.spans.split_first()?;
    let pad = u16::from(width > 2);
    let room = (width - 2 * pad).max(1);
    // Deep indents must still leave room for text on a phone.
    let indent = (gutter.width() as u16).min(room / 2);
    let text = Paragraph::new(Line::from(text.to_vec())).wrap(Wrap { trim: false });
    let inner = room - indent;
    let height = text.line_count(inner).clamp(1, u16::MAX.into()) as u16;
    let mut buffer = Buffer::empty(Rect::new(0, 0, width, height));
    buffer.set_style(buffer.area, line.style);
    let rows = if gutter.content == QUOTE { height } else { 1 };
    for y in 0..rows {
        buffer.set_span(pad, y, gutter, indent);
    }
    text.render(Rect::new(pad + indent, 0, inner, height), &mut buffer);
    Some(buffer)
}

#[cfg(test)]
mod tests;
