use super::*;
use ratatui::{
    buffer::Buffer,
    layout::Rect,
    widgets::{Paragraph, Widget, Wrap},
};

/// Compare complete cells, including styles and wide glyph continuations, to
/// letting ratatui wrap the entire history from scratch.
fn compare(member: &mut Member, thinking: bool, area: Rect, extra: &[Line<'static>]) {
    let lines: Vec<_> = member
        .visible_lines(thinking)
        .chain(extra.iter().cloned())
        .collect();
    let all = Paragraph::new(lines).wrap(Wrap { trim: false });
    let max = all
        .line_count(area.width)
        .saturating_sub(area.height.into());
    for offset in [0, max / 2, max, max + 10] {
        let mut scroll = Scroll::default();
        scroll.offset = offset;
        let mut reference = Buffer::empty(area);
        all.clone()
            .scroll((offset.min(max) as u16, 0))
            .render(area, &mut reference);
        let mut result = Buffer::empty(area);
        let mut tail = member.live_lines(thinking);
        tail.extend_from_slice(extra);
        member
            .transcript
            .viewport(thinking, area, &mut scroll, tail)
            .render(area, &mut result);
        assert_eq!(scroll.offset, offset.min(max));
        assert_eq!(
            result, reference,
            "width {} offset {offset} thinking {thinking}",
            area.width
        );
    }
}

#[test]
fn scrolling_matches_full_reflow_across_resizes_hidden_text_and_live_output() {
    let mut m = Member::default();
    let small = Rect::new(1, 2, 12, 3);
    compare(&mut m, false, small, &[]);
    let tail = [
        Line::from("live shell output").fg(MUTED),
        Line::from("timeout").fg(GOLD),
    ];
    compare(&mut m, false, small, &tail);
    m.transcript
        .push(Line::from(vec!["start".bold(), "  👋🏽    世界".fg(MINT)]));
    for (text, thinking) in [
        ("hello words and longer-words\n\npartial", false),
        (" continues for another line", false),
        ("private reasoning\nthinking", true),
        (" is done\n", true),
        ("x\n\n\n\tfinal visible output\n", false),
    ] {
        m.transcript.write(text, thinking, false).for_each(drop);
        for (width, show) in [(12, false), (12, true), (29, true), (7, false), (12, false)] {
            let area = Rect { width, ..small };
            compare(&mut m, show, area, &[]);
            compare(&mut m, show, area, &tail);
        }
    }
}
