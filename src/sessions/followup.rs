//! Interrupted text that had no tool effects or delivered steering stays
//! outside the transcript until an explicit continuation in the same mode.
use super::*;

#[derive(Default)]
pub struct Followup(Option<(Mode, String)>);

fn continuing(text: &str) -> bool {
    text.trim().eq_ignore_ascii_case("continue")
}

impl Followup {
    pub fn available(&self) -> bool {
        self.0.is_some()
    }

    // Reconstruct only unfinished turns. Completed turns already contain
    // the exact context they used, including any interrupted follow-up.
    pub(super) fn recover(&mut self, state: &mut Session, turn: &Turn) -> usize {
        self.track(state, &turn.prompt, turn.mode, turn.images);
        self.interrupt(state, &turn.prompt, &turn.actions, &turn.steering)
    }

    fn track(&mut self, state: &Session, text: &str, mode: Mode, images: usize) -> bool {
        if continuing(text) && images == 0 && self.0.as_ref().is_some_and(|(m, _)| *m == mode) {
            return true;
        }
        // First prompts and missing attachments require resubmission.
        self.0 = (!state.messages.is_empty() && images == 0 && !continuing(text))
            .then(|| (mode, text.to_owned()));
        false
    }

    /// Run after the journal checkpoint. A completed turn will then contain
    /// these messages exactly once, even after a second restart.
    pub fn begin(&mut self, state: &mut Session, text: &str, mode: Mode, images: usize) {
        if self.track(state, text, mode, images) {
            self.append(state);
        }
    }

    fn append(&self, state: &mut Session) {
        if let Some((_, text)) = &self.0 {
            state.messages.push(Message::User(text.clone()));
            state.messages.push(Message::Assistant(rupi::Reply {
                text: "[Follow-up interrupted before a result was recorded. Preserve the latest correction and check the current files.]".into(),
                ..Default::default()
            }));
        }
    }

    pub fn interrupt(
        &mut self,
        state: &mut Session,
        prompt: &str,
        actions: &[String],
        steering: &[String],
    ) -> usize {
        if actions.is_empty() && steering.is_empty() {
            return 0;
        }
        let start = state.messages.len();
        if continuing(prompt) {
            self.append(state);
        }
        self.0 = None;
        remember_interruption(state, prompt, actions, steering);
        state.messages.len() - start
    }
}
