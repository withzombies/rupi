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
                mode,
                explicit,
            } => {
                if remaining.is_some() {
                    self.waiting = remaining;
                }
                if let Some(t) = target {
                    self.target = Some(t);
                }
                remember_unfinished(&mut self.state, &self.turns);
                let mode = Mode::from_str(&mode, true).unwrap_or_default();
                self.turns.push(Turn {
                    mode,
                    command: recalled_mode(mode, explicit),
                    prompt,
                    images,
                    answer: None,
                    kind: AnswerKind::Reply,
                    actions: vec![],
                    activity: Default::default(),
                    steering: vec![],
                    active: false,
                });
            }
            Record::Interrupted { steering } => self.open_turn()?.steering = steering,
            Record::Action { summary, at, kind } => {
                self.open_turn()?.observe(kind, dated_action(&summary, at))
            }
            Record::Complete {
                steering,
                kind,
                messages,
                todos,
                posts,
                answer,
            } => {
                let t = self.open_turn()?;
                // The transcript already contains these messages. Preserve
                // authorship for the user interface without replaying twice.
                t.steering =
                    steering.unwrap_or_else(|| rupi::legacy_steering(&t.prompt, &messages));
                t.kind = kind.checked(t.mode, &answer);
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

    pub fn unfinished(&mut self) -> Option<&mut Turn> {
        self.turns.last_mut().filter(|t| t.answer.is_none())
    }

    pub fn finish(mut self, original: Target, cursor: Cursor) -> Result<Saved> {
        ensure!(!self.turns.is_empty(), "no prompts in session");
        let recovery = remember_unfinished(&mut self.state, &self.turns);
        Ok(Saved {
            recovery,
            waiting: self.waiting,
            target: self.target.unwrap_or(original),
            state: self.state,
            turns: self.turns,
            cursor,
        })
    }
}

#[cfg(test)]
mod tests;
