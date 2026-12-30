//! Reconstruct conversation state from complete journal records.
use super::*;

#[derive(Default)]
pub(super) struct Replay {
    state: Session,
    turns: Vec<Turn>,
    waiting: Option<Vec<(String, Mode)>>,
    target: Option<Target>,
}

impl Replay {
    fn open_turn(&mut self) -> Result<&mut Turn> {
        let turn = self.turns.last_mut().context("missing session prompt")?;
        ensure!(turn.answer.is_none(), "session turn already complete");
        Ok(turn)
    }

    pub fn apply(&mut self, record: Record) -> Result<()> {
        match record {
            Record::Queue { items } => self.waiting = items,
            Record::Prompt {
                waiting: remaining,
                prompt,
                images,
                target,
                ..
            } => {
                if remaining.is_some() {
                    self.waiting = remaining;
                }
                if let Some(t) = target {
                    self.target = Some(t);
                }
                remember_unfinished(&mut self.state, &self.turns);
                self.turns.push(Turn {
                    prompt,
                    images,
                    answer: None,
                    actions: vec![],
                    steering: vec![],
                });
            }
            Record::Interrupted { steering } => self.open_turn()?.steering = steering,
            Record::Action { summary } => self.open_turn()?.actions.push(summary),
            Record::Complete {
                messages,
                todos,
                posts,
                answer,
            } => {
                let t = self.open_turn()?;
                let images = t.images;
                t.answer = Some(answer);
                self.state
                    .messages
                    .extend(messages.into_iter().map(|m| match m {
                        Message::UserImages { text, .. } => Message::User(format!(
                            "{text}\n[{} image(s) omitted on resume]",
                            images
                        )),
                        other => other,
                    }));
                self.state.todos = todos;
                if let Some(posts) = posts {
                    self.state.posts = posts;
                }
            }
        }

        Ok(())
    }

    pub fn finish(mut self, original: Target, cursor: Cursor) -> Result<Saved> {
        ensure!(!self.turns.is_empty(), "no prompts in session");
        remember_unfinished(&mut self.state, &self.turns);
        Ok(Saved {
            waiting: self.waiting,
            target: self.target.unwrap_or(original),
            state: self.state,
            turns: self.turns,
            cursor,
        })
    }
}

#[cfg(test)]
mod tests {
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
}
