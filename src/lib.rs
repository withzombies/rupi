//! Composable local-first coding agent.
#[cfg(feature = "coding")]
mod agent;
#[cfg(feature = "coding")]
mod context;
#[cfg(feature = "coding")]
pub use context::compact_history;
#[cfg(feature = "cli")]
pub use context::legacy_steering;
pub mod discovery;
pub mod http;
pub mod sdk;
pub mod search;
#[cfg(feature = "coding")]
pub mod tools;
#[cfg(feature = "coding")]
pub use agent::*;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_json::json;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Call {
    pub id: String,
    pub name: String,
    pub args: Value,
}
#[derive(Clone, Default, Debug, Serialize, Deserialize)]
pub struct Reply {
    pub text: String,
    pub calls: Vec<Call>,
    #[serde(skip)]
    pub reasoning: String,
    /// Signed provider content that must return unchanged with tool results.
    #[serde(skip)]
    pub thinking: http::Thinking,
    /// Input tokens reported by the provider, including cache reads and writes.
    #[serde(skip)]
    pub input_tokens: Option<u64>,
    /// Sequence of the recorded HTTP attempt that produced this reply.
    #[serde(skip)]
    pub request_seq: Option<u64>,
    #[serde(skip)]
    pub reasoning_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ToolResult {
    pub id: String,
    pub name: String,
    pub content: String,
    pub error: bool,
}
/// An encoded user attachment. Clones share the payload across transcript copies.
#[derive(Clone)]
pub struct Image {
    media_type: String,
    data: std::sync::Arc<str>,
}
impl Image {
    /// Maximum encoded size of a single image, before base64 conversion.
    pub const MAX_BYTES: usize = 5_000_000;

    /// Supply already encoded PNG, JPEG, GIF or WebP bytes, not raw pixels.
    pub fn new(media_type: &str, bytes: &[u8]) -> anyhow::Result<Self> {
        use base64::{Engine, engine::general_purpose::STANDARD};
        anyhow::ensure!(
            matches!(
                media_type,
                "image/png" | "image/jpeg" | "image/webp" | "image/gif"
            ),
            "unsupported image format"
        );
        anyhow::ensure!(
            !bytes.is_empty() && bytes.len() <= Self::MAX_BYTES,
            "expected 1–5,000,000 encoded bytes"
        );
        Ok(Self {
            media_type: media_type.into(),
            data: STANDARD.encode(bytes).into(),
        })
    }
    pub fn media_type(&self) -> &str {
        &self.media_type
    }
    pub fn base64(&self) -> &str {
        &self.data
    }
}
impl std::fmt::Debug for Image {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Image")
            .field("media_type", &self.media_type)
            .field("encoded_len", &self.data.len())
            .finish()
    }
}
impl Message {
    pub fn user(text: impl Into<String>, images: Vec<Image>) -> Self {
        if images.is_empty() {
            Self::User(text.into())
        } else {
            Self::UserImages {
                text: text.into(),
                images,
            }
        }
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Message {
    UserImages {
        text: String,
        #[serde(skip)]
        images: Vec<Image>,
    },
    User(String),
    Assistant(Reply),
    Results(Vec<ToolResult>),
}
#[cfg(feature = "coding")]
impl ToolResult {
    pub fn moved_to_background(&self) -> bool {
        self.name == "bash"
            && !self.error
            && self.content.starts_with("Moved to background shell #")
    }
    pub fn changed_file(&self) -> bool {
        !self.error
            && matches!(self.name.as_str(), "edit" | "write")
            && self.content != tools::UNCHANGED
    }
}

/// Optional per-step hints for model adapters. They do not mutate the endpoint.
#[derive(Clone, Copy, Debug, Default)]
pub struct StepOptions {
    /// Ask the provider for a tool call. Providers can ignore this option, so
    /// drivers must still validate the response before dispatching it.
    pub require_tool: bool,
    /// Lower the output cap for a short decision. Cannot raise the endpoint cap.
    pub max_tokens: Option<u32>,
    /// Prefer a direct response for this step on a compatible automatic
    /// profile. Never overrides a user's explicit effort setting.
    pub prefer_direct: bool,
    /// The previous attempt produced no usable reply, for example by spending
    /// its output budget on reasoning. Compatible automatic profiles disable
    /// reasoning for this step. Never overrides an explicit effort setting.
    pub direct_retry: bool,
}

/// Progress on arguments still being generated. Partial arguments are never
/// published here. Only a completed, validated call can become a tool event.
#[derive(Clone, Copy, Debug)]
pub struct ToolProgress<'a> {
    pub name: &'a str,
    /// Total argument bytes for this call.
    pub bytes: usize,
    /// Additional bytes since the previous update.
    pub added: usize,
}

/// One model invocation. Send visible text fragments to `delta` and return the full reply.
pub struct Request<'a> {
    pub agent: &'a str,
    /// Reserve and report each additional attempt before sending it.
    /// The caller has already reserved the initial inference.
    pub retry: &'a (dyn Fn() -> anyhow::Result<()> + Send + Sync),
    pub options: StepOptions,
    pub system: &'a str,
    pub messages: &'a [Message],
    pub tools: &'a [Tool],
    pub progress: &'a (dyn Fn(ToolProgress<'_>) + Send + Sync),
    pub thinking: &'a (dyn Fn(&str) + Send + Sync),
    pub delta: &'a (dyn Fn(&str) + Send + Sync),
}
#[async_trait::async_trait]
pub trait Model: Send + Sync {
    /// Suggested worker count for a new agent, excluding the lead. Explicit
    /// worker limits override this hint. HTTP stream limits apply separately.
    fn suggested_workers(&self) -> Option<usize> {
        None
    }
    /// Send project instructions as a separate user message before a worker's
    /// task when the provider caches prompts at message boundaries.
    fn separate_worker_context(&self) -> bool {
        false
    }
    /// Place the initial team roster between shared worker context and the
    /// individual assignment when the chat template merges adjacent users.
    fn worker_roster_boundary(&self) -> bool {
        false
    }
    /// Maximum head start for the first worker in a batch with a shared
    /// project prefix. The other workers start as soon as it streams output.
    /// Leave this at zero for providers without prompt prefix reuse.
    fn worker_prefill_timeout(&self, _batch_size: usize) -> std::time::Duration {
        std::time::Duration::ZERO
    }
    /// A shared project reference can take longer to cache than batch instructions alone.
    fn worker_project_prefill_timeout(&self, batch_size: usize) -> std::time::Duration {
        self.worker_prefill_timeout(batch_size)
    }
    async fn complete(&self, request: Request<'_>) -> anyhow::Result<Reply>;
}
#[derive(Clone, Debug)]
pub struct Tool {
    pub name: String,
    pub description: String,
    pub schema: Value,
}
impl Tool {
    pub fn new(name: &str, description: &str, properties: Value, required: &[&str]) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            schema: json!({"type":"object","properties":properties,"required":required}),
        }
    }
}
/// Origin of a live board event. Saved conversations retain the original post format.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PostKind {
    Update,
    FirstEdit,
    Report,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Post {
    pub from: String,
    pub to: Option<String>,
    pub message: String,
}
fn worker_name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '-' | '_')
}

