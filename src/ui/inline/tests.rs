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
