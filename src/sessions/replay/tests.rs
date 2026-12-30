use super::*;

fn prompt(waiting: Option<Vec<(String, Mode)>>) -> Record {
    Record::Prompt {
        waiting,
        prompt: "work".into(),
        mode: "chat".into(),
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
                summary: "late".into()
            })
            .is_err()
    );
    Ok(())
}
