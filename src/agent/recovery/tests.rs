use super::*;

#[test]
fn malformed_and_empty_share_one_retry_until_a_valid_reply() {
    let mut policy = Recovery::default();
    assert!(policy.options(Mode::Plan, Stage::Work).prefer_direct);
    assert!(matches!(
        policy.accept(Err(sdk::InvalidCall("bad".into()).into()), Stage::Work, 3),
        Ok(Decision::Retry { .. })
    ));
    assert!(!policy.options(Mode::Plan, Stage::Work).prefer_direct);
    assert!(policy.accept(Ok(Reply::default()), Stage::Work, 2).is_err());
    let reply = Reply {
        text: "answer".into(),
        ..Default::default()
    };
    assert!(matches!(
        policy.accept(Ok(reply), Stage::Work, 2),
        Ok(Decision::Ready(_))
    ));
    assert!(policy.options(Mode::Plan, Stage::Work).prefer_direct);
    assert!(policy.accept(Ok(Reply::default()), Stage::Work, 1).is_err());
}

#[test]
fn swarm_launch_prefers_direct_calls_without_lowering_effort_for_the_work() {
    for mode in [Mode::Swarm, Mode::PersistentSwarm] {
        let mut policy = Recovery::default();
        for stage in [Stage::Inspect, Stage::Assign] {
            let step = policy.options(mode, stage);
            assert!(
                step.require_tool && step.prefer_direct,
                "{mode:?} {stage:?}"
            );
        }
        for stage in [
            Stage::Work,
            Stage::Regroup,
            Stage::Integrate,
            Stage::SwarmReport,
        ] {
            assert!(!policy.options(mode, stage).prefer_direct);
        }
    }
}

#[test]
fn inspection_reserves_enough_steps_to_delegate_and_collect() {
    let mut policy = Recovery::default();
    let truncated = || Err(http::OutputLimit(1024).into());
    assert_eq!(
        policy.options(Mode::Swarm, Stage::Inspect).max_tokens,
        Some(1024)
    );
    assert!(matches!(
        policy.accept(truncated(), Stage::Inspect, 5),
        Ok(Decision::Retry { .. })
    ));
    let retry = policy.options(Mode::Swarm, Stage::Inspect);
    assert!(retry.prefer_direct && retry.require_tool);
    assert_eq!(retry.max_tokens, Some(2048));
    assert!(matches!(
        policy.accept(truncated(), Stage::Inspect, 4),
        Ok(Decision::Delegate)
    ));
    assert!(matches!(
        policy.accept(truncated(), Stage::Inspect, 3),
        Ok(Decision::Delegate)
    ));
    assert!(policy.accept(truncated(), Stage::Work, 1).is_err());
}

#[test]
fn assignments_require_a_tool_and_use_the_endpoint_budget_on_both_attempts() {
    for stage in [Stage::Assign, Stage::Regroup] {
        let mut policy = Recovery::default();
        let first = policy.options(Mode::PersistentSwarm, stage);
        assert!(first.require_tool);
        assert_eq!(first.max_tokens, None);
        assert!(matches!(
            policy.accept(Err(http::OutputLimit(32768).into()), stage, 5),
            Ok(Decision::Retry { .. })
        ));
        let retry = policy.options(Mode::PersistentSwarm, stage);
        assert_eq!(retry.max_tokens, None);
        assert!(retry.prefer_direct && retry.require_tool);
        assert!(
            policy
                .accept(Err(http::OutputLimit(32768).into()), stage, 4)
                .is_err()
        );
    }
}

#[test]
fn assignment_cutoff_preserves_the_cause_when_only_the_report_step_remains() {
    let mut policy = Recovery::default();
    let result = policy.accept(Err(http::OutputLimit(512).into()), Stage::Assign, 2);
    assert!(matches!(result, Err(e) if e.is::<http::OutputLimit>()));
}

#[test]
fn a_cutoff_during_regroup_keeps_solo_available_but_regular_work_can_still_edit() {
    for stage in [Stage::Regroup, Stage::Work] {
        let mut policy = Recovery::default();
        let Decision::Retry { prompt, .. } = policy
            .accept(Err(http::OutputLimit(4096).into()), stage, 10)
            .unwrap()
        else {
            panic!("expected retry")
        };
        assert_eq!(prompt.contains("continue_solo"), stage == Stage::Regroup);
        assert_eq!(prompt.contains("focused edits"), stage == Stage::Work);
    }
}

#[test]
fn repeated_cutoffs_stay_direct_and_back_off_until_a_usable_reply() {
    let cutoff = || anyhow::Error::from(http::OutputLimit(32768));
    let mut policy = Recovery::default();
    assert!(!policy.options(Mode::Persistent, Stage::Work).direct_retry);
    assert!(matches!(
        policy.accept(Err(cutoff()), Stage::Work, 100),
        Ok(Decision::Retry { .. })
    ));
    let mut delays = vec![];
    for _ in 0..8 {
        assert!(policy.options(Mode::Persistent, Stage::Work).direct_retry);
        let Err(error) = policy.accept(Err(cutoff()), Stage::Work, 100) else {
            panic!("only the persistent lead may continue")
        };
        delays.push(policy.stall(&error, Stage::Work, 100).unwrap().delay_ms);
    }
    assert_eq!(
        delays,
        [2000, 4000, 8000, 16000, 32000, 60000, 60000, 60000]
    );
    // No pause without a step left to use afterwards.
    assert!(policy.stall(&cutoff(), Stage::Work, 1).is_none());
    assert!(policy.stall(&cutoff(), Stage::Assign, 2).is_none());
    assert!(
        policy
            .stall(&anyhow::anyhow!("connection closed"), Stage::Work, 100)
            .is_none()
    );
    let reply = Reply {
        text: "done".into(),
        ..Default::default()
    };
    assert!(policy.accept(Ok(reply), Stage::Work, 100).is_ok());
    assert!(!policy.options(Mode::Persistent, Stage::Work).direct_retry);
    assert_eq!(
        policy.stall(&cutoff(), Stage::Work, 100).unwrap().delay_ms,
        2000
    );
}
