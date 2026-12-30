//! Decisions made before consuming any generated content.
use super::*;

pub(super) fn delay(
    status: u16,
    attempt: u8,
    retry_after: Option<&reqwest::header::HeaderValue>,
) -> Option<Duration> {
    if attempt >= 2 || !matches!(status, 429 | 503 | 529) {
        return None;
    }
    match retry_after {
        Some(header) => {
            let seconds = header.to_str().ok()?.parse::<u64>().ok()?;
            (seconds <= 10).then(|| Duration::from_secs(seconds))
        }
        None => Some(Duration::from_millis(200 << attempt)),
    }
}

pub(super) fn downgrade(body: &mut Value, automatic_effort: bool, message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    if automatic_effort
        && body["reasoning_effort"] == "none"
        && (lower.contains("reasoning_effort") || lower.contains("reasoning effort"))
    {
        body["reasoning_effort"] = json!("low");
        return true;
    }
    (lower.contains("tool_choice") || lower.contains("tool choice"))
        && body
            .as_object_mut()
            .and_then(|o| o.remove("tool_choice"))
            .is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capacity_backoff_has_two_attempts_and_a_hard_delay_limit() {
        for status in [429, 503, 529] {
            assert_eq!(delay(status, 0, None), Some(Duration::from_millis(200)));
            assert_eq!(delay(status, 1, None), Some(Duration::from_millis(400)));
            assert_eq!(delay(status, 2, None), None);
            for (header, expected) in [
                ("0", Some(0)),
                ("10", Some(10)),
                ("11", None),
                ("later", None),
            ] {
                assert_eq!(
                    delay(status, 0, Some(&header.parse().unwrap())),
                    expected.map(Duration::from_secs)
                );
            }
        }
        for status in [200, 400, 401, 413, 500, 502] {
            assert_eq!(delay(status, 0, None), None);
        }
    }

    #[test]
    fn downgrade_only_rejected_hints_once_and_respect_explicit_effort() {
        let mut body = json!({"reasoning_effort":"none","tool_choice":"required","model":"local"});
        assert!(!downgrade(&mut body, false, "Unknown reasoning_effort"));
        assert!(!downgrade(&mut body, true, "Bad input"));
        assert!(downgrade(&mut body, true, "Unknown REASONING EFFORT"));
        assert!(!downgrade(&mut body, true, "Unknown reasoning effort"));
        assert!(downgrade(&mut body, true, "Unsupported tool_choice"));
        assert!(!downgrade(&mut body, true, "Unsupported tool choice"));
        assert_eq!(body, json!({"reasoning_effort":"low", "model":"local"}));
    }
}
