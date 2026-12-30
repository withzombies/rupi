//! Preserve only numeric evidence from the last recognizable test summary.
//! Output is untrusted. Counts never determine the shell or turn outcome.
pub(crate) fn reported_counts(output: &str) -> Option<String> {
    let mut failed = None;
    let mut skipped = None;
    for line in output.rsplit(['\n', '\r']).map(str::trim) {
        if line == "No tests were found!!!" {
            return Some("CTest reported no tests".into());
        }
        if let Some((total, failed)) = ctest(line) {
            return Some(format!("CTest reported {total} total, {failed} failed"));
        }
        if let Some((passed, failed, ignored)) = rust(line) {
            return Some(format!(
                "Rust tests reported {passed} passed, {failed} failed, {ignored} ignored"
            ));
        }
        if let Some((label, n)) = gtest(line) {
            match label {
                "SKIPPED" => skipped = Some(n),
                "FAILED" => failed = Some(n),
                "PASSED" => {
                    let mut summary = format!("GoogleTest reported {n} passed");
                    for (count, status) in [(failed, "failed"), (skipped, "skipped")] {
                        if let Some(count) = count {
                            summary.push_str(&format!(", {count} {status}"));
                        }
                    }
                    return Some(summary);
                }
                _ => {}
            }
        } else if line.starts_with("[==========]") {
            // Never combine two different invocations.
            failed = None;
            skipped = None;
        }
    }
    None
}

fn ctest(line: &str) -> Option<(u32, u32)> {
    // CTest also prints this shorter form when there were skips.
    // Report total and failed, never the number actually executed.
    if let Some(total) = line.strip_prefix("100% tests passed out of ") {
        return Some((total.parse().ok()?, 0));
    }
    let (percentage, rest) = line.split_once("% tests passed, ")?;
    let (failed, total) = rest.split_once(" tests failed out of ")?;
    let failed = failed.parse().ok()?;
    let total = total.parse().ok()?;
    (percentage.parse::<u8>().ok()? <= 100 && failed <= total).then_some((total, failed))
}

fn rust(line: &str) -> Option<(u32, u32, u32)> {
    let line = line
        .strip_prefix("test result: ok. ")
        .or_else(|| line.strip_prefix("test result: FAILED. "))?;
    let (passed, line) = line.split_once(" passed; ")?;
    let (failed, line) = line.split_once(" failed; ")?;
    let (ignored, _) = line.split_once(" ignored;")?;
    Some((
        passed.parse().ok()?,
        failed.parse().ok()?,
        ignored.parse().ok()?,
    ))
}

fn gtest(line: &str) -> Option<(&str, u32)> {
    let (label, rest) = line.strip_prefix('[')?.split_once("] ")?;
    let (count, description) = rest.split_once(' ')?;
    matches!(
        description,
        "test." | "tests." | "test, listed below:" | "tests, listed below:"
    )
    .then_some((label.trim(), count.parse().ok()?))
}
