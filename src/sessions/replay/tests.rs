use super::*;

fn prompt(waiting: Option<Vec<(String, Mode)>>) -> Record {
    Record::Prompt {
        waiting,
        prompt: "work".into(),
        mode: "chat".into(),
        explicit: None,
        images: 0,
        target: None,
    }
}

#[test]
fn a_dispatched_prompt_replaces_the_queue_but_legacy_prompts_leave_it_alone() -> Result<()> {
    let mut replay = Replay::default();
    let waiting = Some(vec![("next".into(), Mode::Chat)]);
    replay.apply(Record::Queue {
        items: waiting.clone(),
    })?;
    replay.apply(prompt(None))?;
    assert_eq!(replay.waiting, waiting);
    replay.apply(prompt(Some(vec![])))?;
    assert_eq!(replay.waiting, Some(vec![]));
    replay.apply(Record::Queue { items: None })?;
    assert!(replay.waiting.is_none());
    Ok(())
}

#[test]
fn a_reply_requires_exactly_one_open_prompt() -> Result<()> {
    let mut replay = Replay::default();
    let reply = || Record::Complete {
        completion: None,
        steering: None,
        kind: AnswerKind::Reply,
        messages: vec![],
        todos: vec![],
        posts: None,
        answer: "done".into(),
    };
    assert!(replay.apply(reply()).is_err());
    replay.apply(prompt(None))?;
    replay.apply(reply())?;
    assert!(replay.apply(reply()).is_err());
    assert!(
        replay
            .apply(Record::Action {
                summary: "late".into(),
                at: None,
                kind: Checkpoint::Work,
            })
            .is_err()
    );
    Ok(())
}

#[test]
fn only_an_explicit_nonempty_proposal_for_a_planning_turn_is_resumable() -> Result<()> {
    for (mode, kind, answer, expected) in [
        ("plan", None, "Plan ready", AnswerKind::Reply),
        (
            "plan",
            Some("proposal"),
            "proposed work",
            AnswerKind::Proposal,
        ),
        ("chat", Some("proposal"), "do something", AnswerKind::Reply),
        ("plan", Some("proposal"), "  ", AnswerKind::Reply),
        ("plan", Some("proposal"), "\x07\n", AnswerKind::Reply),
    ] {
        let mut replay = Replay::default();
        let mut turn = prompt(None);
        if let Record::Prompt { mode: value, .. } = &mut turn {
            *value = mode.into();
        }
        replay.apply(turn)?;
        let mut complete =
            serde_json::json!({"type":"complete","answer":answer,"messages":[],"todos":[]});
        if let Some(kind) = kind {
            complete["kind"] = kind.into();
        }
        replay.apply(serde_json::from_value(complete)?)?;
        assert_eq!(replay.turns[0].kind, expected);
    }
    Ok(())
}
