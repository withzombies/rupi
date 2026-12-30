//! Optional follow-up suggestions are editable messages, never commands.
use super::*;

#[derive(Default)]
pub(super) enum Suggestion {
    #[default]
    Idle,
    Pending(Task<Result<String>>),
    Ready(String),
}

impl Suggestion {
    pub fn pending(&self) -> bool {
        matches!(self, Self::Pending(_))
    }

    pub fn text(&self) -> Option<&str> {
        if let Self::Ready(text) = self {
            Some(text)
        } else {
            None
        }
    }

    pub async fn poll(&mut self) {
        if let Self::Pending(task) = self
            && let Some(result) = task.try_join().await
        {
            *self = match result {
                Ok(Ok(text)) => Self::Ready(text),
                _ => Self::Idle,
            };
        }
    }
}

impl Ui {
    pub(super) fn suggest(&mut self) {
        self.commands.clear_next();
        if !self.commands.suggest || self.last_answer.is_empty() {
            return;
        }
        let Some(c) = &self.choice else { return };
        let mut choice = c.clone();
        choice.endpoint.max_tokens = choice.endpoint.max_tokens.min(160);
        let model = (self.model_for)(&choice, None);
        let last = short(&self.last_answer, 1800);
        let prompt = short(&self.last_prompt, 600);
        self.commands.next = Suggestion::Pending(Task::spawn(async move {
            let mut d = sdk::Driver::new(
                model,
                "Suggest a natural, useful next user prompt. Reply with one short sentence only, no formatting or slash commands. Do not perform the task.",
            );
            d.user(format!("Previous user request: {prompt}\nAnswer: {last}"))?;
            let reply = d.step().await?;
            let text = clipboard::normalize(&reply.text);
            let s = text.trim().trim_matches('"').trim();
            ensure!(
                !s.is_empty()
                    && !s.starts_with(['/', '!'])
                    && !s.contains('\n')
                    && s.len() <= 512
                    && clipboard::uploads(s).0.is_empty(),
                "no usable suggestion"
            );
            Ok(s.to_owned())
        }));
    }
    pub(super) fn accept_suggestion(&mut self) {
        if let Some(text) = self.commands.next.text() {
            self.edit = self.pastes.recall(&input::quote_prompt(text));
            self.commands.clear_next();
            self.history.reset();
        } else {
            self.hint = "No suggestion yet · /suggest on".into()
        }
    }
}

#[cfg(test)]
mod tests;
