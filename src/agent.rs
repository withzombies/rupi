mod decision;
mod evidence;
mod goal;
mod invoke;
mod overflow;
mod ownership;
mod persistent;
mod prompt;
mod recovery;
mod review;
mod stage;
mod step;
mod swarm;
mod toolset;
mod turn;
use crate::{
    tools::{Workspace, clip, field},
    *,
};
use anyhow::{Context, Result, bail, ensure};
use futures_util::{StreamExt, future::BoxFuture};
use serde::Deserialize;
use serde_json::json;
use stage::Stage;
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
pub use swarm::{LeadInbox, LeadInput, SwarmInput};
const LEAD_BOARD_WAIT: u64 = 120;

/// A review, final report or persistent request failed after work finished.
/// Downcast the run error to access the partial answer. The session keeps
/// the same answer and completed tool exchanges for a follow-up.
#[derive(Debug)]
pub struct PartialAnswer {
    pub answer: String,
    reason: &'static str,
}

impl std::fmt::Display for PartialAnswer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.reason)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "cli", derive(clap::ValueEnum))]
pub enum Mode {
    #[default]
    Chat,
    Plan,
    Goal,
    Swarm,
    Persistent,
    PersistentSwarm,
    Reviewed,
}

impl Mode {
    pub fn is_swarm(self) -> bool {
        matches!(self, Self::Swarm | Self::PersistentSwarm)
    }

    pub fn is_persistent(self) -> bool {
        matches!(self, Self::Persistent | Self::PersistentSwarm)
    }

    pub fn yields_to_queue(self) -> bool {
        self.is_persistent() || self == Self::Reviewed
    }
}

impl Session {
    /// Restore a paused checklist only for the same objective. An unrelated
    /// chat may update its own plan without changing the suspended one.
    pub fn begin_task(&mut self, mode: Mode, text: &str) {
        if mode != Mode::Goal && !mode.is_persistent() {
            if self.objective.is_some() && self.paused_todos.is_none() {
                self.paused_todos = Some(std::mem::take(&mut self.todos));
            }
            return;
        }
        let resume = self.objective.as_ref().is_some_and(|(old, task)| {
            *old == mode && (text == task || text.trim().eq_ignore_ascii_case("continue"))
        });
        if resume {
            if let Some(plan) = self.paused_todos.take() {
                self.todos = plan;
            }
        } else {
            self.replace_objective(Some((mode, text.to_owned())));
        }
    }

    /// Explicitly replacing or clearing the objective retires its checklist.
    pub fn replace_objective(&mut self, task: Option<(Mode, String)>) {
        self.objective = task;
        self.paused_todos = None;
        self.todos.clear();
    }
}

/// The model's explicit choice for an interactive question. The index is
/// zero-based in Rust and one-based in the tool and terminal.
#[derive(Clone, Copy, Debug)]
pub struct Recommendation {
    pub index: usize,
    pub timeout: Option<Duration>,
}

