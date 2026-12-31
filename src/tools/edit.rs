//! Compute changes and line previews without opening or mutating files.
use super::*;

fn newlines(text: &str) -> usize {
    text.bytes().filter(|&b| b == b'\n').count()
}

struct Replacement<'a> {
    number: usize,
    start: usize,
    end: usize,
    new: &'a str,
}

// Check the entire batch in the original file before constructing the result.
fn replacements<'a>(text: &str, args: &'a Value) -> Result<Vec<Replacement<'a>>> {
    let edits = match args.get("edits") {
        Some(v) => v.as_array().context("expected edits array")?.as_slice(),
        None => std::slice::from_ref(args),
    };
    ensure!(!edits.is_empty(), "no edits");
    let mut changes = Vec::with_capacity(edits.len());
    for (index, e) in edits.iter().enumerate() {
        let n = index + 1;
        let old = field(e, "oldText")?;
        ensure!(!old.is_empty(), "edit {n} has empty oldText");
        let i = text.find(old).with_context(|| {
            // An exact replacement elsewhere is a clue, never proof the
            // requested change took effect. Reject the whole batch as usual.
            if let Some(new) = e["newText"].as_str().filter(|s| !s.is_empty())
                && let Some(at) = text.find(new)
                && text.rfind(new) == Some(at)
            {
                let line = 1 + newlines(&text[..at]);
                return format!(
                    "edit {n} oldText missing. newText already occurs once starting on line {line}. Nothing written. Check that location before retrying."
                );
            }
            format!("edit {n} oldText missing. Read the current file and match it exactly.")
        })?;
        // Looking from both ends catches overlapping matches (AA in AAA).
        // Report original line numbers so a retry can read just those regions.
        if let Some(last) = text.rfind(old)
            && last != i
        {
            let first = 1 + newlines(&text[..i]);
            let last = first + newlines(&text[i..last]);
            let location = if first == last {
                format!("multiple matches on line {first}")
            } else {
                format!("first on line {first}, last on line {last}")
            };
            bail!(
                "edit {n} oldText is not unique ({location}). Include surrounding lines in oldText and newText."
            );
        }
        changes.push(Replacement {
            number: n,
            start: i,
            end: i + old.len(),
            new: field(e, "newText")?,
        });
    }
    changes.sort_unstable_by_key(|edit| (edit.start, edit.number));
    for [left, right] in changes.array_windows() {
        if right.start < left.end {
            let overlap = &text[right.start..left.end.min(right.end)];
            let first = 1 + newlines(&text[..right.start]);
            // A trailing newline belongs to the line it terminates.
            let location = match overlap.lines().count() {
                1 => format!("line {first}"),
                count => format!("lines {first}–{}", first + count - 1),
            };
            let a = left.number.min(right.number);
            let b = left.number.max(right.number);
            bail!(
                "edits {a} and {b} overlap on {location}. Nothing written. All edits match the original file. Merge these two or use separate calls."
            );
        }
    }
    Ok(changes)
}

// Mark changes in the result even when earlier replacements add lines.
pub(super) fn replace(text: &str, args: &Value) -> Result<(String, Vec<usize>)> {
    let changes = replacements(text, args)?;
    let mut after = String::with_capacity(text.len());
    let mut positions = Vec::new();
    let mut cursor = 0;
    for edit in changes {
        after.push_str(&text[cursor..edit.start]);
        let old = &text[edit.start..edit.end];
        let new = edit.new;
        if old != new {
            let same = old
                .bytes()
                .zip(new.bytes())
                .take_while(|(a, b)| a == b)
                .count();
            positions.push(after.len() + new.floor_char_boundary(same));
        }
        after.push_str(new);
        cursor = edit.end;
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
        number += newlines(prefix);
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
mod tests;
