//! OpenAI Chat Completions and Anthropic Messages transports.
mod preview;
pub use preview::{FileField, FilePreview};
mod retry;
mod trace;
use crate::*;
use anyhow::{Context, Result, bail, ensure};
use eventsource_stream::Eventsource;
use futures_util::StreamExt;
use reqwest::{Client, RequestBuilder, Response};
use serde::Deserialize;
use serde_json::json;
use std::{collections::BTreeMap, sync::Arc, time::Duration};
use tokio::sync::Semaphore;
pub use trace::{Exchange, Finish, MAX_CAPTURE_BYTES, RequestMetrics, Trace};

/// Protocol version used for both live and replayed Messages requests.
pub const ANTHROPIC_VERSION: &str = "2023-06-01";

/// No redirects. A client restricted to plain HTTP needs no system trust
/// store. In particular a local inference server works on a minimal Linux
/// installation with no CA package. HTTPS keeps the platform verifier.
pub(crate) fn client_builder(url: &reqwest::Url) -> Result<reqwest::ClientBuilder> {
    let builder = Client::builder().redirect(reqwest::redirect::Policy::none());
    if url.scheme() == "http" {
        let config = rustls::ClientConfig::builder_with_provider(
            rustls::crypto::aws_lc_rs::default_provider().into(),
        )
        .with_safe_default_protocol_versions()?
        .with_root_certificates(rustls::RootCertStore::empty())
        .with_no_client_auth();
        return Ok(builder.tls_backend_preconfigured(config));
    }
    Ok(builder)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[cfg_attr(feature = "cli", derive(clap::ValueEnum))]
pub enum Api {
    #[serde(rename = "openai-completions", alias = "openai")]
    #[cfg_attr(feature = "cli", value(name = "openai", alias = "openai-completions"))]
    OpenAi,
    #[serde(rename = "anthropic-messages", alias = "anthropic")]
    #[cfg_attr(feature = "cli", value(alias = "anthropic-messages"))]
    Anthropic,
}
/// Reasoning requested from the provider, independent of displaying thinking.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "cli", derive(clap::ValueEnum))]
pub enum Effort {
    Default,
    None,
    Low,
    Medium,
    High,
    Xhigh,
    Max,
}
impl Effort {
    pub fn label(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::None => "none",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Xhigh => "xhigh",
            Self::Max => "max",
        }
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Template {
    Nemo,
    Qwen,
}

#[derive(Clone, Copy)]
pub(crate) struct Profile {
    pub effort: Effort,
    pub max_tokens: u32,
    worker_ceiling: usize,
    template: Template,
}

fn superalloy_profile(id: &str) -> Option<Profile> {
    let id = id.to_ascii_lowercase();
    let model = id.rsplit('/').next()?;
    let (effort, template) = if id.contains("nemochonk") {
        (Effort::Low, Template::Nemo)
    } else if model == "qwen4-35b-a3b" || model.starts_with("qwen4-35b-a3b-") {
        // This model can spend more than 8K tokens before its first call.
        // Ordinary requests use the server's reasoning policy.
        (Effort::Default, Template::Qwen)
    } else {
        return None;
    };
    Some(Profile {
        effort,
        max_tokens: 32768,
        worker_ceiling: 31,
        template,
    })
}

#[derive(Clone)]
pub struct Endpoint {
    pub trace: Option<Arc<dyn Trace>>,
    client: Client,
    api: Api,
    base: String,
    key: Option<String>,
    pub max_tokens: u32,
    requested_max: Option<u32>,
    /// An explicit override, including Default to defer to the provider.
    pub effort: Option<Effort>,
    pub(crate) profile: Option<Profile>,
    pub stream: bool,
    capacity: Option<(usize, Arc<Semaphore>)>,
}
pub(crate) fn vision(m: &Value) -> Option<bool> {
    for path in [
        "/vision",
        "/supports_vision",
        "/capabilities/vision",
        "/capabilities/image_input/supported",
        "/capabilities/image_input",
    ] {
        if let Some(v) = m.pointer(path).and_then(Value::as_bool) {
            return Some(v);
        }
    }
    for path in [
        "/architecture/input_modalities",
        "/superalloy/input_modalities",
        "/input_modalities",
        "/modalities/input",
        "/input",
        "/capabilities",
    ] {
        if let Some(v) = m.pointer(path).and_then(Value::as_array) {
            if v.iter().any(|t| {
                matches!(
                    t.as_str(),
                    Some("image" | "images" | "vision" | "image_input")
                )
            }) {
                return Some(true);
            }
            if v.iter().any(|t| t == "text" || t == "completion") {
                return Some(false);
            }
        }
    }
    None
}
pub(crate) struct Entry {
    pub max_concurrency: Option<usize>,
    pub vision: Option<bool>,
    pub id: String,
    pub loaded: bool,
    pub context: Option<u64>,
    pub output_limit: Option<u32>,
    pub input_limit: Option<u64>,
    pub profile: Option<Profile>,
}
fn positive(v: &Value) -> Option<u64> {
    v.as_u64().filter(|n| *n > 0)
}
impl Endpoint {
    /// Origin for displaying and matching an endpoint, excluding keys and URL paths.
    pub fn origin(&self) -> String {
        reqwest::Url::parse(&self.base)
            .expect("validated base URL")
            .origin()
            .ascii_serialization()
    }
    /// Pin the output budget through discovery, including a deliberate 8192.
    pub fn set_max_tokens(&mut self, n: u32) {
        self.max_tokens = n.max(1);
        self.requested_max = Some(self.max_tokens);
    }
    /// The requested ceiling before applying limits advertised by a model.
    pub fn requested_max_tokens(&self) -> Option<u32> {
        self.requested_max
    }
    /// Limit in-flight inference streams across all subsequent clones and models.
    pub fn set_max_concurrency(&mut self, limit: usize) -> Result<()> {
        ensure!(
            (1..=Semaphore::MAX_PERMITS).contains(&limit),
            "invalid concurrency limit"
        );
        self.capacity = Some((limit, Arc::new(Semaphore::new(limit))));
        Ok(())
    }
    pub fn max_concurrency(&self) -> Option<usize> {
        self.capacity.as_ref().map(|(n, _)| *n)
    }
    /// Effective effort for ordinary requests, including discovered defaults.
    pub fn reasoning_effort(&self) -> Option<Effort> {
        self.effort.or(self.profile.map(|p| p.effort))
    }
    /// Leave a stream for the lead on profiled servers. A single-stream
    /// server can still run a worker and its lead in alternation.
    pub fn suggested_workers(&self) -> Option<usize> {
        let ceiling = self.profile?.worker_ceiling;
        Some(self.max_concurrency()?.saturating_sub(1).clamp(1, ceiling))
    }
    fn uses_template(&self, template: Template) -> bool {
        self.api == Api::OpenAi && self.profile.is_some_and(|p| p.template == template)
    }
    /// Qwen preserves consecutive user message boundaries. Superalloy can
    /// checkpoint the common project input before the unique assignment.
    pub fn separate_worker_context(&self) -> bool {
        self.uses_template(Template::Qwen)
    }
    pub fn worker_roster_boundary(&self) -> bool {
        self.uses_template(Template::Nemo)
    }
    pub fn worker_project_prefill_timeout(&self, batch_size: usize) -> Duration {
        // A concurrent lead prefill can keep a large project checkpoint
        // unpublished past two seconds. Release on output as usual.
        if self.worker_roster_boundary()
            && self.stream
            && batch_size.min(self.max_concurrency().unwrap_or(1)) >= 4
        {
            Duration::from_secs(4)
        } else {
            self.worker_prefill_timeout(batch_size)
        }
    }
    /// Superalloy can share a prefix once its first prefill finishes. A
    /// simultaneous cold batch otherwise repeats the same work per stream.
    pub fn worker_prefill_timeout(&self, batch_size: usize) -> Duration {
        // Even a pair can reuse the full project message on Qwen.
        let threshold = if self.separate_worker_context() { 2 } else { 8 };
        if self.stream
            && self.profile.is_some()
            && batch_size.min(self.max_concurrency().unwrap_or(1)) >= threshold
        {
            Duration::from_secs(2)
        } else {
            Duration::ZERO
        }
    }
    pub fn api(&self) -> Api {
        self.api
    }
    pub fn set_api(&mut self, api: Api) {
        self.api = api
    }
    pub fn new(api: Api, base: impl Into<String>, key: Option<String>) -> Result<Self> {
        let mut base = base.into();
        base.truncate(base.trim_end_matches('/').len());
        let url = reqwest::Url::parse(&base)?;
        ensure!(
            matches!(url.scheme(), "http" | "https")
                && url.query().is_none()
                && url.fragment().is_none()
                && url.username().is_empty()
                && url.password().is_none(),
            "expected HTTP base URL without credentials, query or fragment"
        );
        if url.path() == "/" {
            base.push_str("/v1")
        }
        let client = client_builder(&url)?
            .no_proxy()
            .connect_timeout(Duration::from_secs(5))
            .read_timeout(Duration::from_secs(300))
            .build()?;
        Ok(Self {
            client,
            api,
            base,
            key,
            max_tokens: 8192,
            requested_max: None,
            effort: None,
            profile: None,
            stream: true,
            trace: None,
            capacity: None,
        })
    }
    fn auth(&self, mut b: RequestBuilder) -> RequestBuilder {
        if self.api == Api::Anthropic {
            b = b.header("anthropic-version", ANTHROPIC_VERSION)
        }
        match (&self.key, self.api) {
            (Some(k), Api::OpenAi) => b.bearer_auth(k),
            (Some(k), Api::Anthropic) => b.header("x-api-key", k),
            _ => b,
        }
    }
    async fn get(&self, url: &str) -> Result<Value> {
        let response = self
            .auth(self.client.get(url))
            .timeout(Duration::from_secs(5))
            .send()
            .await?;
        Ok(checked(response).await?.json().await?)
    }
    pub async fn models(&self) -> Result<Vec<String>> {
        Ok(self
            .catalog(false)
            .await?
            .into_iter()
            .map(|m| m.id)
            .collect())
    }
    pub(crate) async fn catalog(&self, ollama: bool) -> Result<Vec<Entry>> {
        let base = self.base.trim_end_matches("/v1");
        let url = format!("{}/models", self.base);
        let mut page = match self.get(&url).await {
            Ok(v) => v,
            Err(_) if ollama => self.get(&format!("{base}/api/tags")).await?,
            Err(e) => return Err(e),
        };
        let mut entries = vec![];
        let mut cursors = std::collections::HashSet::new();
        loop {
            let models = page["data"]
                .as_array()
                .or_else(|| page["models"].as_array())
                .context("missing models data")?;
            for m in models {
                let Some(id) = m["id"].as_str().or_else(|| m["name"].as_str()) else {
                    continue;
                };
                let metadata =
                    |paths: &[&str]| paths.iter().find_map(|p| m.pointer(p).and_then(positive));
                let context = metadata(&[
                    "/context_length",
                    "/max_context_length",
                    "/context_window",
                    "/max_model_len",
                    "/superalloy/max_model_len",
                    "/limits/context_window",
                    "/top_provider/context_length",
                ]);
                let input_limit = metadata(&["/max_input_tokens", "/limits/max_input_tokens"]);
                let output_limit = metadata(&[
                    "/max_output_tokens",
                    "/max_completion_tokens",
                    "/top_provider/max_completion_tokens",
                    "/superalloy/max_output_tokens",
                    "/limits/max_output_tokens",
                ])
                .or_else(|| {
                    if self.api == Api::Anthropic {
                        positive(&m["max_tokens"])
                    } else {
                        None
                    }
                })
                .and_then(|n| n.try_into().ok());
                let profile = if self.api == Api::OpenAi
                    && (m["owned_by"] == "superalloy" || m["superalloy"].is_object())
                {
                    superalloy_profile(id)
                } else {
                    None
                };
                let max_concurrency = metadata(&[
                    "/max_concurrency",
                    "/superalloy/max_concurrency",
                    "/limits/max_concurrency",
                    "/max_concurrent_requests",
                ])
                .and_then(|n| usize::try_from(n).ok())
                .filter(|n| *n <= Semaphore::MAX_PERMITS);
                entries.push(Entry {
                    max_concurrency,
                    profile,
                    vision: vision(m),
                    id: id.into(),
                    loaded: m["loaded"] == true || m["status"] == "loaded",
                    context,
                    output_limit,
                    input_limit,
                });
            }
            if self.api != Api::Anthropic || page["has_more"] != true {
                break;
            }
            let cursor = page["last_id"].as_str().context("missing model cursor")?;
            ensure!(
                cursors.len() < 100 && cursors.insert(cursor.to_owned()),
                "invalid model pagination"
            );
            let mut next = reqwest::Url::parse(&url)?;
            next.query_pairs_mut().append_pair("after_id", cursor);
            page = self.get(next.as_str()).await?;
        }
        if ollama
            && let Ok(ps) = self.get(&format!("{base}/api/ps")).await
            && let Some(loaded) = ps["models"].as_array()
        {
            for entry in &mut entries {
                if let Some(m) = loaded
                    .iter()
                    .find(|m| m["name"] == entry.id || m["model"] == entry.id)
                {
                    entry.loaded = true;
                    entry.context = positive(&m["context_length"]).or(entry.context);
                }
            }
        }
        Ok(entries)
    }
    /// The window Ollama allocated, once the model is in memory. The size in
    /// `/api/show` is only what the architecture could support.
    pub(crate) async fn ollama_loaded(&self, id: &str) -> Result<Option<Option<u64>>> {
        let base = self.base.trim_end_matches("/v1");
        let ps = self.get(&format!("{base}/api/ps")).await?;
        let models = ps["models"].as_array().into_iter().flatten();
        Ok(models
            .into_iter()
            .find(|m| m["name"] == id || m["model"] == id)
            .map(|m| positive(&m["context_length"])))
    }
    pub(crate) async fn ollama_details(&self, id: &str) -> Result<(Option<bool>, Option<u64>)> {
        let url = format!("{}/api/show", self.base.trim_end_matches("/v1"));
        let response = self
            .auth(self.client.post(url))
            .timeout(Duration::from_secs(3))
            .json(&json!({"model":id}))
            .send()
            .await?;
        let info = checked(response).await?.json::<Value>().await?;
        let arch = info["model_info"]["general.architecture"]
            .as_str()
            .unwrap_or_default();
        let context = positive(&info["model_info"][format!("{arch}.context_length")]);
        Ok((vision(&info), context))
    }
    pub fn model(&self, id: impl Into<String>) -> HttpModel {
        HttpModel {
            endpoint: self.clone(),
            id: id.into(),
            preview: None,
        }
    }
}
#[derive(Debug)]
pub struct InputOverflow(String);
impl std::fmt::Display for InputOverflow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for InputOverflow {}
/// The server failed or went away. The same request can succeed later.
#[derive(Debug)]
pub struct Unavailable(pub String);
impl std::fmt::Display for Unavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Unavailable {}
fn disconnected(error: reqwest::Error) -> anyhow::Error {
    if error.is_builder() {
        return error.into();
    }
    Unavailable(format!("{:#}", anyhow::Error::from(error))).into()
}
/// A provider can also report a rejected request inside a stream.
fn permanent(error: &Value) -> bool {
    let code = &error["code"];
    if let Some(status) = code.as_u64() {
        return (400..500).contains(&status) && !matches!(status, 408 | 425 | 429);
    }
    [&error["type"], code].iter().any(|kind| {
        let kind = string(kind);
        [
            "invalid",
            "authentication",
            "permission",
            "not_found",
            "billing",
            "quota",
            "unsupported",
        ]
        .iter()
        .any(|s| kind.contains(s))
    })
}
fn rejection(status: reqwest::StatusCode, body: &str) -> anyhow::Error {
    let detail = format!(
        "HTTP {status}: {}",
        body.chars().take(1024).collect::<String>()
    );
    // A proxy can reject an oversized body without mentioning tokens.
    if status.as_u16() == 413 || matches!(status.as_u16(), 400 | 422) && overflowed(body) {
        InputOverflow(detail).into()
    } else if status.is_server_error() || matches!(status.as_u16(), 408 | 425 | 429) {
        Unavailable(detail).into()
    } else {
        anyhow::anyhow!(detail)
    }
}
/// Each server words this differently, in an error status or mid-stream.
fn overflowed(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    let any = |phrases: &[&str]| phrases.iter().any(|s| lower.contains(s));
    !any(&["rate limit", "rate_limit", "too many requests"])
        && any(&[
            "context_length_exceeded",
            "maximum context length",
            "context window exceeded",
            "exceeds the context",
            "prompt is too long",
            "input is too long",
            "too many input tokens",
            // llama.cpp
            "exceeds the available context",
            "exceed_context_size",
            // DS4
            "the configured context size is",
            // LM Studio
            "greater than the context length",
            // Ollama
            "prompt too long",
            // Anthropic
            "request_too_large",
        ])
}
async fn checked(r: Response) -> Result<Response> {
    let status = r.status();
    if !status.is_success() {
        return Err(rejection(status, &r.text().await?));
    }
    Ok(r)
}
pub struct HttpModel {
    endpoint: Endpoint,
    id: String,
    preview: Option<preview::Listener>,
}
impl HttpModel {
    /// Retry only explicit capacity failures, never a broken connection
    /// after generation started. A long Retry-After goes back to the caller.
    async fn send(
        &self,
        request: &Request<'_>,
        path: &str,
        body: &Value,
        queue: Duration,
    ) -> Result<(Response, trace::Attempt)> {
        let ep = &self.endpoint;
        let who = request.agent;
        for attempt in 0..=2 {
            if attempt > 0 {
                (request.retry)()?;
            }
            let request = ep.client.post(format!("{}/{path}", ep.base)).json(body);
            let mut trace = trace::Attempt::new(ep, who, path, body);
            if attempt == 0 {
                trace.exchange.metrics.queue = queue;
            }
            let res = ep
                .auth(request)
                .send()
                .await
                .inspect_err(|_| trace.exchange.state = "failed")
                .map_err(disconnected)?;
            trace.exchange.status = Some(res.status().as_u16());
            trace.exchange.stream = res
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok())
                .is_some_and(|s| s.starts_with("text/event-stream"));
            let Some(delay) = retry::delay(
                res.status().as_u16(),
                attempt,
                res.headers().get(reqwest::header::RETRY_AFTER),
            ) else {
                return Ok((res, trace));
            };
            trace.exchange.state = "retry";
            drop(trace);
            drop(res);
            tokio::time::sleep(delay).await;
        }
        unreachable!()
    }
    fn source(&self) -> String {
        format!("{} {}", self.endpoint.base, self.id)
    }
    fn body(&self, r: &Request<'_>, max_tokens: u32) -> Value {
        let ep = &self.endpoint;
        let source = self.source();
        let thinking = ep.reasoning_effort() != Some(Effort::None);
        let open = ep.api == Api::OpenAi;
        let mut messages = Vec::new();
        if open {
            messages.push(json!({"role":"system","content":r.system}))
        }
        for m in r.messages {
            match m {
                Message::UserImages { text, images } => {
                    let mut parts = Vec::new();
                    if !text.is_empty() {
                        parts.push(json!({"type":"text","text":text}))
                    }
                    for image in images {
                        parts.push(if open{
                            let url=format!("data:{};base64,{}",image.media_type(),image.base64());
                            json!({"type":"image_url","image_url":{"url":url}})
                        }else{
                            json!({"type":"image","source":{"type":"base64","media_type":image.media_type(),"data":image.base64()}})
                        })
                    }
                    messages.push(json!({"role":"user","content":parts}))
                }
                Message::User(text) => messages.push(json!({"role":"user","content":text})),
                Message::Assistant(reply) if open => {
                    let mut v = json!({"role":"assistant","content":reply.text});
                    if !reply.reasoning.is_empty() {
                        v["reasoning_content"] = json!(reply.reasoning)
                    }
                    if !reply.calls.is_empty() {
                        let calls = reply.calls.iter().map(|c| {
                            json!({
                                "id":c.id,"type":"function",
                                "function":{"name":c.name,"arguments":c.args.to_string()}
                            })
                        });
                        v["tool_calls"] = Value::Array(calls.collect());
                    }
                    messages.push(v)
                }
                Message::Assistant(reply) => {
                    let original = thinking.then(|| reply.thinking.replay(&source, reply));
                    let content = original.flatten().unwrap_or_else(|| {
                        let text = (!reply.text.is_empty())
                            .then(|| json!({"type":"text","text":reply.text}));
                        text.into_iter()
                            .chain(reply.calls.iter().map(tool_use))
                            .collect()
                    });
                    messages.push(json!({"role":"assistant","content":content}))
                }
                Message::Results(results) if open => messages.extend(
                    results
                        .iter()
                        .map(|t| json!({"role":"tool","tool_call_id":t.id,"content":t.content})),
                ),
                Message::Results(results) => {
                    let blocks = results
                        .iter()
                        .map(|t| {
                            json!({"type":"tool_result","tool_use_id":t.id,
                               "content":t.content,"is_error":t.error})
                        })
                        .collect::<Vec<_>>();
                    messages.push(json!({"role":"user","content":blocks}))
                }
            }
        }
        let tools = r
            .tools
            .iter()
            .map(|t| {
                if open {
                    json!({"type":"function","function":{
                        "name":t.name,"description":t.description,"parameters":t.schema
                    }})
                } else {
                    json!({"name":t.name,"description":t.description,"input_schema":t.schema})
                }
            })
            .collect::<Vec<_>>();
        let mut body = json!({"model":self.id,"messages":messages,"stream":ep.stream});
        // Swarm launches and retries of incomplete steps can request a
        // direct response. Always honor explicit effort choices.
        let short_named_call = r.options.require_tool
            && r.tools.len() == 1
            && r.options.max_tokens.is_some_and(|n| n <= 2048);
        // Qwen can spend the entire launch reasoning about the previous
        // inspection tools, so the forced assignment needs a direct call.
        // Elsewhere it keeps reasoning until an attempt yields nothing. It can
        // repeat the same loop on the retry unless reasoning is off.
        let direct = (ep.uses_template(Template::Nemo)
            && (short_named_call || r.options.prefer_direct || r.options.direct_retry))
            || (ep.uses_template(Template::Qwen)
                && (r.options.direct_retry
                    || (r.options.prefer_direct
                        && r.options.require_tool
                        && matches!(r.tools, [tool] if tool.name == "subagent"))));
        let effort = if ep.effort.is_none() && direct {
            Some(Effort::None)
        } else {
            ep.reasoning_effort()
        };
        if let Some(effort) = effort
            && effort != Effort::Default
        {
            if effort == Effort::None && ep.uses_template(Template::Qwen) {
                // Superalloy's Qwen template rejects "none" as an effort label.
                body["enable_thinking"] = json!(false);
            } else if open {
                body["reasoning_effort"] = json!(effort.label());
            } else if effort == Effort::None {
                body["thinking"] = json!({"type":"disabled"});
            } else {
                body["output_config"] = json!({"effort":effort.label()});
            }
        }
        if !tools.is_empty() {
            body["tools"] = Value::Array(tools);
            if r.options.require_tool {
                body["tool_choice"] = match (open, r.tools) {
                    (true, [tool]) => json!({"type":"function","function":{"name":tool.name}}),
                    (false, [tool]) => json!({"type":"tool","name":tool.name}),
                    (true, _) => json!("required"),
                    (false, _) => json!({"type":"any"}),
                };
            }
        }
        if open && ep.stream {
            body["stream_options"] = json!({"include_usage":true});
        }
        if open && ep.base.starts_with("https://api.openai.com/") {
            body["max_completion_tokens"] = json!(max_tokens)
        } else {
            body["max_tokens"] = json!(max_tokens)
        }
        if !open {
            body["system"] = json!(r.system)
        }
        body
    }
}
#[derive(Default)]
struct PartialCall {
    reported: usize,
    next_preview: usize,
    id: String,
    name: String,
    args: String,
}
impl PartialCall {
    fn progress(&mut self, request: &Request<'_>, preview: Option<&preview::Listener>) {
        if let Some(listener) = preview {
            self.preview(request.agent, listener);
        }
        let bytes = self.args.len();
        // A tool-only stream can be the first evidence that the shared
        // prefix is ready. Wake siblings on its first argument bytes, then
        // keep the usual 512-byte cadence without counting them twice.
        if !self.name.is_empty()
            && bytes > 0
            && (self.reported == 0 || bytes / 512 > self.reported / 512)
        {
            (request.progress)(ToolProgress {
                name: &self.name,
                bytes,
                added: bytes - self.reported,
            });
            self.reported = bytes;
        }
    }
}
/// An incomplete generation is never a dispatchable tool exchange.
#[derive(Debug)]
pub struct OutputLimit(pub u32);
impl std::fmt::Display for OutputLimit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Response reached the {}-token request limit · incomplete calls discarded. Use /effort low, /tokens or --max-tokens.",
            self.0
        )
    }
}
impl std::error::Error for OutputLimit {}

