//! Require an affirmative stopping clause. A project name, a quoted
//! example or a substring of a negated instruction is insufficient.
pub(super) fn matches(input: &str, quote: &str) -> bool {
    let lower = quote
        .trim_end_matches(['.', '!', '?', ';', ','])
        .to_lowercase();
    let words: Vec<_> = lower.split_whitespace().collect();
    let instruction = matches!(
        words.as_slice(),
        [
            "stop" | "finish" | "end" | "halt" | "exit",
            "after" | "at" | "when" | "once" | "if" | "by" | "on",
            _,
            ..
        ] | ["until", _, ..]
            | ["stop"]
            | ["stop", "here" | "now"]
    );
    // Also accept a standalone duration or count such as "two rounds".
    let count = matches!(words.as_slice(), [n, "round" | "rounds" | "tasks" | "checks" | "iterations" | "minutes" | "hours" | "steps" | "tests"]
        if n.parse::<u64>().is_ok() || matches!(*n,"one"|"two"|"three"|"four"|"five"|"six"|"seven"|"eight"|"nine"|"ten"));
    input.match_indices(quote).any(|(start, _)| {
        let before = &input[..start];
        let after = &input[start + quote.len()..];
        let left = before
            .rsplit(['.', '!', '?', ';', ',', '\n'])
            .next()
            .unwrap_or_default()
            .trim()
            .to_lowercase();
        let right = after
            .split(['.', '!', '?', ';', ',', '\n'])
            .next()
            .unwrap_or_default()
            .trim();
        if !right.is_empty() || before.ends_with(['"', '\'', '`', '“', '‘']) {
            return false;
        }
        if matches!(
            left.as_str(),
            "limit:" | "limit is" | "stopping condition:" | "stop condition:"
        ) {
            return true;
        }
        if count {
            return left.is_empty() || left.ends_with(" for") || left == "for";
        }
        instruction
            && (left.is_empty()
                || left == "please"
                || left == "then"
                || left == "and"
                || left.ends_with(" and")
                || left.ends_with(" then")
                || words[0] == "until" && !left.contains("not ") && !left.contains("don't "))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_instructions_including_steering_and_counts() {
        for (request, quote) in [
            ("stop", "stop"),
            ("stop here", "stop here"),
            ("please stop now", "stop now"),
            (
                "Review this. Stop after the review.",
                "Stop after the review",
            ),
            ("Monitor and stop at 3 PM.", "stop at 3 PM"),
            ("two rounds", "two rounds"),
            ("Check for 12 minutes", "12 minutes"),
            ("Check until green", "until green"),
            ("Run checks. Limit: 1 full build", "1 full build"),
        ] {
            assert!(matches(request, quote), "{request} / {quote}");
        }
    }

    #[test]
    fn declines_negation_and_mentions_even_when_the_quote_is_exact() {
        for (request, quote) in [
            ("Do not stop after one test", "one test"),
            ("Do not stop after one test", "stop after one test"),
            ("Do not stop after one test", "Do not stop after one test"),
            ("Do not stop", "stop"),
            ("Don't stop now", "stop now"),
            ("Change the project named \"stop now\"", "stop now"),
            ("Review Open Project 42", "Open Project 42"),
            ("Use the current limit: 64 MB for the buffer", "64 MB"),
        ] {
            assert!(!matches(request, quote), "{request} / {quote}");
        }
    }
}
