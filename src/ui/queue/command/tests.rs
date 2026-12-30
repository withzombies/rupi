use super::*;

#[test]
fn only_edits_accept_free_text_and_keep_its_indentation() {
    assert_eq!(
        parse("edit   2   first\n  next", 2),
        Ok(Action::Edit(1, "  first\n  next"))
    );
    assert_eq!(parse(" save   off ", 0), Ok(Action::Save(false)));
    assert_eq!(parse("remove 1", 1), Ok(Action::Remove(0)));
    for invalid in [
        "edit 2 new",
        "edit 1  ",
        "resume 2",
        "save on now",
        "remove 0",
        "remove 1 later",
    ] {
        assert!(parse(invalid, 1).is_err(), "{invalid}");
    }
}
