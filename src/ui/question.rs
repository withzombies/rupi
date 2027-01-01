//! Tool permissions and questions share a panel, but only permissions can
//! send a boolean decision to an agent. The labels are presentation only.
use super::*;
use tokio::sync::oneshot;

enum Recipient {
    Permission(oneshot::Sender<bool>),
    Question(oneshot::Sender<Option<String>>, Option<Recommendation>),
}

pub(super) struct Prompt {
    pub title: String,
    pub options: Vec<String>,
    reply: Recipient,
    deadline: Option<Instant>,
}

const ALLOW: usize = 1;
const TYPING: Duration = Duration::from_secs(1);

impl Prompt {
    pub fn approval(title: String) -> (Self, oneshot::Receiver<bool>) {
        let (tx, rx) = oneshot::channel();
        (
            Self {
                title,
                options: vec!["Deny".into(), "Allow once".into()],
                reply: Recipient::Permission(tx),
                deadline: None,
            },
            rx,
        )
    }

    pub fn question(
        title: String,
        options: Vec<String>,
        recommendation: Option<Recommendation>,
    ) -> (Self, oneshot::Receiver<Option<String>>) {
        let (tx, rx) = oneshot::channel();
        (
            Self {
                title,
                options,
                reply: Recipient::Question(tx, recommendation),
                deadline: None,
            },
            rx,
        )
    }

    pub fn permission(&self) -> bool {
        matches!(self.reply, Recipient::Permission(_))
    }

    pub fn recommendation(&self) -> Option<Recommendation> {
        match self.reply {
            Recipient::Question(_, rec) => rec,
            Recipient::Permission(_) => None,
        }
    }

    pub fn countdown(&self) -> Option<String> {
        let left = self.deadline?.saturating_duration_since(Instant::now());
        let seconds = left.as_secs() + u64::from(left.subsec_nanos() != 0);
        Some(format!(
            "Auto #{} in {seconds}s",
            self.recommendation()?.index + 1
        ))
    }

    fn closed(&self) -> bool {
        match &self.reply {
            Recipient::Permission(tx) => tx.is_closed(),
            Recipient::Question(tx, _) => tx.is_closed(),
        }
    }

    fn expired(&self) -> bool {
        self.deadline.is_some_and(|at| Instant::now() >= at)
    }

    fn answer_automatically(self) -> Option<String> {
        let Recipient::Question(tx, Some(rec)) = self.reply else {
            return None;
        };
        let seconds = rec.timeout?.as_secs();
        let choice = self.options.get(rec.index)?;
        tx.send(Some(rec.automatic_answer(choice))).ok()?;
        Some(format!(
            "  ↪ Auto #{} after {seconds}s · {choice}",
            rec.index + 1
        ))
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
            Recipient::Question(tx, _) => {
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

    /// Return to the waiting prompt. Going there on purpose is not typing on
    /// by accident, so the next key may decide.
    pub(super) fn review_input(&mut self) {
        self.composed = None;
        self.panel = Panel::Question;
    }

    pub(super) fn request_input(&mut self, prompt: Prompt) {
        self.inputs.push_back(prompt);
        if self.inputs.len() == 1 {
            self.return_panel = self.bookmark();
            self.present_question();
        }
    }

    fn present_question(&mut self) {
        // A "y" in the current draft must never become consent, including
        // when an earlier question expires while the user is composing.
        let composing = self.panel == Panel::None && !self.edit.is_empty();
        self.open(Panel::Question);
        if composing {
            self.panel = Panel::None;
        }
        // A question behind another decision gets its own full interval.
        let prompt = &mut self.inputs[0];
        if let Some(rec) = prompt.recommendation() {
            self.index = rec.index;
            prompt.deadline = rec.timeout.map(|wait| Instant::now() + wait);
        }
    }

    pub(super) fn prune_prompts(&mut self) {
        let stale = self.inputs.front().is_some_and(Prompt::closed);
        self.inputs.retain(|p| !p.closed());
        if stale {
            self.next_question();
        } else if self.inputs.front().is_some_and(Prompt::expired) {
            let prompt = self.inputs.pop_front().unwrap();
            if let Some(note) = prompt.answer_automatically() {
                self.note(note, GOLD);
            }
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
            let back = std::mem::take(&mut self.return_panel);
            if self.panel == Panel::None && !self.edit.is_empty() {
                self.open(Panel::None);
            } else {
                self.return_to(back);
            }
        } else {
            self.present_question();
        }
    }

    pub(super) fn question_key(&mut self, key: KeyEvent) {
        // Keys can arrive after the deadline but before the next UI tick.
        // Never apply one of those keys to the next decision.
        if self
            .inputs
            .front()
            .is_some_and(|p| p.closed() || p.expired())
        {
            self.prune_prompts();
            return;
        }
        let permission = self.approving();
        // Sending a draft can reveal an approval under the next keystroke.
        // Wait for a pause, so "you…" or "no…" never decides it.
        if permission
            && matches!(key.code, K::Char(_) | K::Enter)
            && self.composed.is_some_and(|at| at.elapsed() < TYPING)
        {
            self.composed = Some(Instant::now());
            self.hint = "Still typing? Pause, then choose".into();
            return;
        }
        match key.code {
            K::Esc => self.answer(true),
            K::Char('y') if permission && key.modifiers.is_empty() => {
                self.index = ALLOW;
                self.answer(false);
            }
            K::Char('n') if permission && key.modifiers.is_empty() => self.answer(true),
            K::Enter if !permission && self.answer.lines().join("\n").trim() == "/draft" => {
                self.answer = editor("");
                self.panel = Panel::None;
            }
            K::Enter => self.answer(false),
            K::Char('j') if permission => self.scroll.by(4),
            K::Char('k') if permission => self.scroll.by(-4),
            K::PageDown => self.scroll.by(8),
            K::PageUp => self.scroll.by(-8),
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
