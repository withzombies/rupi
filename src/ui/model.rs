//! Model selection and the per-request adapter used by interactive turns.
use super::*;
use anyhow::Context;
use std::borrow::Cow;
use tokio::sync::{oneshot, watch};

pub(super) fn remember(list: &mut Catalog, choice: &Choice) {
    if let Some(entry) = list
        .models
        .iter_mut()
        .find(|m| m.provider == choice.provider && m.id == choice.id)
    {
        *entry = choice.clone();
    }
}

// New images are validated at launch. Keep previous turns intact so a user
// can switch back to the vision model without losing their attachments.
fn for_model(messages: &[Message], vision: Option<bool>) -> Cow<'_, [Message]> {
    if vision == Some(true)
        || !messages
            .iter()
            .any(|m| matches!(m, Message::UserImages { .. }))
    {
        return Cow::Borrowed(messages);
    }
    Cow::Owned(
        messages
            .iter()
            .map(|m| match m {
                Message::UserImages { text, images } => Message::User(format!(
                    "{text}\n[{} image(s) omitted for this model]",
                    images.len()
                )),
                other => other.clone(),
            })
            .collect(),
    )
}

// A request snapshots its settings before entering the HTTP queue. Replacing
// the choice leaves active streams and the endpoint's shared capacity intact.
struct LiveModel {
    model_for: ModelFactory,
    choice: watch::Receiver<Choice>,
    updates: bridge::Channel,
    plan: Option<String>,
}

impl LiveModel {
    // Manual compaction and overflow retries may have replaced the proposal
    // with excerpts. Restore it only in the outgoing request. Never append a
    // duplicate turn to the conversation or journal.
    fn messages<'a>(&self, request: &Request<'a>) -> Cow<'a, [Message]> {
        let mut messages = for_model(request.messages, self.choice.borrow().vision);
        if request.agent == "lead"
            && let Some(plan) = &self.plan
            && !messages.iter().rev().any(|m| matches!(m, Message::Assistant(r) if &r.text == plan || &clean(&r.text) == plan))
        {
            messages.to_mut().splice(..0, [
                Message::User("[Restored context: the complete proposal under review follows.]".into()),
                Message::Assistant(Reply {text: plan.clone(), ..Default::default()}),
            ]);
        }
        messages
    }
}

#[async_trait::async_trait]
impl Model for LiveModel {
    async fn complete(&self, request: Request<'_>) -> Result<Reply> {
        let messages = self.messages(&request);
        if request.agent == "lead" {
            let bytes = request.system.len()
                + request
                    .tools
                    .iter()
                    .map(|t| t.name.len() + t.description.len() + t.schema.to_string().len())
                    .sum::<usize>();
            let _ = self.updates.send((
                "lead".into(),
                Update::Context(context::estimate(&messages), (bytes as u64).div_ceil(4)),
            ));
        }
        let mut options = request.options;
        loop {
            // The handle belongs to this attempt only. A late keypress must
            // never cancel the next request or replay an executed tool.
            let (tx, mut retry) = oneshot::channel();
            let _ = self.updates.send((
                request.agent.into(),
                Update::Inference(tokio::time::Instant::now(), tx),
            ));
            let model = {
                let choice = self.choice.borrow();
                (self.model_for)(&choice)
            };
            tokio::select! {
                biased;
                Ok(()) = &mut retry => (),
                result = model.complete(Request { options, messages: &messages, ..request }) => {
                    // A restart accepted while polling a completed HTTP body
                    // must still discard that body's calls before dispatch.
                    retry.close();
                    if retry.try_recv().is_err() {
                        return result;
                    }
                }
            }
            options.prefer_direct = true;
            let _ = self.updates.send((
                request.agent.into(),
                Update::Note(format!(
                    "  ↻ {} · discarded partial reply, retrying",
                    request.agent
                )),
            ));
        }
    }
}

