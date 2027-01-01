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
    if automatic_effort && body["enable_thinking"] == false && lower.contains("enable_thinking") {
        body.as_object_mut().unwrap().remove("enable_thinking");
        return true;
    }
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
mod tests;
