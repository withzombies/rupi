//! File proposals for terminal scrollback. Work only from the tool arguments.
//! An edit can be a substring, so only writes have known file line numbers.
use super::*;
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
};
use rupi::http::{FileField, FilePreview};
use similar::{Algorithm, ChangeTag, capture_diff_slices_deadline, group_diff_ops};

pub(super) const ADDED: Color = Color::Rgb(126, 211, 137);
pub(super) const REMOVED: Color = Color::Rgb(248, 128, 128);
const EDGE: usize = 12;

/// The tail of a single field belongs to the current request. It never
/// enters the transcript, even if the provider drops the connection.
pub(super) struct Draft {
    at: Instant,
    field: FileField,
    path: String,
    lines: Vec<String>,
}

impl Draft {
    pub fn new(preview: FilePreview<'_>) -> Self {
        let mut lines: Vec<_> = preview.text.lines().rev().take(4).map(code).collect();
        lines.reverse();
        Self {
            at: Instant::now(),
            field: preview.field,
            path: activity::short_path(preview.path),
            lines,
        }
    }

    pub fn height(&self) -> u16 {
        1 + self.lines.len() as u16
    }

    fn heading(&self, owner: &str) -> (Line<'static>, &'static str, Color) {
        let (tool, mark, color) = match self.field {
            FileField::Content => ("write", "+", ADDED),
            FileField::OldText => ("edit", "−", REMOVED),
            FileField::NewText => ("edit", "+", ADDED),
        };
        let title = Line::from(vec![
            "  ⋯ ".fg(MUTED),
            format!("{owner} · ").fg(LILAC),
            tool.fg(MINT).bold(),
            "  ".fg(MUTED),
        ]);
        (title, mark, color)
    }

    /// Only the visible tail of the agent panel gets these provisional
    /// lines. They disappear on retry and stay out of the copyable history.
    pub fn live_lines(&self, owner: &str) -> impl Iterator<Item = Line<'static>> {
        let (mut title, mark, color) = self.heading(owner);
        title.spans.push(self.path.clone().fg(MUTED));
        std::iter::once(title).chain(
            self.lines
                .iter()
                .map(move |text| Line::from(format!("    {mark} {text}")).fg(color)),
        )
    }

    pub fn draw(&self, f: &mut Frame, owner: &str, area: Rect) {
        let (title, mark, color) = self.heading(owner);
        let [head, body] =
            Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(area);
        draw_tail(f, head, title, Line::from(self.path.as_str()).fg(MUTED));
        let start = self.lines.len().saturating_sub(usize::from(body.height));
        for (row, text) in body.rows().zip(&self.lines[start..]) {
            let prefix = Line::from(format!("    {mark} ")).fg(color);
            draw_tail(f, row, prefix, Line::from(text.as_str()).fg(color));
        }
    }
}

fn draw_tail(f: &mut Frame, row: Rect, mut prefix: Line<'_>, line: Line<'_>) {
    let clipped = prefix.width() + line.width() > usize::from(row.width);
    if clipped {
        prefix.spans.push("…".fg(MUTED));
    }
    let [gutter, body] = Layout::horizontal([
        Constraint::Length(prefix.width() as u16),
        Constraint::Min(0),
    ])
    .areas(row);
    f.render_widget(prefix, gutter);
    f.render_widget(if clipped { line.right_aligned() } else { line }, body);
}

impl Ui {
    pub(super) fn file_draft(&self) -> Option<(&str, &Draft)> {
        self.members
            .iter()
            .filter_map(|(who, m)| Some((who.as_str(), m.draft()?)))
            .max_by_key(|(_, draft)| draft.at)
    }
}

fn code(text: &str) -> String {
    let text = text.trim_end_matches(['\r', '\n']);
    let visible = if text.len() > 320 {
        let first = text.floor_char_boundary(160);
        let last = text.ceil_char_boundary(text.len() - 160);
        format!("{}…{}", clean(&text[..first]), clean(&text[last..]))
    } else {
        clean(text)
    };
    visible.replace('\t', "    ")
}

struct Row<'a> {
    tag: ChangeTag,
    text: &'a str,
    hunk: bool,
}

/// Keep the edges while counting source lines. Hunk separators don't
/// consume the code budget or inflate the number of omitted lines.
#[derive(Default)]
struct Excerpt<'a> {
    first: Vec<Row<'a>>,
    last: VecDeque<Row<'a>>,
    count: usize,
}

impl<'a> Excerpt<'a> {
    fn push(&mut self, tag: ChangeTag, text: &'a str, hunk: bool) {
        let row = Row { tag, text, hunk };
        self.count += 1;
        if self.first.len() < EDGE {
            self.first.push(row);
        } else {
            if self.last.len() == EDGE {
                self.last.pop_front();
            }
            self.last.push_back(row);
        }
    }
}

pub(super) fn preview(call: &Call, header: &mut Line<'static>) -> Vec<Line<'static>> {
    let mut rows = Excerpt::default();
    let write = call.name == "write";
    if write {
        let Some(content) = call.args["content"].as_str() else {
            return vec![];
        };
        for line in content.lines() {
            rows.push(ChangeTag::Insert, line, false);
        }
        let unit = if rows.count == 1 { "line" } else { "lines" };
        header.push_span(format!("  · {} {unit}", rows.count).fg(MUTED));
    } else {
        let edits = call.args["edits"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or(std::slice::from_ref(&call.args));
        let mut added = 0;
        let mut removed = 0;
        let deadline = std::time::Instant::now() + Duration::from_millis(30);
        for edit in edits {
            let (Some(old), Some(new)) = (edit["oldText"].as_str(), edit["newText"].as_str())
            else {
                continue;
            };
            let old: Vec<_> = old.split_inclusive('\n').collect();
            let new: Vec<_> = new.split_inclusive('\n').collect();
            let ops = capture_diff_slices_deadline(Algorithm::Myers, &old, &new, Some(deadline));
            for group in group_diff_ops(ops, 2) {
                let changes = group.iter().flat_map(|op| op.iter_changes(&old, &new));
                for (i, change) in changes.enumerate() {
                    match change.tag() {
                        ChangeTag::Insert => added += 1,
                        ChangeTag::Delete => removed += 1,
                        ChangeTag::Equal => (),
                    }
                    rows.push(change.tag(), change.value(), i == 0);
                }
            }
        }
        if added + removed > 0 {
            header.push_span(format!("  +{added}").fg(ADDED));
            header.push_span(format!(" −{removed}").fg(REMOVED));
        }
    }

    let omitted = rows.count.saturating_sub(2 * EDGE);
    let width = rows.count.to_string().len().max(2);
    let mut lines = vec![];
    for (i, row) in rows.first.into_iter().chain(rows.last).enumerate() {
        if i == EDGE && omitted > 0 {
            let unit = if omitted == 1 { "line" } else { "lines" };
            lines.push(Line::from(format!("    ⋯ {omitted} {unit} omitted ⋯")).fg(MUTED));
        } else if row.hunk && i != 0 {
            lines.push(Line::from("    ⋯").fg(MUTED));
        }
        let (mark, color) = match row.tag {
            ChangeTag::Insert => ("+", ADDED),
            ChangeTag::Delete => ("−", REMOVED),
            ChangeTag::Equal => (" ", MUTED),
        };
        let gutter = if write {
            let n = i + 1 + if i >= EDGE { omitted } else { 0 };
            format!("   {n:width$} ")
        } else {
            "    ".into()
        };
        lines.push(Line::from(vec![
            gutter.fg(MUTED),
            format!("{mark} {}", code(row.text)).fg(color),
        ]));
    }
    lines
}
