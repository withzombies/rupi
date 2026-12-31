//! Model selection and the per-request adapter used by interactive turns.
use super::*;
use anyhow::Context;
use sessions::Target;
use std::{borrow::Cow, collections::HashMap};
use tokio::sync::{oneshot, watch};

pub(super) fn http(choice: &Choice, updates: Option<bridge::Channel>) -> Arc<dyn Model> {
    let mut model = choice.endpoint.model(&choice.id);
    if let Some(updates) = updates {
        model = model.with_file_preview(move |who, draft| {
            let _ = updates.send((who.into(), Update::Draft(code::Draft::new(draft))));
        });
    }
    Arc::new(model)
}

pub(super) fn remember(list: &mut Catalog, choice: &Choice) {
    if let Some(i) = Target::from(choice).index(list) {
        list.models[i] = choice.clone();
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
    trace: Option<Arc<dyn rupi::http::Trace>>,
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
    fn suggested_workers(&self) -> Option<usize> {
        self.choice.borrow().endpoint.suggested_workers()
    }
    fn separate_worker_context(&self) -> bool {
        self.choice.borrow().endpoint.separate_worker_context()
    }
    fn worker_roster_boundary(&self) -> bool {
        self.choice.borrow().endpoint.worker_roster_boundary()
    }
    fn worker_project_prefill_timeout(&self, batch_size: usize) -> std::time::Duration {
        self.choice
            .borrow()
            .endpoint
            .worker_project_prefill_timeout(batch_size)
    }
    fn worker_prefill_timeout(&self, batch_size: usize) -> std::time::Duration {
        self.choice
            .borrow()
            .endpoint
            .worker_prefill_timeout(batch_size)
    }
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
                Update::Context(
                    context::HistorySize::for_route(
                        &messages,
                        self.choice.borrow().endpoint.api() == rupi::http::Api::OpenAi,
                    ),
                    (bytes as u64).div_ceil(4),
                ),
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
                let mut choice = self.choice.borrow().clone();
                choice.endpoint.trace = self.trace.clone();
                (self.model_for)(&choice, Some(self.updates.clone()))
            };
            tokio::select! {
                biased;
                Ok(()) = &mut retry => (),
                result = model.complete(Request { options, messages: &messages, ..request }) => {
                    // A restart accepted while polling a completed HTTP body
                    // must still discard that body's calls before dispatch.
                    retry.close();
                    if retry.try_recv().is_err() {
                        if request.agent=="lead" && let Ok(reply)=&result && let Some(input)=reply.input_tokens {
                            let _=self.updates.send(("lead".into(),Update::PromptUsage(input)));
                        }
                        return result;
                    }
                }
            }
            (request.retry)()?;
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
    trace: Option<Arc<dyn rupi::http::Trace>>,
) -> (Arc<dyn Model>, watch::Sender<Choice>) {
    let (tx, rx) = watch::channel(choice.clone());
    let model = LiveModel {
        trace,
        choice: rx,
        model_for,
        updates,
        plan,
    };
    (Arc::new(model), tx)
}

impl Ui {
    pub(super) fn refresh_models(&mut self, mut list: Catalog) {
        // Carry user settings across reordering. Use fresh capabilities and
        // the original request ceiling, never an old provider's lower cap.
        let previous: HashMap<_, _> = self
            .list
            .models
            .iter()
            .chain(&self.choice)
            .map(|model| (Target::from(model), model))
            .collect();
        for entry in &mut list.models {
            if let Some(old) = previous.get(&Target::from(&*entry)) {
                entry.endpoint.effort = old.endpoint.effort;
                if let Some(n) = old.endpoint.requested_max_tokens() {
                    entry.endpoint.set_max_tokens(n);
                }
                entry.vision = entry.vision.or(old.vision);
                entry.cap_output();
            }
        }

        self.choice = match self.choice.take() {
            Some(current) => {
                if let Ok(fresh) = Target::from(&current).find(&list) {
                    Some(fresh.clone())
                } else {
                    list.errors
                        .insert(0, "Stale model · r retry · current selection kept".into());
                    list.models.insert(0, current.clone());
                    Some(current)
                }
            }
            None => list.models.first().cloned(),
        };
        self.list = list;
    }

    pub(super) fn select_model(&mut self, arg: &str) {
        if arg.is_empty() {
            self.open(Panel::Models);
            return;
        }
        match self.list.select(arg).cloned() {
            Ok(model) => self.use_model(model),
            Err(error) => self.note(error.to_string(), GOLD),
        }
    }

    pub(super) fn choose(&mut self, i: usize) {
        if let Some(m) = self.list.models.get(i) {
            self.use_model(m.clone());
        }
    }

    pub(super) fn use_model(&mut self, model: Choice) {
        self.context.calibration = None;
        self.choice = Some(model);
        self.check_model = true;
        self.open(Panel::None);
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
            .filter(|(_, m)| m.retryable())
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
            .and_then(Member::take_retry)
            .with_context(|| format!("No model request for {target}"))?;
        ensure!(tx.send(()).is_ok(), "{target}'s request already finished");
        Ok(format!("Retrying {target}"))
    }
}

#[cfg(test)]
mod tests;