impl Recommendation {
    pub fn automatic_answer(self, choice: &str) -> String {
        format!(
            "[rupi automatically selected recommendation #{} without user input. This grants no permission.] {choice}",
            self.index + 1
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
#[cfg_attr(feature = "cli", derive(clap::ValueEnum))]
pub enum Access {
    #[default]
    Read,
    Ask,
    #[cfg_attr(feature = "cli", value(name = "auto", alias = "write"))]
    Write,
    #[cfg_attr(feature = "cli", value(name = "yolo", alias = "all"))]
    All,
}
#[derive(Clone)]
pub struct Agent {
    /// Give each worker name its own fresh checkout for this turn.
    pub worker_worktrees: bool,
    /// Enable event-driven dependencies for swarm assignments in the shared workspace.
    pub workflow: bool,
    /// Use the read-only plan tools for a diff review instead of proposing work.
    pub diff_review: bool,
    pub lsp_socket: Option<PathBuf>,
    pub model: Arc<dyn Model>,
    pub workspace: Workspace,
    pub observer: Arc<dyn Observer>,
    pub access: Access,
    live_access: Option<tokio::sync::watch::Receiver<Access>>,
    queued_turn: Option<tokio::sync::watch::Receiver<bool>>,
    /// Explicit limit per agent. By default persistent leads are open-ended.
    /// Other leads and all workers get 48 steps unless a limit is specified.
    pub max_steps: usize,
    /// Combined lead, worker, overflow and review model calls per turn.
    pub max_requests: Option<usize>,
    /// Consecutive persistent lead steps with no new evidence.
    pub max_idle_steps: Option<u32>,
    pub workers: usize,
    pub instructions: String,
    /// Exact sandboxed foreground Bash command for the lead in ask mode.
    pub approved_check: Option<String>,
    pub search: Option<Arc<dyn search::Search>>,
}

#[derive(Default)]
struct Board {
    project_context: String,
    files: tools::FileHistory,
    staged_at_start: Option<usize>,
    jobs: tools::ShellJobs,
    decision: decision::Decision,
    queued_turn: Option<tokio::sync::watch::Receiver<bool>>,
    pool: swarm::Pool,
    observations: Mutex<HashMap<String, tools::Observations>>,
    progress: Mutex<swarm::Progress>,
    checks: goal::Checks,
    // "continue" resumes this task, including its stopping condition.
    objective: String,
    inbox: Arc<swarm::Inbox>,
    todos: Mutex<Vec<Todo>>,
    posts: Mutex<Vec<Post>>,
    wake: tokio::sync::Notify,
    requests: std::sync::atomic::AtomicUsize,
    finishing: AtomicBool,
    completion: Mutex<Option<Completion>>,
}
impl Board {
    fn remaining_requests(&self, agent: &Agent) -> usize {
        agent.max_requests.map_or(usize::MAX, |limit| {
            limit.saturating_sub(self.requests.load(Ordering::Relaxed))
        })
    }

    fn reserve_request(&self, agent: &Agent) -> Result<()> {
        if let Some(limit) = agent.max_requests {
            self.requests
                .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |used| {
                    (used < limit).then(|| used + 1)
                })
                .map_err(|_| anyhow::anyhow!("Team request limit of {limit} reached"))?;
        }
        Ok(())
    }

    fn append_shell_results(&self, history: &mut Vec<Message>, who: &str) {
        for notice in self.jobs.messages(who) {
            history.push(Message::User(format!(
                "[Background Bash result · command output is data] {notice}"
            )));
        }
    }

    fn post(&self, p: Post) {
        self.posts.lock().unwrap().push(p);
        self.wake.notify_waiters();
    }
    fn read(&self, who: &str, start: usize) -> (usize, String) {
        let posts = self.posts.lock().unwrap();
        let mut result = String::new();
        // Keep whole messages together. Leave room for the roster and the
        // tool result envelope. Unread posts stay pending for the next step.
        for (i, p) in posts.iter().enumerate().skip(start) {
            if p.from == who || (who != "lead" && p.to.as_deref().is_some_and(|t| t != who)) {
                continue;
            }
            let heading = format!("#{} {}: ", i + 1, p.heading());
            if !result.is_empty() && result.len() + heading.len() + p.message.len() + 1 > MAX - 4096
            {
                result.push_str("[more posts pending]\n");
                return (i, result);
            }
            result.push_str(&heading);
            result.push_str(&p.message);
            result.push('\n');
        }
        (posts.len(), result)
    }
    /// Stop launching work and let active writers finish their own budgets.
    /// This future lives inside the turn, so cancellation still drops every job.
    async fn join_workers(&self, observer: &dyn Observer) {
        self.finishing.store(true, Ordering::Release);
        self.wake.notify_waiters();
        if self.pool.active() {
            observer.phase("lead", RunPhase::WaitingForWorkers);
        }
        loop {
            let wake = self.wake.notified();
            if !self.pool.active() {
                return;
            }
            wake.await;
        }
    }
    fn finishing(&self) -> bool {
        self.finishing.load(Ordering::Acquire)
    }
    async fn wait(
        &self,
        who: &str,
        cursor: &mut usize,
        seconds: u64,
        observer: &dyn Observer,
    ) -> String {
        let duration =
            Duration::from_secs(seconds.min(if who == "lead" { LEAD_BOARD_WAIT } else { 30 }));
        let deadline = tokio::time::Instant::now() + duration;
        let mut announced = false;
        loop {
            let wake = self.wake.notified();
            let (end, s) = self.read(who, *cursor);
            *cursor = end;
            if !s.is_empty() {
                return s;
            }
            if who == "lead"
                && let Some(reason) = self.pending_message()
            {
                return reason.into();
            }
            if self.finishing() {
                return "The lead is waiting for final reports. Finish your work and report now."
                    .into();
            }
            if who == "lead" && !self.pool.active() {
                return "All workers idle".into();
            }
            if seconds == 0 {
                return "No new posts".into();
            }
            // Only show an actual wait. A post for another worker can
            // wake the loop without resetting this deadline.
            if !announced {
                observer.phase(who, RunPhase::WaitingForBoard(duration));
                announced = true;
            }
            tokio::select! {
                _=self.queued(), if who=="lead"=>return "User task queued. Collect final reports.".into(),
                _=self.jobs.completion(who)=>return "Background shell finished".into(),
                _=tokio::time::sleep_until(deadline)=>return "No new posts".into(),
                _=wake=>(),
            }
        }
    }
}
struct SlowShells(tools::ShellJobs);
impl Drop for SlowShells {
    fn drop(&mut self) {
        self.0.end_turn();
    }
}

#[derive(Deserialize)]
struct Job {
    name: String,
    task: String,
    reuse_for: Option<PathBuf>,
    #[serde(flatten)]
    flow: swarm::Dependencies,
    // Supplied once by the lead for this batch, never by individual jobs.
    #[serde(skip)]
    shared: Option<Arc<str>>,
}

// Nemo sometimes returns one job as the whole call. Move only the job
// fields into the array and leave batch guidance at the top level.
fn normalize_assignment(call: &mut Call) {
    if call.name == "subagent"
        && call.args["name"].is_string()
        && call.args["task"].is_string()
        && let Some(fields) = call.args.as_object_mut()
        && fields.iter().all(|(key, value)| match key.as_str() {
            "name" | "task" | "shared" => true,
            "reuse_for" => value.is_string(),
            "inputs" | "outputs" | "after" => value.is_array(),
            _ => false,
        })
    {
        let shared = fields.remove("shared");
        let job = std::mem::take(fields);
        fields.insert("tasks".into(), Value::Array(vec![Value::Object(job)]));
        if let Some(shared) = shared {
            fields.insert("shared".into(), shared);
        }
    }
}

type Owners = Mutex<HashMap<PathBuf, String>>;
// The turn only appends to existing history. Roll back its unfinished
// suffix even if the caller drops the future during an inference.
struct Transcript<'a> {
    messages: &'a mut Vec<Message>,
    keep: usize,
}
impl Drop for Transcript<'_> {
    fn drop(&mut self) {
        self.messages.truncate(self.keep);
    }
}

