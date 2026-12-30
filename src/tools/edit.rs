//! Compute changes and line previews without opening or mutating files.
use super::*;

// Match everything against the original. Build the new file once, retaining
// positions in its coordinate space even when earlier edits add lines.
pub(super) fn replace(text: &str, a: &Value) -> Result<(String, Vec<usize>)> {
    let edits = match a.get("edits") {
        Some(v) => v.as_array().context("expected edits array")?.as_slice(),
        None => std::slice::from_ref(a),
    };
    ensure!(!edits.is_empty(), "no edits");
    let mut changes = vec![];
    for (index, e) in edits.iter().enumerate() {
        let n = index + 1;
        let old = field(e, "oldText")?;
        ensure!(!old.is_empty(), "edit {n} has empty oldText");
        let i = text.find(old).with_context(|| {
            format!("edit {n} oldText missing. Read the current file and match it exactly.")
        })?;
        // Looking from both ends catches overlapping matches (AA in AAA).
        // Report original line numbers so a retry can read just those regions.
        if let Some(last) = text.rfind(old)
            && last != i
        {
            let lines = |s: &str| s.bytes().filter(|&b| b == b'\n').count();
            let first = 1 + lines(&text[..i]);
            let last = first + lines(&text[i..last]);
            let location = if first == last {
                format!("multiple matches on line {first}")
            } else {
                format!("first on line {first}, last on line {last}")
            };
            bail!(
                "edit {n} oldText is not unique ({location}). Include surrounding lines in oldText and newText."
            );
        }
        changes.push((i, i + old.len(), field(e, "newText")?));
    }
    changes.sort_unstable();
    let mut after = String::with_capacity(text.len());
    let mut positions = Vec::new();
    let mut cursor = 0;
    for (start, end, new) in changes {
        ensure!(cursor <= start, "overlapping edits");
        after.push_str(&text[cursor..start]);
        let old = &text[start..end];
        if old != new {
            let same = old
                .bytes()
                .zip(new.bytes())
                .take_while(|(a, b)| a == b)
                .count();
            positions.push(after.len() + new.floor_char_boundary(same));
        }
        after.push_str(new);
        cursor = end;
    }
    after.push_str(&text[cursor..]);
    ensure!(
        after != text,
        "file unchanged. Check oldText and newText before retrying."
    );
    Ok((after, positions))
}

// A replacement may cover only an operator or a prefix of a number. Return
// the resulting line so the model can check the actual value it changed.
pub(super) fn write_result(text: &str, positions: Vec<usize>) -> String {
    let mut result = format!("Wrote {} bytes", text.len());
    let mut offset = 0;
    let mut number = 1;
    let mut shown = 0;
    for pos in positions {
        if pos < offset {
            continue;
        }
        let prefix = &text[offset..pos];
        number += prefix.bytes().filter(|&b| b == b'\n').count();
        let start = prefix.rfind('\n').map_or(offset, |i| offset + i + 1);
        let end = text[pos..].find('\n').map_or(text.len(), |i| pos + i);
        let left = text.ceil_char_boundary(start.max(pos.saturating_sub(120)));
        let right = text.floor_char_boundary(end.min(pos + 160));
        let before = if left > start { "…" } else { "" };
        let after = if right < end { "…" } else { "" };
        result.push_str(&format!(
            "\n{number} | {before}{}{after}",
            &text[left..right]
        ));
        shown += 1;
        if shown == 6 {
            break;
        }
        offset = end + 1;
        number += 1;
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multiple_replacements_on_one_line_do_not_hide_later_lines() -> Result<()> {
        let text = "a b c d e f\nsecond";
        let edits = ["a", "b", "c ", "d ", "e ", "f", "second"]
            .map(|old| json!({"oldText":old, "newText":old.to_uppercase()}));
        let (after, marks) = replace(text, &json!({"edits":edits}))?;
        let report = write_result(&after, marks);
        assert!(
            report.contains("1 | A B C D E F") && report.contains("2 | SECOND"),
            "{report}"
        );
        Ok(())
    }

    #[test]
    fn all_edits_match_the_original_even_when_they_swap_values() -> Result<()> {
        let args = json!({"edits":[{"oldText":"β","newText":"α"},{"oldText":"α","newText":"β"}]});
        let (after, positions) = replace("α\nβ", &args)?;
        assert_eq!(after, "β\nα");
        assert_eq!(positions, [0, 3]);
        Ok(())
    }
}