/// The cause of an `OutputLimit` when no answer or tool call had started.
/// A long edit that was cut off is not one of these.
#[derive(Debug)]
pub struct ReasoningOnly;
impl std::fmt::Display for ReasoningOnly {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the model produced only reasoning")
    }
}
impl std::error::Error for ReasoningOnly {}

/// Anthropic signs its thinking and expects the blocks back in order with the
/// tool results that follow. Kept in memory only, for the model that wrote it.
#[derive(Clone, Default, Debug)]
pub struct Thinking {
    source: String,
    blocks: Vec<Value>,
}
impl Thinking {
    fn new(source: String, blocks: BTreeMap<u64, Value>) -> Self {
        let blocks: Vec<_> = blocks
            .into_values()
            .filter(|b| match string(&b["type"]) {
                // Compatible servers may not sign. Those blocks are display only.
                "thinking" => !string(&b["signature"]).is_empty(),
                "text" => !string(&b["text"]).is_empty(),
                _ => true,
            })
            .collect();
        if !blocks.iter().any(thought) {
            return Self::default();
        }
        Self { source, blocks }
    }

    /// Estimated request bytes beyond the visible text and calls.
    pub fn bytes(&self) -> usize {
        let thoughts = self.blocks.iter().filter(|b| thought(b));
        thoughts.map(|b| b.to_string().len()).sum()
    }

