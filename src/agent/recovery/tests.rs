use super::*;

#[test]
fn malformed_and_empty_share_one_retry_until_a_valid_reply() {
    let mut policy = Recovery::default();
    assert!(policy.options(Mode::Plan, false, false).prefer_direct);
    assert!(matches!(
        policy.accept(Err(sdk::InvalidCall("bad".into()).into()), false, 3),
        Ok(Decision::Retry { .. })
    ));
    assert!(!policy.options(Mode::Plan, false, false).prefer_direct);
    assert!(policy.accept(Ok(Reply::default()), false, 2).is_err());
    let reply = Reply {
        text: "answer".into(),
        ..Default::default()
    };
    assert!(matches!(
        policy.accept(Ok(reply), false, 2),
        Ok(Decision::Ready(_))
    ));
    assert!(policy.options(Mode::Plan, false, false).prefer_direct);
    assert!(policy.accept(Ok(Reply::default()), false, 1).is_err());
}

#[test]
fn inspection_reserves_enough_steps_to_delegate_and_collect() {
    let mut policy = Recovery::default();
    let truncated = || Err(http::OutputLimit(1024).into());
    assert_eq!(
        policy.options(Mode::Swarm, true, true).max_tokens,
        Some(1024)
    );
    assert!(matches!(
        policy.accept(truncated(), true, 5),
        Ok(Decision::Retry { .. })
    ));
    let retry = policy.options(Mode::Swarm, true, true);
    assert!(retry.prefer_direct && retry.require_tool);
    assert_eq!(retry.max_tokens, Some(2048));
    assert!(matches!(
        policy.accept(truncated(), true, 4),
        Ok(Decision::Delegate)
    ));
    assert!(matches!(
        policy.accept(truncated(), true, 3),
        Ok(Decision::Delegate)
    ));
    assert!(policy.accept(truncated(), false, 1).is_err());
}
