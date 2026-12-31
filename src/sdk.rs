//! A single-step driver for applications that own their loop and tool policy.
//! No workspace, implicit tools, built-in prompt or terminal is required.
use crate::*;
use anyhow::{Result, ensure};
use futures_util::{StreamExt, future::BoxFuture, stream};
use std::{collections::HashMap, future::Future, sync::Arc};

type Handler = Arc<dyn Fn(Value) -> BoxFuture<'static, Result<String>> + Send + Sync>;

/// Insertion order is stable across requests. A registered handler is trusted
/// to perform its own authorization. Nothing runs until the caller dispatches it.
#[derive(Clone, Default)]
pub struct ToolSet {
    definitions: Vec<Tool>,
    handlers: HashMap<String, Handler>,
}
impl ToolSet {
    pub fn register<F, Fut>(&mut self, tool: Tool, handler: F) -> Result<()>
    where
        F: Fn(Value) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<String>> + Send + 'static,
    {
        ensure!(
            !tool.name.is_empty() && !self.handlers.contains_key(&tool.name),
            "empty or duplicate tool name"
        );
        self.handlers.insert(
            tool.name.clone(),
            Arc::new(move |args| Box::pin(handler(args))),
        );
        self.definitions.push(tool);
        Ok(())
    }
    pub fn definitions(&self) -> &[Tool] {
        &self.definitions
    }
    pub async fn dispatch(&self, call: &Call) -> ToolResult {
        let result = match self.handlers.get(&call.name) {
            Some(f) => f(call.args.clone()).await,
            None => Err(anyhow::anyhow!("unknown tool {}", call.name)),
        };
        ToolResult::from_call(call, result)
    }
    /// Opt in to bounded concurrency for independent operations. Results
    /// remain in model call order, regardless of completion order.
    pub async fn execute_parallel(
        &self,
        calls: &[Call],
        limit: std::num::NonZeroUsize,
    ) -> Vec<ToolResult> {
        stream::iter(calls)
            .map(|call| self.dispatch(call))
            .buffered(limit.get())
            .collect()
            .await
    }
    /// Dispatch in order, suitable for calls with dependencies or side effects.
    pub async fn execute(&self, calls: &[Call]) -> Vec<ToolResult> {
        let mut results = Vec::with_capacity(calls.len());
        for call in calls {
            results.push(self.dispatch(call).await)
        }
        results
    }
}
impl ToolResult {
    pub fn from_call(call: &Call, result: Result<String>) -> Self {
        Self {
            id: call.id.clone(),
            name: call.name.clone(),
            error: result.is_err(),
            content: result.unwrap_or_else(|e| format!("Error: {e:#}")),
        }
    }
}

/// Holds the transcript. `step` runs one inference, leaving tool calls pending
/// for inspection, approval, rejection, or application-specific execution.
pub struct Driver {
    pub model: Arc<dyn Model>,
    pub system: String,
    pub name: String,
    pub tools: ToolSet,
    pub observer: Arc<dyn Observer>,
    messages: Vec<Message>,
}
impl Driver {
    pub fn new(model: Arc<dyn Model>, system: impl Into<String>) -> Self {
        Self {
            model,
            system: system.into(),
            name: "lead".into(),
            tools: ToolSet::default(),
            observer: Arc::new(()),
            messages: vec![],
        }
    }
    pub fn messages(&self) -> &[Message] {
        &self.messages
    }
    /// Atomically load a transcript without invoking a model or tool.
    /// A final unresolved batch stays pending for the caller to handle.
    pub fn restore(&mut self, messages: Vec<Message>) -> Result<()> {
        let mut pending: &[Call] = &[];
        for message in &messages {
            if let Message::Results(results) = message {
                check_results(pending, results)?;
                pending = &[];
                continue;
            }
            ensure!(
                pending.is_empty(),
                "missing results for previous tool calls"
            );
            if let Message::Assistant(reply) = message {
                check_calls(&reply.calls)?;
                pending = &reply.calls;
            }
        }
        self.messages = messages;
        Ok(())
    }
    pub fn pending(&self) -> &[Call] {
        match self.messages.last() {
            Some(Message::Assistant(r)) => &r.calls,
            _ => &[],
        }
    }
    pub fn user(&mut self, text: impl Into<String>) -> Result<()> {
        self.user_with_images(text, vec![])
    }
    pub fn user_with_images(&mut self, text: impl Into<String>, images: Vec<Image>) -> Result<()> {
        ensure!(
            self.pending().is_empty(),
            "resolve pending calls before adding input"
        );
        self.messages.push(Message::user(text, images));
        Ok(())
    }
    pub fn results(&mut self, results: Vec<ToolResult>) -> Result<()> {
        check_results(self.pending(), &results)?;
        for result in &results {
            self.observer.event(&self.name, Event::Result(result))
        }
        self.messages.push(Message::Results(results));
        Ok(())
    }
    pub async fn step(&mut self) -> Result<Reply> {
        self.step_with(StepOptions::default()).await
    }
    pub async fn step_with(&mut self, options: StepOptions) -> Result<Reply> {
        ensure!(
            self.pending().is_empty(),
            "resolve pending calls before stepping"
        );
        let reply = infer(
            &*self.model,
            &*self.observer,
            &self.name,
            &self.system,
            &self.messages,
            self.tools.definitions(),
            options,
        )
        .await?;
        for call in &reply.calls {
            self.observer.event(&self.name, Event::Tool(call))
        }
        self.messages.push(Message::Assistant(reply.clone()));
        Ok(reply)
    }
}