    /// The original content, or None if this reply was edited or came from
    /// another model. A signature is only valid with its own content.
    fn replay(&self, source: &str, reply: &Reply) -> Option<Vec<Value>> {
        if self.blocks.is_empty() || self.source != source {
            return None;
        }
        let text: String = self.blocks.iter().map(|b| string(&b["text"])).collect();
        let mut calls = reply.calls.iter();
        let mut content = self.blocks.clone();
        for block in &mut content {
            if block["type"] == "tool_use" {
                let call = calls.next().filter(|c| block["id"] == c.id)?;
                *block = tool_use(call);
            }
        }
        (text == reply.text && calls.next().is_none()).then_some(content)
    }
}
fn thought(block: &Value) -> bool {
    matches!(string(&block["type"]), "thinking" | "redacted_thinking")
}
fn tool_use(call: &Call) -> Value {
    json!({"type":"tool_use","id":call.id,"name":call.name,"input":call.args})
}
fn append(value: Option<&mut Value>, part: &str) {
    if let Some(Value::String(s)) = value {
        s.push_str(part);
    }
}

#[derive(Default)]
struct Output {
    max_tokens: u32,
    source: String,
    blocks: BTreeMap<u64, Value>,
    preview: Option<preview::Listener>,
    reply: Reply,
    calls: BTreeMap<u64, PartialCall>,
    finished: bool,
}
fn string(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}
impl Output {
    fn text(&mut self, s: &str, r: &Request<'_>) {
        if !s.is_empty() {
            self.reply.text.push_str(s);
            (r.delta)(s)
        }
    }
    fn cutoff(&self) -> anyhow::Error {
        let limit = OutputLimit(self.max_tokens);
        if !self.reply.reasoning.trim().is_empty()
            && self.reply.text.trim().is_empty()
            && self.calls.is_empty()
        {
            anyhow::Error::from(ReasoningOnly).context(limit)
        } else {
            limit.into()
        }
    }
    fn has_output(&self) -> bool {
        !self.reply.text.is_empty()
            || !self.reply.reasoning.is_empty()
            || self
                .calls
                .values()
                .any(|c| !c.name.is_empty() || !c.args.is_empty())
    }

