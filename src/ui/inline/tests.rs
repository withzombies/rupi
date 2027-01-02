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
        80,
    )
    .unwrap();
    assert_eq!(
        String::from_utf8(out).unwrap(),
        format!("{long}\r\na    b[2Jc\r\n\r\n")
    );
}
#[test]
fn history_restores_line_wrap_before_every_message() {
    let rows = vec![b"footer".to_vec()];
    // Another program can turn wrapping off after the first frame.
    for previous in [&[][..], &rows] {
        let frame = paint(&[Line::from("message")], previous, &rows, 80).unwrap();
        let frame = String::from_utf8(frame).unwrap();
        let wrap = frame.find("\x1b[?7h").unwrap();
        assert!(wrap < frame.find("message").unwrap());
    }
}
#[test]
fn diff_never_replays_history_or_idle_frames() {
    let first = vec![b"footer".to_vec(), b"busy".to_vec(), vec![]];
    let mut next = first.clone();
    next[1] = b"reply".to_vec();
    let frame = paint(&[Line::from("once")], &[], &first, 80).unwrap();
    assert!(String::from_utf8(frame).unwrap().contains("once\r\nfooter"));
    assert!(paint(&[], &first, &first, 80).unwrap().is_empty());
    let changed = String::from_utf8(paint(&[], &first, &next, 80).unwrap()).unwrap();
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

#[test]
fn messages_fill_their_box_and_never_reach_the_terminal_edge() {
    let lines = message::boxed("dev → lead", &"word ".repeat(40), false);
    let mut out = Vec::new();
    history(&mut out, &lines, 30).unwrap();
    let out = String::from_utf8(out).unwrap();
    assert_eq!(out.matches("word").count(), 40);
    assert!(out.lines().count() > 10 && out.contains("48;2;58;48;85"));
}
