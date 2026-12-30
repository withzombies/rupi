//! One optional nonblocking decision per lead. Its future belongs to the
//! current turn, so cancellation closes the prompt and all wakeups with it.
use super::*;
use tokio::sync::Notify;

#[derive(Default)]
enum State {
    #[default]
    Idle,
    Requested(String, Vec<String>, Recommendation),
    Waiting,
    Answered(String),
}

#[derive(Default)]
pub(super) struct Decision {
    state: Mutex<State>,
    requested: Notify,
    answered: Notify,
}

impl Decision {
    pub fn pending(&self) -> bool {
        !matches!(*self.state.lock().unwrap(), State::Idle)
    }

    pub fn ready(&self) -> bool {
        matches!(*self.state.lock().unwrap(), State::Answered(_))
    }

    pub fn request(
        &self,
        question: String,
        options: Vec<String>,
        rec: Recommendation,
    ) -> Result<String> {
        let mut state = self.state.lock().unwrap();
        ensure!(
            matches!(*state, State::Idle),
            "a question is already pending"
        );
        *state = State::Requested(question, options, rec);
        self.requested.notify_one();
        Ok("Question sent. Continue independent work. The answer will arrive automatically before a later step. Do not assume a decision.".into())
    }

    pub async fn wait(&self) {
        let wake = self.answered.notified();
        if !self.ready() {
            wake.await;
        }
    }

    pub fn take(&self) -> Option<String> {
        let mut state = self.state.lock().unwrap();
        if let State::Answered(answer) = &mut *state {
            let s = std::mem::take(answer);
            *state = State::Idle;
            Some(s)
        } else {
            None
        }
    }
}

impl Board {
    pub(super) async fn drive_questions(&self, observer: &dyn Observer) {
        let decision = &self.decision;
        loop {
            decision.requested.notified().await;
            let request = std::mem::replace(&mut *decision.state.lock().unwrap(), State::Waiting);
            let State::Requested(title, options, rec) = request else {
                unreachable!("only a new question wakes the driver")
            };
            let answer = tokio::select! {
                biased;
                answer = observer.ask_with_recommendation("lead", &title, &options, Some(rec)) => answer,
                _ = self.queued() => None,
            };
            let notice = json!({"question":title,"answer":answer,"dismissed":answer.is_none()});
            *decision.state.lock().unwrap() =
                State::Answered(format!("[Question response] {notice}"));
            decision.answered.notify_waiters();
            self.wake.notify_waiters();
        }
    }
}
