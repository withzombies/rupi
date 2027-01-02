use super::*;

fn rows(lines: &[Line<'_>], width: u16) -> Vec<String> {
    lines
        .iter()
        .filter_map(|line| layout(line, width))
        .flat_map(|b| {
            b.content
                .chunks(width.into())
                .map(|row| row.iter().map(|c| c.symbol()).collect::<String>())
                .collect::<Vec<_>>()
        })
        .collect()
}

fn plain(text: &str) -> String {
    inline(text, Style::new())
        .iter()
        .map(|s| s.content.as_ref())
        .collect()
}

#[test]
fn a_box_keeps_every_word_inside_its_padding_at_any_width() {
    let text = "a long report with details ".repeat(20);
    for width in [1, 2, 3, 20, 52, 120] {
        let lines = boxed("dev → lead", &text, false);
        let shown = rows(&lines, width);
        if width >= 20 {
            assert!(shown.iter().all(|s| s.starts_with(' ') && s.ends_with(' ')));
            let words = shown.join(" ");
            assert_eq!(words.matches("report").count(), 20, "{shown:#?}");
        }
        assert!(
            lines
                .iter()
                .filter_map(|line| layout(line, width))
                .all(|b| b.content.iter().all(|c| c.bg == BOX))
        );
    }
}

#[test]
fn wrapped_list_items_and_quotes_line_up_after_their_marker() {
    let shown = rows(
        &markdown("- one two three four\n> five six seven eight\n12. nine ten eleven"),
        14,
    );
    let shown: Vec<_> = shown.iter().map(|s| s.trim_end()).collect();
    assert_eq!(
        shown,
        [
            " - one two",
            "   three four",
            " │ five six",
            " │ seven",
            " │ eight",
            " 12. nine ten",
            "     eleven",
        ]
    );
}

#[test]
fn markdown_is_styled_and_code_blocks_stay_literal() {
    let lines =
        markdown("# Title\n### Part\n**bold** and `code`\n```rs\nlet **x** = 1;\n# no\n```\ndone");
    let text: Vec<_> = lines.iter().map(ToString::to_string).collect();
    assert_eq!(
        text,
        [
            "Title",
            "### Part",
            "bold and code",
            "```rs",
            "  let **x** = 1;",
            "  # no",
            "```",
            "done",
        ]
    );
    assert_eq!(lines[0].spans[1].style.fg, Some(HEADING));
    assert_eq!(lines[2].spans[1].style, Style::new().bold());
    assert_eq!(lines[2].spans[3].style.fg, Some(ACCENT));
    assert_eq!(lines[5].spans[1].style.fg, Some(CODE));
}

#[test]
fn text_that_only_resembles_markdown_is_never_lost() {
    for text in [
        "src/*.rs and tests/*.rs",
        "**/*.rs or **/*.toml",
        "2 * 3 * 4 and a*b*c",
        "an `open tick and **open bold",
        "arr[0](x y) [] ****",
        "雪 * `",
    ] {
        assert_eq!(plain(text), text);
    }
    assert_eq!(plain("*see* [docs](https://x.y)"), "see docs (https://x.y)");
}