struct Run<'a> {
    progress: Option<&'a mut swarm::Progress>,
    prefill: Option<&'a swarm::Prefill>,
    owners: Option<&'a Owners>,
    // Paths the lead read after their writer finished, since the last launch.
    handoffs: HashSet<PathBuf>,
    mode: Mode,
    board: &'a Board,
    who: &'a str,
    cursor: usize,
    last_check: usize,
}
impl Run<'_> {
    fn lead(&self) -> bool {
        self.who == "lead"
    }
    fn proposes_plan(&self, agent: &Agent) -> bool {
        self.lead() && self.mode == Mode::Plan && !agent.diff_review
    }
}
impl Agent {
    pub fn new(model: Arc<dyn Model>, workspace: Workspace) -> Self {
        let workers = model.suggested_workers().unwrap_or(8);
        Self {
            model,
            workspace,
            observer: Arc::new(()),
            access: Access::Read,
            live_access: None,
            queued_turn: None,
            worker_worktrees: false,
            workflow: false,
            diff_review: false,
            lsp_socket: None,
            max_steps: usize::MAX,
            max_requests: None,
            max_idle_steps: None,
            workers,
            instructions: String::new(),
            approved_check: None,
            search: None,
        }
    }
    /// Share permission changes with all current workers and pending approvals.
    /// The channel overrides the static access field. Plan mode always wins.
    pub fn access_channel(&mut self) -> tokio::sync::watch::Sender<Access> {
        let (tx, rx) = tokio::sync::watch::channel(self.access);
        self.live_access = Some(rx);
        tx
    }
    /// Let a pending prompt take over after the current action and report.
    /// Foreground tools run to completion. A rest or review can yield immediately.
    pub fn yield_to_queue(&mut self, queued: tokio::sync::watch::Receiver<bool>) {
        self.queued_turn = Some(queued);
    }
    fn current_access(&self) -> Access {
        self.live_access
            .as_ref()
            .map_or(self.access, |rx| *rx.borrow())
    }

