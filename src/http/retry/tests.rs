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
    let mut qwen = json!({"enable_thinking":false,"tool_choice":"required"});
    assert!(!downgrade(&mut qwen, false, "Unsupported enable_thinking"));
    assert!(downgrade(&mut qwen, true, "Unsupported enable_thinking"));
    assert!(!downgrade(&mut qwen, true, "Unsupported enable_thinking"));
    assert_eq!(qwen, json!({"tool_choice":"required"}));

    let mut body = json!({"reasoning_effort":"none","tool_choice":"required","model":"local"});
    assert!(!downgrade(&mut body, false, "Unknown reasoning_effort"));
    assert!(!downgrade(&mut body, true, "Bad input"));
    assert!(downgrade(&mut body, true, "Unknown REASONING EFFORT"));
    assert!(!downgrade(&mut body, true, "Unknown reasoning effort"));
    assert!(downgrade(&mut body, true, "Unsupported tool_choice"));
    assert!(!downgrade(&mut body, true, "Unsupported tool choice"));
    assert_eq!(body, json!({"reasoning_effort":"low", "model":"local"}));
}
