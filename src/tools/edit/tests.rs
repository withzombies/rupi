use super::*;

#[test]
fn multiple_replacements_on_one_line_do_not_hide_later_lines() -> Result<()> {
    let text = "a b c d e f\nsecond";
    let edits = ["a", "b", "c ", "d ", "e ", "f", "second"]
        .map(|old| json!({"oldText":old, "newText":old.to_uppercase()}));
    let (after, marks) = replace(text, &json!({"edits":edits}))?;
    for temporary in [false, true] {
        let report = write_result(&after, marks.clone(), temporary);
        assert_eq!(
            report.lines().next().unwrap().contains("temporary"),
            temporary
        );
        assert!(
            report.contains("1 | A B C D E F") && report.contains("2 | SECOND"),
            "{report}"
        );
    }
    Ok(())
}

#[test]
fn all_edits_match_the_original_even_when_they_swap_values() -> Result<()> {
    let args = json!({"edits":[{"oldText":"β","newText":"α"},{"oldText":"α","newText":"β"}]});
    for gap in ["", "\n"] {
        let (after, positions) = replace(&format!("α{gap}β"), &args)?;
        assert_eq!(after, format!("β{gap}α"));
        assert_eq!(positions, [0, "β".len() + gap.len()]);
    }
    Ok(())
}