pub(super) fn live(
    choice: &Choice,
    updates: bridge::Channel,
    model_for: ModelFactory,
    plan: Option<String>,
) -> (Arc<dyn Model>, watch::Sender<Choice>) {
    let (tx, rx) = watch::channel(choice.clone());
    let model = LiveModel {
        choice: rx,
        model_for,
        updates,
        plan,
    };
    (Arc::new(model), tx)
}

impl Ui {
    pub(super) fn refresh_choice(&mut self) {
        if let Some(c) = &self.choice {
            if let Some(entry) = self.list.models.iter_mut().find(|m| m.label() == c.label()) {
                entry.endpoint.effort = c.endpoint.effort.or(entry.endpoint.effort);
                entry.endpoint.set_max_tokens(c.endpoint.max_tokens);
                entry.vision = entry.vision.or(c.vision);
                entry.cap_output();
                self.choice = Some(entry.clone());
            } else {
                self.list
                    .errors
                    .insert(0, "Stale model · r retry · current selection kept".into());
                self.list.models.insert(0, c.clone());
            }
        } else {
            self.choice = self.list.models.first().cloned()
        }
    }
    pub(super) fn choose(&mut self, i: usize) {
        if let Some(m) = self.list.models.get(i) {
            self.choice = Some(m.clone());
            self.check_model = true;
            self.open(Panel::None);
        }
    }
    fn adjust_model(&mut self, cmd: &str, arg: &str) -> Result<String> {
        let choice = self.choice.as_mut().context("No model selected")?;
        let changed = !arg.is_empty() && cmd != "/limits";
        if changed {
            if cmd == "/effort" {
                choice.endpoint.effort = if arg.eq_ignore_ascii_case("auto") {
                    None
                } else {
                    Some(Effort::from_str(arg, true).map_err(|_| {
                        anyhow::anyhow!(
                            "Use /effort auto, default, none, low, medium, high, xhigh or max"
                        )
                    })?)
                };
            } else {
                let n = arg
                    .parse::<u32>()
                    .ok()
                    .filter(|&n| n > 0)
                    .context("Use /tokens followed by a positive number")?;
                choice.endpoint.set_max_tokens(n);
                choice.cap_output();
            }
            remember(&mut self.list, choice);
            if let Some(run) = &self.run {
                run.model.send_replace(choice.clone());
            }
        }
        let info = if cmd == "/effort" {
            let level = choice
                .endpoint
                .reasoning_effort()
                .unwrap_or(Effort::Default)
                .label();
            if choice.endpoint.effort.is_none() {
                format!("Reasoning effort · auto ({level})")
            } else {
                format!("Reasoning effort · {level}")
            }
        } else {
            choice.limits()
        };
        Ok(if changed && self.busy() {
            format!("Next requests · {info}")
        } else {
            info
        })
    }
    pub(super) fn model_command(&mut self, cmd: &str, arg: &str) {
        let (message, color) = match self.adjust_model(cmd, arg) {
            Ok(s) => (s, MINT),
            Err(e) => (e.to_string(), GOLD),
        };
        self.note(&message, color);
        if self.busy() {
            self.hint = message;
        }
    }
    pub(super) fn retry_model(&mut self, name: &str) -> Result<String> {
        let active = self
            .members
            .iter()
            .filter(|(_, m)| m.retry.as_ref().is_some_and(|tx| !tx.is_closed()))
            .map(|(n, _)| n.clone())
            .collect::<Vec<_>>();
        let target = if name.is_empty() {
            ensure!(!active.is_empty(), "No model request in progress");
            ensure!(active.len() == 1, "Use /retry name · {}", active.join(" "));
            &active[0]
        } else {
            name
        };
        let tx = self
            .members
            .get_mut(target)
            .and_then(|m| m.retry.take())
            .with_context(|| format!("No model request for {target}"))?;
        ensure!(tx.send(()).is_ok(), "{target}'s request already finished");
        Ok(format!("Retrying {target}"))
    }
}