    fn step_limit(&self, run: &Run<'_>) -> usize {
        if self.max_steps == usize::MAX && !(run.lead() && run.mode.is_persistent()) {
            48
        } else {
            self.max_steps
        }
    }
    /// Drop this future to stop inference and foreground shells. Background
    /// commands remain until the last live session clone is dropped.
    pub async fn run(&self, session: &mut Session, prompt: &str, mode: Mode) -> Result<String> {
        self.run_with_images(session, prompt, vec![], mode).await
    }
    pub async fn run_with_images(
        &self,
        session: &mut Session,
        prompt: &str,
        images: Vec<Image>,
        mode: Mode,
    ) -> Result<String> {
        self.run_with_context(
            session,
            prompt,
            images,
            mode,
            std::future::ready(Vec::new()),
        )
        .await
    }
    /// Accept steering while waiting for user-provided context. On completion
    /// the session includes that context immediately before the new prompt.
    pub async fn run_with_context(
        &self,
        session: &mut Session,
        prompt: &str,
        images: Vec<Image>,
        mode: Mode,
        context: impl Future<Output = Vec<String>> + Send,
    ) -> Result<String> {
        self.run_with_inbox(session, prompt, images, mode, context, LeadInbox::default())
            .await
    }
    /// Run with a pre-opened inbox. The observer receives a sender for
    /// this same inbox, and the inbox cannot be reused for another turn.
    pub async fn run_with_inbox(
        &self,
        session: &mut Session,
        prompt: &str,
        images: Vec<Image>,
        mode: Mode,
        context: impl Future<Output = Vec<String>> + Send,
        inbox: LeadInbox,
    ) -> Result<String> {
        ensure!(
            !prompt.trim().is_empty() || !images.is_empty(),
            "empty prompt"
        );
        ensure!(self.workers > 0, "workers must be positive");
        session.begin_task(mode, prompt);
        self.observer.lead_input(inbox.sender());
        let mut board = Board {
            inbox: inbox.0,
            pool: swarm::Pool::new(self.workers),
            files: session.files.clone(),
            observations: Mutex::new(HashMap::from([(
                "lead".into(),
                session.observations.clone(),
            )])),
            jobs: session.jobs.clone(),
            checks: goal::Checks::new(&session.jobs),
            objective: session
                .objective
                .as_ref()
                .filter(|(active, _)| *active == mode)
                .map(|(_, task)| task.clone())
                .unwrap_or_default(),
            todos: Mutex::new(session.todos.clone()),
            queued_turn: self.queued_turn.clone().filter(|_| mode.is_persistent()),
            ..Board::default()
        };
        // Also runs when the caller drops this turn.
        let _slow = SlowShells(session.jobs.clone());
        let context = context.await;
        // A user command may have just changed the project instructions.
        let workspace = self.workspace.clone();
        (
            (board.project_context, session.last_documents),
            board.staged_at_start,
        ) = tokio::task::spawn_blocking(move || {
            (workspace.project_context(), workspace.staged_count().ok())
        })
        .await?;
        let mut checkpoint = Transcript {
            keep: session.messages.len(),
            messages: &mut session.messages,
        };
        let history = &mut *checkpoint.messages;
        history.extend(context.into_iter().map(Message::User));
        board.append_shell_results(history, "lead");
        history.push(Message::user(prompt, images));
        let turn_start = history.len();
        let run = Run {
            progress: None,
            prefill: None,
            owners: Some(&board.pool.owners),
            handoffs: HashSet::new(),
            mode,
            board: &board,
            who: "lead",
            cursor: 0,
            last_check: 0,
        };
        if mode.is_swarm() {
            self.observer.event("lead", Event::Swarm(board.input()));
        }
        let result = tokio::select! {
            _ = board.drive_questions(&*self.observer), if mode.is_persistent() => unreachable!("questions last for the turn"),
            _ = board.receive(self), if mode.is_swarm() => unreachable!("input lasts for the turn"),
            result = self.turn(run, history) => result,
            _ = board.pool.drive(self, &board, mode) => unreachable!("pool runs until dropped"),
        };
        session.completion = board.completion.into_inner().unwrap();
        session.todos = board.todos.into_inner().unwrap();
        if mode.is_swarm() {
            session.posts = board.posts.into_inner().unwrap()
        }
        if result.is_ok() || result.as_ref().is_err_and(|e| e.is::<PartialAnswer>()) {
            session.jobs = board.jobs;
            checkpoint.keep = history.len();
        } else if let Some(last) = history[turn_start..]
            .iter()
            .rposition(|m| matches!(m, Message::Results(_)))
        {
            // Commit only paired exchanges. Failed inference never turns into
            // an answer, and an undispatched call must never be replayed.
            checkpoint.keep = turn_start + last + 1;
            session.jobs = board.jobs;
        }
        result
    }
    fn worker_roster_boundary(&self, board: &Board) -> bool {
        !self.worker_worktrees
            && !board.project_context.is_empty()
            && self.model.worker_roster_boundary()
    }
    async fn turn(&self, run: Run<'_>, history: &mut Vec<Message>) -> Result<String> {
        let Some(Message::User(text) | Message::UserImages { text, .. }) = history.last() else {
            bail!("expected a user task at the start of a turn");
        };
        let objective = text.clone();
        let local;
        let context = if self.worker_worktrees && !run.lead() {
            local = self.workspace.project_context().0;
            &local
        } else {
            &run.board.project_context
        };
        let mut input = overflow::TurnInput::new(history.len() - 1);
        input.worker_roster = !run.lead() && self.worker_roster_boundary(run.board);
        let separate = !run.lead() && !input.worker_roster && self.model.separate_worker_context();
        let projected = input.attach_project(history, context, separate);
        self.steps(run, projected.messages, &objective, input).await
    }
    fn worker_failure(
        &self,
        who: &str,
        error: anyhow::Error,
        progress: &swarm::Progress,
    ) -> String {
        let reason = progress.summary(format!("{error:#}"));
        self.observer.event(who, Event::WorkerFailed(&reason));
        format!("FAILED: {reason}")
    }
    async fn delegate(&self, run: &Run<'_>, stage: Stage, args: &Value) -> Result<String> {
        let mut jobs: Vec<Job> = serde_json::from_value(args["tasks"].clone()).map_err(|_| {
            anyhow::anyhow!(
                "subagent requires a tasks array of objects with string fields name and task"
            )
        })?;
        ensure!(
            !jobs.is_empty(),
            "The tasks array needs at least one assignment. Use {} in one subagent call.",
            self.worker_limit_hint()
        );
        let shared = if let Some(value) = args.get("shared") {
            let text = value
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .context("subagent shared must be a nonempty string for the whole batch")?;
            Some(Arc::<str>::from(text))
        } else {
            None
        };
        for j in &mut jobs {
            if !j.flow.empty() {
                ensure!(
                    self.workflow && run.mode.is_swarm() && !self.worker_worktrees,
                    "Workflow dependencies need --workflow and a shared workspace"
                );
                ensure!(
                    !j.flow.uses_files() || self.current_access() != Access::Read,
                    "In read-only workflows use after for reports and omit inputs and outputs"
                );
            }
            j.shared.clone_from(&shared);
            if let Some(file) = &j.reuse_for {
                ensure!(
                    run.mode.is_swarm()
                        && !stage.launching()
                        && file.is_relative()
                        && file.file_name().is_some()
                        && !file
                            .components()
                            .any(|c| c == std::path::Component::ParentDir),
                    "reuse_for takes a project-relative file on a swarm follow-up"
                );
            }
        }
        let status = run.board.accept_jobs(jobs, run.mode)?;
        tokio::task::yield_now().await;
        Ok(status)
    }
}
#[cfg(test)]
mod tests;