    fn push(
        &mut self,
        api: Api,
        v: &Value,
        r: &Request<'_>,
        metrics: &mut RequestMetrics,
    ) -> Result<()> {
        if !v["error"].is_null() {
            let detail = format!("provider: {}", v["error"]);
            if overflowed(&detail) {
                return Err(InputOverflow(detail).into());
            }
            ensure!(!permanent(&v["error"]), detail);
            return Err(Unavailable(detail).into());
        }
        let usage = &v["usage"];
        if let Some(n) = usage["completion_tokens_details"]["reasoning_tokens"]
            .as_u64()
            .or_else(|| usage["output_tokens_details"]["reasoning_tokens"].as_u64())
            .or_else(|| usage["reasoning_tokens"].as_u64())
        {
            self.reply.reasoning_tokens = Some(n);
        }
        let input = match api {
            Api::OpenAi => {
                if let Some(n) = usage["prompt_tokens_details"]["cached_tokens"].as_u64() {
                    metrics.cached_tokens = Some(n);
                }
                usage["prompt_tokens"].as_u64()
            }
            Api::Anthropic => {
                let usage = if v["type"] == "message_start" {
                    &v["message"]["usage"]
                } else {
                    usage
                };
                if let Some(n) = usage["cache_read_input_tokens"].as_u64() {
                    metrics.cached_tokens = Some(n);
                }
                usage["input_tokens"].as_u64().map(|n| {
                    n.saturating_add(
                        usage["cache_read_input_tokens"]
                            .as_u64()
                            .unwrap_or_default(),
                    )
                    .saturating_add(
                        usage["cache_creation_input_tokens"]
                            .as_u64()
                            .unwrap_or_default(),
                    )
                })
            }
        };
        if input.is_some() {
            self.reply.input_tokens = input;
        }
        if let Some(n) = v["usage"]["completion_tokens"]
            .as_u64()
            .or_else(|| v["usage"]["output_tokens"].as_u64())
        {
            self.reply.output_tokens = Some(n)
        }
        match api {
            Api::OpenAi => {
                let choice = &v["choices"][0];
                let m = choice.get("message").unwrap_or(&choice["delta"]);

                // A transport sentinel can follow an unsuccessful generation.
                // Never expose its accumulated calls to the dispatcher.
                // Accept only reasons that mean the model chose to stop. The
                // last two are Text Generation Inference's names for that.
                let reason = string(&choice["finish_reason"]);
                let limited = matches!(reason, "length" | "max_tokens");
                let stopped = matches!(
                    reason,
                    "stop" | "end" | "tool_calls" | "function_call" | "eos_token" | "stop_sequence"
                );
                if !reason.is_empty() && !limited && !stopped {
                    let message = m["content"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .unwrap_or(&self.reply.text);
                    bail!("provider {reason}: {message}");
                }
                let thought = m["reasoning_content"]
                    .as_str()
                    .or_else(|| m["reasoning"].as_str())
                    .unwrap_or_default();
                if !thought.is_empty() {
                    (r.thinking)(thought);
                    self.reply.reasoning.push_str(thought)
                }
                self.text(string(&m["content"]), r);
                if let Some(calls) = m["tool_calls"].as_array() {
                    for (i, t) in calls.iter().enumerate() {
                        let c = self
                            .calls
                            .entry(t["index"].as_u64().unwrap_or(i as u64))
                            .or_default();
                        if let Some(id) = t["id"].as_str() {
                            c.id = id.into()
                        }
                        let f = &t["function"];
                        c.name.push_str(string(&f["name"]));
                        match &f["arguments"] {
                            Value::Null => (),
                            Value::String(part) => c.args.push_str(part),
                            // Keep non-objects intact so finish rejects them
                            // instead of silently turning them into empty args.
                            value => c.args = value.to_string(),
                        }
                        if choice.get("delta").is_some() {
                            c.progress(r, self.preview.as_ref())
                        }
                    }
                }
                if limited {
                    return Err(self.cutoff());
                }
                self.finished |= stopped;
            }
            Api::Anthropic => {
                let index = v["index"].as_u64().unwrap_or(0);
                match string(&v["type"]) {
                    "content_block_start" => self.block(index, &v["content_block"], r),
                    "content_block_delta" => {
                        let d = &v["delta"];
                        self.text(string(&d["text"]), r);
                        if let Some(block) = self.blocks.get_mut(&index) {
                            for (field, part) in [
                                ("text", &d["text"]),
                                ("thinking", &d["thinking"]),
                                ("signature", &d["signature"]),
                            ] {
                                append(block.get_mut(field), string(part));
                            }
                        }
                        if let Some(thought) = d["thinking"].as_str() {
                            (r.thinking)(thought);
                            self.reply.reasoning.push_str(thought)
                        }
                        if let Some(part) = d["partial_json"].as_str() {
                            let c = self.calls.entry(index).or_default();
                            c.args.push_str(part);
                            c.progress(r, self.preview.as_ref())
                        }
                    }
                    "message_stop" => self.finished = true,
                    _ => {
                        if let Some(blocks) = v["content"].as_array() {
                            for (i, b) in blocks.iter().enumerate() {
                                self.block(i as u64, b, r)
                            }
                        }
                    }
                }
                let stop = v["stop_reason"]
                    .as_str()
                    .unwrap_or_else(|| string(&v["delta"]["stop_reason"]));
                match stop {
                    "max_tokens" => return Err(self.cutoff()),
                    // A full window needs less input, not a shorter answer.
                    "model_context_window_exceeded" => {
                        return Err(InputOverflow(format!("provider stopped: {stop}")).into());
                    }
                    "refusal" => bail!("provider stopped: refusal"),
                    _ => (),
                }
            }
        }
        Ok(())
    }
    fn block(&mut self, i: u64, b: &Value, r: &Request<'_>) {
        // Deltas extend these strings, so start with every field present.
        let kept = match string(&b["type"]) {
            "thinking" => Some(json!({"type":"thinking","thinking":string(&b["thinking"]),
                "signature":string(&b["signature"])})),
            "redacted_thinking" => Some(b.clone()),
            "text" => Some(json!({"type":"text","text":string(&b["text"])})),
            "tool_use" => Some(json!({"type":"tool_use"})),
            _ => None,
        };
        if let Some(kept) = kept {
            self.blocks.insert(i, kept);
        }
        if b["type"] == "thinking" {
            let thought = string(&b["thinking"]);
            (r.thinking)(thought);
            self.reply.reasoning.push_str(thought)
        } else if b["type"] == "tool_use" {
            let input = &b["input"];
            self.calls.insert(
                i,
                PartialCall {
                    reported: 0,
                    next_preview: 0,
                    id: string(&b["id"]).into(),
                    name: string(&b["name"]).into(),
                    args: if !input.is_null() && input != &json!({}) {
                        input.to_string()
                    } else {
                        String::new()
                    },
                },
            );
        } else {
            self.text(string(&b["text"]), r)
        }
    }
    fn finish(mut self, step: usize) -> Result<Reply> {
        for (index, c) in self.calls {
            ensure!(
                !c.name.is_empty(),
                sdk::InvalidCall("missing tool name".into())
            );
            // Some Mistral-compatible streams put the start of a second
            // call in the first name. Discard the entire reply before any
            // dispatch. The same text is legitimate in arguments or code.
            ensure!(
                !c.name.contains("[TOOL_CALLS]"),
                sdk::InvalidCall("multiple calls merged into one tool name".into())
            );
            let args = if c.args.is_empty() {
                json!({})
            } else {
                serde_json::from_str(&c.args).with_context(|| {
                    sdk::InvalidCall(format!("invalid arguments for {}", c.name))
                })?
            };
            ensure!(
                args.is_object(),
                sdk::InvalidCall("tool arguments must be an object".into())
            );
            let id = if c.id.is_empty() {
                format!("call_{step}_{index}")
            } else {
                c.id
            };
            if let Some(block) = self.blocks.get_mut(&index) {
                block["id"] = json!(id);
            }
            self.reply.calls.push(Call {
                id,
                name: c.name,
                args,
            })
        }
        self.reply.thinking = Thinking::new(self.source, self.blocks);
        Ok(self.reply)
    }
}
#[async_trait::async_trait]
impl Model for HttpModel {
    fn suggested_workers(&self) -> Option<usize> {
        self.endpoint.suggested_workers()
    }
    fn separate_worker_context(&self) -> bool {
        self.endpoint.separate_worker_context()
    }
    fn worker_roster_boundary(&self) -> bool {
        self.endpoint.worker_roster_boundary()
    }
    fn worker_prefill_timeout(&self, batch_size: usize) -> Duration {
        self.endpoint.worker_prefill_timeout(batch_size)
    }
    fn worker_project_prefill_timeout(&self, batch_size: usize) -> Duration {
        self.endpoint.worker_project_prefill_timeout(batch_size)
    }
    async fn complete(&self, r: Request<'_>) -> Result<Reply> {
        let ep = &self.endpoint;
        let path = if ep.api == Api::OpenAi {
            "chat/completions"
        } else {
            "messages"
        };
        let max_tokens = r
            .options
            .max_tokens
            .map_or(ep.max_tokens, |n| n.min(ep.max_tokens));
        // Acquire before serializing large transcripts and hold until the SSE
        // stream ends. Dropping a cancelled request always frees its slot.
        let (_slot, queue) = match &ep.capacity {
            Some((_, slots)) => {
                let start = std::time::Instant::now();
                (Some(slots.acquire().await?), start.elapsed())
            }
            None => (None, Duration::ZERO),
        };
        let mut body = self.body(&r, max_tokens);
        let (mut response, mut trace) = self.send(&r, path, &body, queue).await?;
        // Downgrade each optional hint at most once, and only on an explicit
        // pre-generation rejection. Never change a user's effort setting.
        while matches!(response.status().as_u16(), 400 | 422)
            && (r.options.require_tool || r.options.prefer_direct || r.options.direct_retry)
        {
            let status = response.status();
            let msg = response.text().await?;
            trace.chunk(msg.as_bytes());
            trace.exchange.state = "failed";
            if !retry::downgrade(&mut body, ep.effort.is_none(), &msg) {
                return Err(rejection(status, &msg));
            }
            trace.exchange.state = "retry";
            drop(trace);
            (r.retry)()?;
            (response, trace) = self.send(&r, path, &body, Duration::ZERO).await?;
        }
        if !response.status().is_success() {
            let status = response.status();
            let message = response.text().await?;
            trace.chunk(message.as_bytes());
            trace.exchange.state = "failed";
            return Err(rejection(status, &message));
        }
        let mut result = self.decode(response, &mut trace, max_tokens, &r).await;
        if let Ok(reply) = &mut result {
            reply.request_seq = trace.seq();
        }
        trace.exchange.state = if result.is_ok() {
            "completed"
        } else {
            "failed"
        };
        result
    }
}

impl HttpModel {
    async fn decode(
        &self,
        res: Response,
        trace: &mut trace::Attempt,
        max_tokens: u32,
        r: &Request<'_>,
    ) -> Result<Reply> {
        let ep = &self.endpoint;
        let mut output = Output {
            max_tokens,
            source: self.source(),
            preview: self.preview.clone(),
            ..Default::default()
        };
        let streaming = trace.exchange.stream;
        let started = trace.started;
        let (mut record, metrics) = trace.recorder();
        if streaming {
            let mut stream = res
                .bytes_stream()
                .inspect(|chunk| {
                    if let Ok(data) = chunk {
                        record(data)
                    }
                })
                .eventsource();
            while let Some(event) = stream.next().await {
                let data = event
                    .map_err(|e| Unavailable(format!("provider stream failed: {e}")))?
                    .data;
                if data.trim() == "[DONE]" {
                    output.finished = true;
                    break;
                }
                if data.trim().is_empty() {
                    continue;
                }
                let received = metrics.first_output.is_none().then(|| started.elapsed());
                let result = output.push(ep.api, &serde_json::from_str(&data)?, r, metrics);
                if received.is_some() && output.has_output() {
                    metrics.first_output = received;
                }
                result?;
                if ep.api == Api::Anthropic && output.finished {
                    break;
                }
            }
            if !output.finished {
                return Err(Unavailable("incomplete provider stream".into()).into());
            }
        } else {
            let data = res.bytes().await.map_err(disconnected)?;
            record(&data);
            output.push(ep.api, &serde_json::from_slice(&data)?, r, metrics)?
        }
        output.finish(r.messages.len())
    }
}