impl Post {
    /// Board filter for a participant or a standalone @mention. This does
    /// not affect delivery, which follows the explicit recipient.
    pub fn involves(&self, name: &str) -> bool {
        !name.is_empty()
            && (self.from == name
                || self.to.as_deref() == Some(name)
                || self.message.match_indices('@').any(|(at, _)| {
                    !self.message[..at].ends_with(worker_name_char)
                        && self.message[at + 1..]
                            .strip_prefix(name)
                            .is_some_and(|tail| !tail.starts_with(worker_name_char))
                }))
    }

    /// Sender and recipient for a transcript, including broadcasts.
    pub fn heading(&self) -> String {
        format!("{} → {}", self.from, self.to.as_deref().unwrap_or("all"))
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Todo {
    pub step: String,
    pub status: Status,
}
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Pending,
    InProgress,
    Completed,
}
/// Only a finish call accepted at the end of a turn can set this status.
#[cfg(feature = "coding")]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Completion {
    Complete,
    UserLimit,
    Blocked,
}

/// The accepted disposition of a valid goal or persistent finish call.
#[cfg(feature = "coding")]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FinishDecision {
    Continue,
    Stop(Completion),
}

#[derive(Default, Clone)]
pub struct Session {
    #[cfg(feature = "coding")]
    pub completion: Option<Completion>,
    #[cfg(feature = "coding")]
    pub objective: Option<(Mode, String)>,
    /// The objective's checklist while another mode is active.
    #[cfg(feature = "coding")]
    pub paused_todos: Option<Vec<Todo>>,
    /// Running jobs belong to the live conversation and its clones.
    /// Saved transcripts never restart processes.
    #[cfg(feature = "coding")]
    pub jobs: tools::ShellJobs,
    /// Live file versions are scoped to the lead, never serialized.
    #[cfg(feature = "coding")]
    pub observations: tools::Observations,
    #[cfg(feature = "coding")]
    pub files: tools::FileHistory,
    pub last_documents: String,
    pub messages: Vec<Message>,
    pub posts: Vec<Post>,
    pub todos: Vec<Todo>,
}
pub enum Event<'a> {
    #[cfg(feature = "coding")]
    Swarm(SwarmInput),
    #[cfg(feature = "coding")]
    Shell(tools::ShellControl),
    Plan(&'a [Todo]),
    Thinking(&'a str),
    Usage {
        tokens: Option<u64>,
        bytes: usize,
    },
    /// Issued before the corresponding tool result. A valid proposal can
    /// still be superseded by user input or additional work.
    #[cfg(feature = "coding")]
    FinishDecision {
        call_id: &'a str,
        decision: FinishDecision,
    },
    Result(&'a ToolResult),
    /// A nonempty answer fragment, or the full text for a model that
    /// returns a reply without streaming any text.
    Delta(&'a str),
    Preparing(ToolProgress<'a>),
    Tool(&'a Call),
    Post(&'a Post),
    Start(&'a str),
    /// A worker could not finish its assignment. A recoverable tool error
    /// alone never produces this event. Done still closes the assignment.
    WorkerFailed(&'a str),
    /// The user cancelled a single assignment. Done still closes its lifecycle.
    WorkerCancelled(&'a str),
    Done,
    /// Persistent mode is checking a completed response before deciding
    /// whether to follow up. Review calls cannot dispatch coding tools.
    Review,
    Next(&'a str),
    Stop(&'a str),
    Error(&'a str),
}
/// Boundaries of an authorized foreground Bash call. A cancellation or
/// launch failure can leave a Before without a corresponding After.
#[cfg(feature = "coding")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShellPhase {
    Before,
    After,
}

/// Process transitions that do not contain model or tool content.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunPhase {
    /// Includes time spent waiting for a model slot or an endpoint retry.
    ModelRequest,
    #[cfg(feature = "coding")]
    WaitingForApproval,
    #[cfg(feature = "coding")]
    WaitingForAnswer,
    #[cfg(feature = "coding")]
    WaitingForWorkers,
    /// A swarm member is parked until a post arrives or the wait expires.
    #[cfg(feature = "coding")]
    WaitingForBoard(std::time::Duration),
    /// The persistent lead is deciding how to use the idle workers again.
    #[cfg(feature = "coding")]
    PlanningAssignments,
    /// A persistent lead is parked. Input can wake it before the deadline.
    #[cfg(feature = "coding")]
    Resting(std::time::Duration),
    /// Ordinary delegation reports included in the lead's next step.
    #[cfg(feature = "coding")]
    WorkerReports(usize),
}

#[async_trait::async_trait]
pub trait Observer: Send + Sync {
    /// Admit one inference attempt, including retries, before reporting it.
    fn reserve_request(&self) -> anyhow::Result<()> {
        Ok(())
    }
    /// A validated, complete response. This includes provider reasoning, which
    /// is deliberately excluded from generic transcript serialization.
    fn inferred(&self, _who: &str, _reply: &Reply) {}
    fn phase(&self, _agent: &str, _phase: RunPhase) {}
    /// Called once per coding turn, before the first model request.
    #[cfg(feature = "coding")]
    fn lead_input(&self, _input: LeadInput) {}
    /// A correction has been admitted, before the next inference starts.
    #[cfg(feature = "coding")]
    fn admitted(&self, _text: &str) {}
    /// Observe the workspace before launch and after process exit, without
    /// changing the command, its output, or its exit status.
    #[cfg(feature = "coding")]
    async fn shell_boundary(&self, _agent: &str, _call: &Call, _phase: ShellPhase) {}

    /// Typed delivery for live viewers. Existing observers receive one ordinary post.
    fn board_post(&self, agent: &str, post: &Post, _kind: PostKind) {
        self.event(agent, Event::Post(post));
    }

    fn event(&self, _agent: &str, _event: Event<'_>) {}
    /// Opt into explicit links between failed edits and corrected retries.
    /// Observers that track unresolved tool calls can match these by call ID.
    #[cfg(feature = "coding")]
    fn tracks_edit_retries(&self) -> bool {
        false
    }
    fn can_ask(&self) -> bool {
        false
    }
    async fn ask(&self, _agent: &str, _question: &str, _options: &[String]) -> Option<String> {
        None
    }
    /// Queued interfaces can start the timeout when the question reaches
    /// the front. Existing observers can keep implementing only `ask`.
    #[cfg(feature = "coding")]
    async fn ask_with_recommendation(
        &self,
        agent: &str,
        question: &str,
        options: &[String],
        recommendation: Option<Recommendation>,
    ) -> Option<String> {
        let answer = self.ask(agent, question, options);
        if let Some(rec) = recommendation
            && let Some(wait) = rec.timeout
        {
            return tokio::time::timeout(wait, answer)
                .await
                .unwrap_or_else(|_| options.get(rec.index).map(|s| rec.automatic_answer(s)));
        }
        answer.await
    }
    #[cfg(feature = "coding")]
    async fn approve_preview(&self, agent: &str, call: &Call, _preview: &tools::Preview) -> bool {
        self.approve(agent, call).await
    }
    async fn approve(&self, _agent: &str, _call: &Call) -> bool {
        false
    }
}
impl Observer for () {}
pub(crate) const MAX: usize = 50 * 1024;
#[cfg(feature = "coding")]
pub(crate) fn clip(mut s: String) -> String {
    if s.len() > MAX {
        s.truncate(s.floor_char_boundary(MAX));
        s.push_str("\n[truncated at 50 KiB]")
    }
    s
}
#[cfg(feature = "coding")]
mod sandbox;
