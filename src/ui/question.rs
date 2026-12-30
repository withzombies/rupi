//! Tool permissions and questions share a panel, but only permissions can
//! send a boolean decision to an agent. The labels are presentation only.
use super::*;
use tokio::sync::oneshot;

enum Recipient {
    Permission(oneshot::Sender<bool>),
    Question(oneshot::Sender<Option<String>>),
}

pub(super) struct Prompt {
    pub title: String,
    pub options: Vec<String>,
    reply: Recipient,
}

const ALLOW: usize = 1;

impl Prompt {
    pub fn approval(title: String) -> (Self, oneshot::Receiver<bool>) {
        let (tx, rx) = oneshot::channel();
        (
            Self {
                title,
                options: vec!["Deny".into(), "Allow once".into()],
                reply: Recipient::Permission(tx),
            },
            rx,
        )
    }

    pub fn question(
        title: String,
        options: Vec<String>,
    ) -> (Self, oneshot::Receiver<Option<String>>) {
        let (tx, rx) = oneshot::channel();
        (
            Self {
                title,
                options,
                reply: Recipient::Question(tx),
            },
            rx,
        )
    }

    pub fn permission(&self) -> bool {
        matches!(self.reply, Recipient::Permission(_))
    }

    fn closed(&self) -> bool {
        match &self.reply {
            Recipient::Permission(tx) => tx.is_closed(),
            Recipient::Question(tx) => tx.is_closed(),
        }
    }

    fn respond(self, selected: Option<usize>, draft: String) -> String {
        let answer = selected.and_then(|index| {
            if self.permission() || draft.trim().is_empty() {
                self.options.get(index).cloned()
            } else {
                let option = draft
                    .parse::<usize>()
                    .ok()
                    .and_then(|n| n.checked_sub(1))
                    .and_then(|i| self.options.get(i));
                Some(option.cloned().unwrap_or(draft))
            }
        });
        let label = answer.as_deref().unwrap_or("dismissed").to_owned();
        match self.reply {
            Recipient::Permission(tx) => {
                let _ = tx.send(selected == Some(ALLOW));
            }
            Recipient::Question(tx) => {
                let _ = tx.send(answer);
            }
        }
        label
    }
}

impl Ui {
    pub(super) fn approving(&self) -> bool {
        self.panel == Panel::Question && self.inputs.front().is_some_and(Prompt::permission)
    }

    pub(super) fn request_input(&mut self, prompt: Prompt) {
        self.inputs.push_back(prompt);
        if self.inputs.len() == 1 {
            self.return_panel = (self.panel, self.index, self.scroll);
            // A "y" in the current draft must never become consent.
            let composing = self.panel == Panel::None && !self.edit.is_empty();
            self.open(Panel::Question);
            if composing {
                self.panel = Panel::None;
            }
        }
    }

    pub(super) fn prune_prompts(&mut self) {
        let stale = self.inputs.front().is_some_and(Prompt::closed);
        self.inputs.retain(|p| !p.closed());
        if stale {
            self.next_question();
        }
    }

    pub(super) fn answer(&mut self, cancel: bool) {
        let Some(p) = self.inputs.front() else { return };
        let custom = self.answer.lines().join("\n");
        if !cancel && self.index >= p.options.len() && custom.trim().is_empty() {
            self.hint = "Enter an answer or Esc to dismiss".into();
            return;
        }
        let prompt = self.inputs.pop_front().unwrap();
        let answer = prompt.respond((!cancel).then_some(self.index), custom);
        self.note(format!("  ↪ {answer}"), MUTED);
        self.next_question();
    }

    fn next_question(&mut self) {
        if self.inputs.is_empty() {
            (self.panel, self.index, self.scroll) = std::mem::take(&mut self.return_panel);
        } else {
            self.open(Panel::Question);
        }
    }

    pub(super) fn question_key(&mut self, key: KeyEvent) {
        let permission = self.approving();
        match key.code {
            K::Esc => self.answer(true),
            K::Char('y') if permission && key.modifiers.is_empty() => {
                self.index = ALLOW;
                self.answer(false);
            }
            K::Char('n') if permission && key.modifiers.is_empty() => self.answer(true),
            K::Enter => self.answer(false),
            K::Char('j') if !permission && key.modifiers == Mod::CONTROL => {
                self.answer.insert_newline();
            }
            K::Char('j') if permission => self.scroll = self.scroll.saturating_add(4),
            K::Char('k') if permission => self.scroll = self.scroll.saturating_sub(4),
            K::PageDown => self.scroll = self.scroll.saturating_add(8),
            K::PageUp => self.scroll = self.scroll.saturating_sub(8),
            K::Up => self.index = self.index.saturating_sub(1),
            K::Down | K::Tab | K::BackTab => {
                let n = self.inputs[0].options.len().max(1);
                self.index = (self.index + if key.code == K::BackTab { n - 1 } else { 1 }) % n;
            }
            _ if !permission => {
                self.answer.input(key);
            }
            _ => (),
        }
    }
}

#[cfg(test)]
mod tests;