fn check_results(calls: &[Call], results: &[ToolResult]) -> Result<()> {
    ensure!(
        !calls.is_empty()
            && calls.len() == results.len()
            && calls
                .iter()
                .zip(results)
                .all(|(c, r)| c.id == r.id && c.name == r.name),
        "expected matching results in call order"
    );
    Ok(())
}
/// A completed reply whose entire tool batch was rejected before dispatch.
/// Transport failures and errors from tools already run must stay distinct.
#[derive(Debug)]
pub(crate) struct InvalidCall(pub String);
impl std::fmt::Display for InvalidCall {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for InvalidCall {}

fn check_calls(calls: &[Call]) -> Result<()> {
    let mut ids = std::collections::HashSet::new();
    for call in calls {
        ensure!(
            !call.name.trim().is_empty() && !call.id.trim().is_empty(),
            InvalidCall("expected tool name and call ID".into())
        );
        ensure!(
            call.args.is_object(),
            InvalidCall(format!("expected object arguments for {}", call.name))
        );
        ensure!(
            ids.insert(&call.id),
            InvalidCall("duplicate tool call ID in one reply".into())
        );
    }
    Ok(())
}

pub(crate) async fn infer(
    model: &dyn Model,
    observer: &dyn Observer,
    agent: &str,
    system: &str,
    messages: &[Message],
    tools: &[Tool],
    options: StepOptions,
) -> Result<Reply> {
    ensure!(
        options.max_tokens != Some(0),
        "expected a positive token limit"
    );
    ensure!(
        !options.require_tool || !tools.is_empty(),
        "no tools available"
    );
    use std::sync::atomic::{AtomicBool, Ordering};
    let streamed = AtomicBool::new(false);
    let delta = |s: &str| {
        if !s.is_empty() {
            streamed.store(true, Ordering::Relaxed);
            observer.event(agent, Event::Delta(s));
        }
    };
    let thinking = |s: &str| observer.event(agent, Event::Thinking(s));
    let progress = |p: ToolProgress<'_>| observer.event(agent, Event::Preparing(p));
    let reserve = || {
        observer.reserve_request()?;
        observer.phase(agent, RunPhase::ModelRequest);
        Ok(())
    };
    reserve()?;
    let reply = model
        .complete(Request {
            agent,
            retry: &reserve,
            options,
            system,
            messages,
            tools,
            progress: &progress,
            delta: &delta,
            thinking: &thinking,
        })
        .await?;
    check_calls(&reply.calls)?;
    observer.inferred(agent, &reply);
    // A provider can return the entire answer without calling delta. Give
    // every observer the text before Usage closes this inference.
    if !streamed.load(Ordering::Relaxed) && !reply.text.is_empty() {
        observer.event(agent, Event::Delta(&reply.text));
    }
    let bytes = reply.text.len()
        + reply.reasoning.len()
        + reply
            .calls
            .iter()
            .map(|c| c.name.len() + c.args.to_string().len())
            .sum::<usize>();
    observer.event(
        agent,
        Event::Usage {
            tokens: reply.output_tokens,
            bytes,
        },
    );
    Ok(reply)
}
