//! Reconstruct conversation state from complete journal records.
use super::*;

#[derive(Default)]
pub(super) struct Replay {
    state: Session,
    followup: Followup,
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

    fn remember_unfinished(&mut self) -> usize {
        if let Some(turn) = self
            .turns
            .last()
            .filter(|t| !t.active && t.answer.is_none())
        {
            self.followup.recover(&mut self.state, turn)
        } else {
            0
        }
    }

    pub fn apply(&mut self, record: Record) -> Result<()> {
        match record {
            // Operational metadata is for inspection only.
            Record::Operation { .. } => (),
            Record::Objective { task } => self.state.replace_objective(task),
            Record::Plan { todos } => {
                self.open_turn()?;
                self.state.todos = todos;
            }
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
                self.remember_unfinished();
                let mode = Mode::from_str(&mode, true).unwrap_or_default();
                self.state.begin_task(mode, &prompt);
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
            // Ordered deltas until a terminal record replaces the whole list.
            Record::Correction { text } => self.open_turn()?.steering.push(text),
            Record::Interrupted { steering } => self.open_turn()?.steering = steering,
            Record::Action { summary, at, kind } => {
                self.open_turn()?.observe(kind, dated_action(&summary, at))
            }
            Record::Complete {
                completion,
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
                self.followup = Default::default();
                self.state.completion = completion;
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
        let recovery = self.remember_unfinished();
        Ok(Saved {
            followup: self.followup,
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
