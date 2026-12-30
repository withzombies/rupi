mod overflow;
mod ownership;
mod prompt;
mod review;
mod swarm;
use crate::{
    tools::{Workspace, clip, field},
    *,
};
use anyhow::{Context, Result, bail, ensure};
use futures_util::{StreamExt, future::BoxFuture, stream};
use serde::Deserialize;
use serde_json::json;
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
pub use swarm::{LeadInput, SwarmInput};
const LAUNCH: &str = "[rupi] Inspection is over. The subagent tool is available now. Call it once with short, independent named tasks.";

/// A persistent review or final swarm report failed after work finished.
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
pub enum Mode {
    #[default]
    Chat,
    Plan,
    Goal,
    Swarm,
    Persistent,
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
pub struct Agent {
    pub model: Arc<dyn Model>,
    pub workspace: Workspace,
    pub observer: Arc<dyn Observer>,
    pub access: Access,
    live_access: Option<tokio::sync::watch::Receiver<Access>>,
    queued_turn: Option<tokio::sync::watch::Receiver<bool>>,
    pub max_steps: usize,
    pub workers: usize,
    pub instructions: String,
    pub search: Option<Arc<dyn search::Search>>,
}

#[derive(Default)]
struct Board {
    project_context: String,
    jobs: tools::ShellJobs,
    pool: swarm::Pool,
    progress: Mutex<swarm::Progress>,
    inbox: Arc<swarm::Inbox>,
    todos: Mutex<Vec<Todo>>,
    posts: Mutex<Vec<Post>>,
    wake: tokio::sync::Notify,
    finishing: AtomicBool,
}
impl Board {
    fn append_shell_results(&self, history: &mut Vec<Message>) {
        for notice in self.jobs.messages() {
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
            let heading = format!(
                "#{} {} → {}: ",
                i + 1,
                p.from,
                p.to.as_deref().unwrap_or("all")
            );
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
    async fn join_workers(&self) {
        self.finishing.store(true, Ordering::Release);
        self.wake.notify_waiters();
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
    async fn wait(&self, who: &str, cursor: &mut usize, seconds: u64) -> String {
        let deadline = tokio::time::Instant::now()
            + Duration::from_secs(seconds.min(if who == "lead" { 120 } else { 30 }));
        loop {
            let wake = self.wake.notified();
            let (end, s) = self.read(who, *cursor);
            *cursor = end;
            if !s.is_empty() {
                return s;
            }
            if who == "lead" && self.has_messages() {
                return "New user message".into();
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
            tokio::select! {
                _=self.jobs.completion(), if who=="lead"=>return "Background shell finished".into(),
                _=tokio::time::sleep_until(deadline)=>return "No new posts".into(),
                _=wake=>(),
            }
        }
    }
}
#[derive(Deserialize)]
struct Job {
    name: String,
    task: String,
}

// Nemo sometimes returns a single array item as the whole call. Keep one
// advertised schema and apply all the usual batch checks, including minimum
// team size. Don't infer intent if there are any additional fields.
fn normalize_assignment(call: &mut Call) {
    if call.name == "subagent"
        && call.args.as_object().is_some_and(|obj| obj.len() == 2)
        && call.args["name"].is_string()
        && call.args["task"].is_string()
    {
        let job = call.args.take();
        call.args = json!({"tasks": [job]});
    }
}

type Owners = Mutex<HashMap<PathBuf, String>>;
struct Run<'a> {
    progress: Option<&'a mut swarm::Progress>,
    owners: Option<&'a Owners>,
    // Paths the lead read after their writer finished, since the last launch.
    handoffs: HashSet<PathBuf>,
    mode: Mode,
    board: &'a Board,
    who: &'a str,
    roster: &'a [String],
    cursor: usize,
    last_check: usize,
}
impl Run<'_> {
    fn lead(&self) -> bool {
        self.who == "lead"
    }
    fn tools(&self, access: Access, workspace: &Workspace) -> Vec<Tool> {
        let mut ts = tools::definitions_for(
            self.mode != Mode::Plan && access != Access::Read,
            workspace.bash_limits(),
        );
        if self.board.jobs.logging() {
            ts.push(Tool::new("shell_log","Read 8 KiB from a retained command log. Use query for literal search, offset for a zero-based byte position. Omit id to list logs.",json!({"id":{"type":"string"},"query":{"type":"string"},"offset":{"type":"integer","minimum":0}}),&[]));
        }
        if workspace.git_root() {
            ts.push(Tool::new(
                "git_status",
                "Local changes. INDEX means staged and WT means working tree. Excludes submodules.",
                json!({}),
                &[],
            ));
            ts.push(Tool::new(
                "git_diff",
                "Inspect local tracked changes. Set staged=true for the index against HEAD.",
                json!({"staged":{"type":"boolean"}}),
                &[],
            ));
        }
        if access == Access::Write {
            ts.retain(|t| t.name != "bash");
        }
        let string = json!({"type":"string"});
        if self.lead() {
            if let Some(bash) = ts.iter_mut().find(|t| t.name == "bash") {
                bash.schema["properties"]["background"] = json!({"type":"boolean","description":"Return a job ID immediately and notify the lead when done. Do not use a trailing &."});
            }
            if !self.board.jobs.is_empty() {
                ts.push(Tool::new("shell_status","List background jobs or inspect one by ID, including recent output. Optionally wait up to 120 seconds for that job.",
                    json!({"id":string,"wait":{"type":"integer","minimum":0,"maximum":120}}),&[]));
            }
            let task = json!({
                "type":"object","properties":{"name":string,"task":string},
                "required":["name","task"]
            });
            let description = if self.mode == Mode::Swarm {
                "Start named workers in the background. Returns immediately. Reuse an idle name for follow-up work with its context. Reports arrive on the board."
            } else {
                "Run named workers concurrently. Assign independent tasks and separate files. Returns all reports."
            };
            ts.push(Tool::new(
                "subagent",
                description,
                json!({"tasks":{"type":"array","minItems":1,"items":task}}),
                &["tasks"],
            ));
            ts.push(Tool::new(
                "update_plan","Track multi-step work. Send the full ordered list with at most one step in progress.",
                json!({"plan":{"type":"array","items":{
                    "type":"object","properties":{"step":string,"status":{"type":"string","enum":["pending","in_progress","completed"]}},
                    "required":["step","status"]
                }}}),&["plan"]
            ));
            if self.mode == Mode::Goal {
                ts.push(Tool::new(
                    "finish_goal",
                    "Call alone when verified or blocked. Give a summary and concrete evidence or blocker.",
                    json!({
                        "status":{"type":"string","enum":["complete","blocked"]},
                        "summary":string,"evidence":string
                    }),
                    &["status","summary","evidence"],
                ));
            }
        }
        if self.mode == Mode::Swarm {
            ts.push(Tool::new(
                "post",
                "Post to the swarm. Omit to for broadcast, or specify a member name.",
                json!({"to":string,"message":string}),
                &["message"],
            ));
            ts.push(Tool::new(
                "board",
                if self.lead() {
                    "Read worker activity and new posts. Use wait=120 to yield until the next update (up to 120 seconds)."
                } else {
                    "Read new posts, recent direct messages and team activity. Optionally wait up to 30 seconds for a dependency."
                },
                json!({"wait":{"type":"number"}}),
                &[],
            ));
        }
        ts
    }
}
impl Agent {
    pub fn new(model: Arc<dyn Model>, workspace: Workspace) -> Self {
        Self {
            model,
            workspace,
            observer: Arc::new(()),
            access: Access::Read,
            live_access: None,
            queued_turn: None,
            max_steps: 48,
            workers: 8,
            instructions: String::new(),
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
    /// Let a host with a pending prompt take over at the next completed
    /// answer. Only persistent review yields. Work and tools run to completion.
    pub fn yield_to_queue(&mut self, queued: tokio::sync::watch::Receiver<bool>) {
        self.queued_turn = Some(queued);
    }
    fn current_access(&self) -> Access {
        self.live_access
            .as_ref()
            .map_or(self.access, |rx| *rx.borrow())
    }
    async fn authorize(
        &self,
        run: &Run<'_>,
        call: &Call,
        files: &Workspace,
    ) -> Result<Option<tools::Preview>> {
        ensure!(run.mode != Mode::Plan, "plan is read only");
        let mut changes = self.live_access.clone();
        loop {
            let access = changes
                .as_mut()
                .map_or_else(|| self.current_access(), |rx| *rx.borrow_and_update());
            match access {
                Access::All => return Ok(None),
                Access::Write if call.name != "bash" => return Ok(None),
                Access::Ask => {
                    let preview = files.preview(&call.name, &call.args)?;
                    let decision = self.observer.approve_preview(run.who, call, &preview);
                    let approved = if let Some(rx) = &mut changes {
                        tokio::select! {
                            biased;
                            changed=rx.changed()=>{if changed.is_err(){changes=None}continue},
                            answer=decision=>answer,
                        }
                    } else {
                        decision.await
                    };
                    ensure!(approved, "permission denied for {}", call.name);
                    return Ok(Some(preview));
                }
                _ => bail!("permission denied for {}", call.name),
            }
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
        ensure!(
            !prompt.trim().is_empty() || !images.is_empty(),
            "empty prompt"
        );
        ensure!(self.workers > 0, "workers must be positive");
        let mut board = Board {
            jobs: session.jobs.clone(),
            todos: Mutex::new(session.todos.clone()),
            ..Board::default()
        };
        self.observer.lead_input(board.lead_input());
        let context = context.await;
        // A user command may have just changed the project instructions.
        let workspace = self.workspace.clone();
        (board.project_context, session.last_documents) =
            tokio::task::spawn_blocking(move || workspace.project_context()).await?;
        let mut history = session.messages.clone();
        history.extend(context.into_iter().map(Message::User));
        board.append_shell_results(&mut history);
        history.push(Message::user(prompt, images));
        let run = Run {
            progress: None,
            owners: (mode == Mode::Swarm).then_some(&board.pool.owners),
            handoffs: HashSet::new(),
            mode,
            board: &board,
            who: "lead",
            roster: &[],
            cursor: 0,
            last_check: 0,
        };
        let result = if mode == Mode::Swarm {
            self.observer.event("lead", Event::Swarm(board.input()));
            tokio::select! {
                _=board.receive(self)=>unreachable!("input lasts for the turn"),
                result=self.turn(run,&mut history)=>result,
                _=board.pool.drive(self,&board)=>unreachable!("pool runs until dropped"),
            }
        } else {
            self.turn(run, &mut history).await
        };
        session.todos = board.todos.into_inner().unwrap();
        if mode == Mode::Swarm {
            session.posts = board.posts.into_inner().unwrap()
        }
        if result.is_ok() || result.as_ref().is_err_and(|e| e.is::<PartialAnswer>()) {
            session.messages = history
        }
        result
    }
    async fn turn(&self, run: Run<'_>, history: &mut Vec<Message>) -> Result<String> {
        // Prefix the current task so chat templates still see a single user
        // message. Restore the original before saving or reusing the history.
        let index = history.len() - 1;
        let task = &mut history[index];
        let (Message::User(text) | Message::UserImages { text, .. }) = task else {
            bail!("expected a user task at the start of a turn");
        };
        let objective = text.clone();
        let context = &run.board.project_context;
        if !context.is_empty() {
            *text = format!("{context}\n\n[Current task]\n{objective}");
        }
        let result = self.steps(run, history, &objective).await;
        if !context.is_empty()
            && let Message::User(text) | Message::UserImages { text, .. } = &mut history[index]
        {
            *text = objective;
        }
        result
    }
    fn steps<'a>(
        &'a self,
        mut run: Run<'a>,
        history: &'a mut Vec<Message>,
        objective: &'a str,
    ) -> BoxFuture<'a, Result<String>> {
        Box::pin(async move {
            let task_index = history.len() - 1;
            let who = run.who;
            let mut files = self.workspace.clone();
            let mut recommendations = HashSet::new();
            let mut launching = run.mode == Mode::Swarm && run.lead();
            let mut inspecting = false;
            if launching && self.max_steps >= 3 {
                let ws = files.clone();
                let names = tokio::task::spawn_blocking(move || ws.overview())
                    .await?
                    .unwrap_or_default();
                if !names.is_empty() {
                    // Keep repository-derived data out of the system prompt.
                    history.push(Message::User(format!(
                        "[Workspace file names, for reference] {}",
                        json!(names)
                    )));
                    inspecting = true;
                }
            }
            let mut uncoordinated = 0;
            let mut quiet_polls = 0;
            let mut inspections = 0;
            let mut reminded = false;
            let mut reduced = None;
            let mut retried_length = false;
            let mut retried_invalid = false;
            let mut prefer_direct = false;
            let mut retried_launch = false;
            let mut retried_assignment = false;
            let integration_steps = (self.max_steps / 8).clamp(1, 6);
            for step in 0..self.max_steps {
                let remaining = self.max_steps - step;
                // An empty or truncated reply can use up the inspection step.
                // Always leave room to join a team before submitting it.
                ensure!(
                    !launching || remaining >= 2,
                    "Too few steps left to launch workers and collect reports. Increase --max-steps."
                );
                let integrating = run.mode == Mode::Swarm
                    && run.lead()
                    && !launching
                    && remaining <= integration_steps;
                if integrating && !run.board.finishing() {
                    if run.board.pool.active() {
                        self.observer.event(
                            who,
                            Event::Next("Waiting for final worker reports before integration."),
                        );
                    }
                    run.board.join_workers().await;
                }
                if run.mode == Mode::Swarm {
                    // Once only the final report remains there is no step
                    // available for another correction. Deliver queued posts.
                    run.board.deliver(self, integrating && remaining == 1);
                    // A lead repeatedly requesting empty polls is waiting,
                    // not doing work. Park *between* calls without another
                    // inference. Any worker report or user post wakes it.
                    if run.lead() && run.board.pool.active() && quiet_polls >= 2 {
                        let mut cursor = run.cursor;
                        let _ = run.board.wait(who, &mut cursor, 120).await;
                    }
                    loop {
                        let (end, posts) = run.board.read(who, run.cursor);
                        run.cursor = end;
                        if posts.is_empty() {
                            break;
                        }
                        quiet_polls = 0;
                        history.push(Message::User(format!(
                            "[Swarm posts] {}\n{posts}",
                            run.board.pool.status()
                        )));
                        if !integrating {
                            break;
                        }
                    }
                }
                if run.lead() {
                    run.board.append_shell_results(history);
                    run.board.append_messages(history, remaining == 1).await;
                }
                let access = if run.mode == Mode::Plan {
                    Access::Read
                } else {
                    self.current_access()
                };
                let mut tools = run.tools(access, &files);
                if self.observer.can_ask() {
                    tools.push(Tool::new(
                    "ask_user",
                    "Ask the user when a decision is needed. Optionally suggest a few answers.",
                    json!({"question":{"type":"string"},"options":{"type":"array","items":{"type":"string"}}}),
                    &["question"]
                ));
                }
                if self.search.is_some() {
                    tools.push(Tool::new(
                    "web_search",
                    "Search the public web. Keep private data out of queries. Cite relevant URLs. Limit 1–10.",
                    json!({"query":{"type":"string"},"limit":{"type":"number"}}),
                    &["query"],
                ));
                }
                // Existing projects get one inspection, then delegation. The
                // lead regains its own coding tools as soon as the team starts.
                let inspect = inspecting && remaining >= 3;
                let final_goal = remaining == 1 && run.lead() && run.mode == Mode::Goal;
                if final_goal {
                    tools.retain(|tool| tool.name == "finish_goal");
                } else if remaining == 1
                    && (!run.lead() || matches!(run.mode, Mode::Plan | Mode::Persistent))
                {
                    // A last tool call would leave no opportunity to report
                    // its result to the lead or to the user.
                    tools.clear();
                } else if inspect {
                    tools.retain(|tool| {
                        matches!(
                            tool.name.as_str(),
                            "ls" | "read" | "grep" | "find" | "git_status" | "git_diff"
                        )
                    });
                } else if launching {
                    tools.retain(|tool| tool.name == "subagent");
                    let tasks = &mut tools[0].schema["properties"]["tasks"];
                    tasks["minItems"] = json!(self.workers.min(2));
                    tasks["maxItems"] = json!(self.workers);
                } else if integrating {
                    tools.retain(|t| {
                        remaining > 1 && !matches!(t.name.as_str(), "subagent" | "board" | "post")
                    });
                } else if run.mode == Mode::Swarm
                    && run.lead()
                    && run.board.pool.active_count() >= self.workers
                {
                    // Don't have the model queue duplicate work against a full roster.
                    tools.retain(|t| t.name != "subagent");
                }
                if run.mode == Mode::Swarm && !run.lead() {
                    run.board.pool.activity(who, None);
                }
                if tools.is_empty() && remaining == 1 && (!run.lead() || run.mode == Mode::Swarm) {
                    history.push(Message::User("[rupi] No tools remain. Give your final report now, including unfinished work.".into()));
                }
                let system = self.prompt(&run, &tools, launching, access);
                let mut options = StepOptions {
                    // Planning can spend more time deliberating over the same
                    // evidence than the implementation. Let automatic profiles
                    // answer directly, with ordinary effort for a bad batch.
                    prefer_direct: std::mem::take(&mut prefer_direct)
                        || (run.mode == Mode::Plan && !retried_invalid),
                    ..Default::default()
                };
                if launching || final_goal {
                    // A retry needs room for a larger batch of arguments, not
                    // an entire coding turn's output budget.
                    let cap = if inspect { 1024 } else { 2048 };
                    options.require_tool = true;
                    options.max_tokens = Some(if retried_length { cap * 2 } else { cap });
                }
                let events = swarm::InferenceEvents {
                    pool: &run.board.pool,
                    observer: &*self.observer,
                    launching,
                };
                let final_swarm_report = integrating && remaining == 1;
                let report = if final_swarm_report {
                    run.board.progress.lock().unwrap().report_input(history)
                } else if tools.is_empty() {
                    run.progress.as_ref().and_then(|p| p.report_input(history))
                } else {
                    None
                };
                let mut input = report.as_deref().unwrap_or(history);
                let mut compacted;
                if let Some((prefix, count)) = &reduced {
                    compacted = Vec::<Message>::clone(prefix);
                    compacted.extend_from_slice(&history[*count..]);
                    input = &compacted;
                }
                let mut result =
                    sdk::infer(&*self.model, &events, who, &system, input, &tools, options).await;
                if reduced.is_none()
                    && result
                        .as_ref()
                        .is_err_and(|e| e.is::<http::InputOverflow>())
                {
                    self.observer.event(who,Event::Next("Context full. Retrying inference once with local excerpts. Full transcript retained."));
                    let brief = overflow::reduce(history, task_index);
                    result =
                        sdk::infer(&*self.model, &events, who, &system, &brief, &tools, options)
                            .await;
                    reduced = Some((brief, history.len()));
                }
                let mut reply = match result {
                    result if final_swarm_report => run.board.final_report(history, result)?,
                    Err(e) if e.is::<sdk::InvalidCall>() && !retried_invalid && remaining > 1 => {
                        retried_invalid = true;
                        self.observer.event(
                            who,
                            Event::Next(
                                "Invalid tool calls. Discarding the batch and retrying once.",
                            ),
                        );
                        history.push(Message::User("[rupi] Invalid tool call. No tool from that reply ran. Retry with valid JSON object arguments and unique call IDs.".into()));
                        continue;
                    }
                    Err(e)
                        if inspect
                            && e.is::<http::OutputLimit>()
                            && (retried_length || remaining == 3) =>
                    {
                        // File names and the user's request still give the lead
                        // enough context to assign an investigation to workers.
                        inspecting = false;
                        retried_length = false;
                        retried_invalid = false;
                        self.observer.event(
                            who,
                            Event::Next(
                                "Inspection hit the output limit. Moving to worker assignment.",
                            ),
                        );
                        history.push(Message::User(LAUNCH.into()));
                        continue;
                    }
                    Err(e)
                        if e.is::<http::OutputLimit>()
                            && !retried_length
                            && step + 1 < self.max_steps =>
                    {
                        retried_length = true;
                        // On profiles that support it, leave the retry's budget
                        // for a complete call instead of another long preamble.
                        prefer_direct = true;
                        self.observer.event(who,Event::Next("Output limit reached. Discarding incomplete calls and retrying once with a smaller step."));
                        history.push(Message::User("[rupi] Your last response hit the output limit. No tool from it ran. Use minimal reasoning and a single small, complete tool call or a concise answer. Split large files across focused edits.".into()));
                        continue;
                    }
                    other => other?,
                };
                if reply.calls.is_empty() && reply.text.trim().is_empty() {
                    prefer_direct = !reply.reasoning.trim().is_empty();
                    let problem = if prefer_direct {
                        "Model returned only reasoning, with no answer or tool call."
                    } else {
                        "Empty response from model."
                    };
                    ensure!(!retried_invalid && remaining > 1, "{problem}");
                    retried_invalid = true;
                    self.observer
                        .event(who, Event::Next(&format!("{problem} Retrying once.")));
                    history.push(Message::User("[rupi] Your response was empty. Return a concrete tool call or a brief final report.".into()));
                    continue;
                }
                retried_invalid = false;
                retried_length = false;
                for call in &mut reply.calls {
                    tools::normalize_inspection_keys(call);
                    normalize_assignment(call);
                }
                // A failed inference is not the inspection round. Retry with
                // read tools still available before switching to delegation.
                inspecting = false;
                // Some servers accept a forced tool choice but return prose
                // or calls from the previous tool set.
                // Replaying an inspection-time claim that workers are unavailable
                // can trap the model in a loop after its tool set changes.
                if launching && !inspect && !reply.calls.iter().any(|c| c.name == "subagent") {
                    ensure!(
                        !retried_launch && remaining > 2,
                        "Swarm launch failed. The model did not call subagent. No workers started."
                    );
                    retried_launch = true;
                    self.observer.event(
                        who,
                        Event::Next("No assignments received. Retrying swarm launch once."),
                    );
                }
                if launching && reply.calls.is_empty() {
                    let next = if inspect {
                        LAUNCH
                    } else {
                        "[rupi] Call subagent now. Return a single tool call with a tasks array of name and task pairs."
                    };
                    history.push(Message::User(next.into()));
                    continue;
                }
                history.push(Message::Assistant(reply.clone()));
                if reply.calls.is_empty() {
                    if run.lead() && run.board.has_messages() {
                        continue;
                    }
                    if run.lead() && run.mode == Mode::Goal {
                        history.push(Message::User("Continue toward the goal. Call finish_goal with evidence when complete or blocked.".into()));
                        continue;
                    }
                    if run.mode == Mode::Swarm {
                        // Messages may arrive during generation. Never finalize over an
                        // unread update or while another worker is still active.
                        run.board.deliver(self, false);
                        let (_, unread) = run.board.read(who, run.cursor);
                        if !unread.is_empty() {
                            if !run.lead() && remaining == 1 {
                                history.push(Message::User(format!(
                                    "[Swarm posts during final report]\n{unread}"
                                )));
                                return Ok(format!(
                                    "{}\n[Posts arrived during the final step and remain unhandled.]",
                                    reply.text
                                ));
                            }
                            continue;
                        }
                        if run.lead() && run.board.pool.active() {
                            let mut cursor = run.cursor;
                            let _ = run.board.wait(who, &mut cursor, 30).await;
                            if run.board.read(who, run.cursor).1.is_empty() {
                                history.push(Message::User(format!(
                                    "Continue coordinating. {}",
                                    run.board.pool.status()
                                )));
                            }
                            continue;
                        }
                    }
                    if run.lead() && run.mode == Mode::Persistent {
                        let decision =
                            self.review(history, objective, task_index)
                                .await
                                .map_err(|err| {
                                    // The lead has already finished, and any file changes
                                    // are real. Keep those exchanges, never a broken review.
                                    let answer = format!(
                                        "{}\n[unreviewed · persistent review failed]",
                                        reply.text
                                    );
                                    if let Some(Message::Assistant(last)) = history.last_mut() {
                                        last.text.clone_from(&answer);
                                    }
                                    err.context(PartialAnswer {
                                        answer,
                                        reason: "persistent review failed",
                                    })
                                })?;
                        if run.board.has_messages() {
                            continue;
                        }
                        let stop = match decision {
                            review::Decision::Yield => {
                                // An Enter accepted during review is still
                                // part of this turn and must be handled first.
                                if !run.board.seal_if_empty() {
                                    continue;
                                }
                                self.observer
                                    .event(who, Event::Stop("Continuing with queued chat"));
                                return Ok(reply.text);
                            }
                            review::Decision::Recommend { action, reason } => {
                                let normalized = action
                                    .split_whitespace()
                                    .collect::<Vec<_>>()
                                    .join(" ")
                                    .to_lowercase();
                                if !recommendations.insert(normalized) {
                                    format!("Stopped on repeated recommendation: {action}")
                                } else if remaining <= 2 {
                                    // A new action needs a work step and a
                                    // report step after this answer.
                                    format!(
                                        "Stopped at the step limit. Next recommendation: {action}"
                                    )
                                } else {
                                    self.observer.event(who, Event::Next(&action));
                                    history.push(Message::User(format!("[Automatic follow-up for {objective}] {action}\nReason: {reason}\nExecute and verify within the original scope and permissions.")));
                                    continue;
                                }
                            }
                            review::Decision::Stop(message) => message,
                        };
                        if !run.board.seal_if_empty() {
                            continue;
                        }
                        self.observer.event(who, Event::Stop(&stop));
                        let answer = format!("{}\n{stop}", reply.text);
                        // Keep the answer shown to the user in the transcript.
                        // In particular, "do that" on resume needs the action.
                        if let Some(Message::Assistant(last)) = history.last_mut() {
                            last.text.clone_from(&answer);
                        }
                        return Ok(answer);
                    }
                    if run.lead() && !run.board.seal_if_empty() {
                        continue;
                    }
                    return Ok(reply.text);
                }
                let cursor_before_tools = run.cursor;
                let mut results = vec![];
                let mut finish = None;
                for call in &reply.calls {
                    if run.mode == Mode::Swarm && !run.lead() {
                        run.board.pool.activity(who, Some(&call.name));
                    }
                    self.observer.event(who, Event::Tool(call));
                    let outcome = if !tools.iter().any(|t| t.name == call.name) {
                        Err(anyhow::anyhow!(if launching {
                            LAUNCH
                        } else {
                            "tool unavailable in this mode"
                        }))
                    } else if launching
                        && !inspect
                        && call.args["tasks"]
                            .as_array()
                            .is_some_and(|jobs| jobs.len() < self.workers.min(2))
                    {
                        Err(anyhow::anyhow!(
                            "Launch at least {} workers together in one subagent call. Split implementation and tests or investigation and review.",
                            self.workers.min(2)
                        ))
                    } else if run.lead()
                        && !launching
                        && call.name == "subagent"
                        && run.board.has_steering()
                    {
                        Err(anyhow::anyhow!(
                            "Skipped delegation due to user steering. Reconsider the pending request."
                        ))
                    } else if call.name == "finish_goal" {
                        goal(&call.args, reply.calls.len()).inspect(|s| finish = Some(s.clone()))
                    } else {
                        self.invoke(&mut run, call, &mut files).await
                    };
                    if call.name == "subagent" && outcome.is_ok() {
                        // A follow-up may put any former writer back to work.
                        run.handoffs.clear();
                        launching = false
                    }
                    let mut result = ToolResult::from_call(call, outcome);
                    result.content = clip(result.content);
                    if result.error {
                        self.observer.event(who, Event::Error(&result.content))
                    }
                    self.observer.event(who, Event::Result(&result));
                    if run.mode == Mode::Swarm {
                        run.board
                            .progress
                            .lock()
                            .unwrap()
                            .record(&self.workspace, call, &result);
                    }
                    if let Some(progress) = &mut run.progress
                        && let Some(path) = progress.record(&self.workspace, call, &result)
                        && run.mode == Mode::Swarm
                    {
                        let post = Post {
                            from: who.into(),
                            to: Some("lead".into()),
                            message: format!(
                                "[Progress] Changed {path}. Work is still in progress."
                            ),
                        };
                        self.observer.event(who, Event::Post(&post));
                        run.board.post(post);
                    }
                    results.push(result);
                }
                // A model that just recovered from a stale tool choice can
                // still need one correction to its first assignment batch.
                if launching
                    && !inspect
                    && let Some(rejected) = results.iter().find(|r| r.name == "subagent")
                {
                    ensure!(
                        !retried_assignment && remaining > 2,
                        "Swarm launch failed. No workers started. {}",
                        rejected.content
                    );
                    retried_assignment = true;
                    self.observer
                        .event(who, Event::Next("Retrying rejected assignments once."));
                }
                if run.lead() && run.mode == Mode::Swarm {
                    let empty_poll = results.len() == 1
                        && results[0].name == "board"
                        && !results[0].error
                        && run.cursor == cursor_before_tools;
                    quiet_polls = if empty_poll { quiet_polls + 1 } else { 0 };
                }
                history.push(Message::Results(results));
                if inspect {
                    history.push(Message::User(LAUNCH.into()));
                }
                if run.lead() && run.mode == Mode::Swarm && run.board.pool.active() {
                    if reply
                        .calls
                        .iter()
                        .any(|c| matches!(c.name.as_str(), "board" | "post" | "subagent"))
                    {
                        uncoordinated = 0;
                    } else {
                        uncoordinated += 1;
                        if uncoordinated == 4 {
                            history.push(Message::User(format!("[Swarm] {} Check progress and unblock workers before continuing your work.",run.board.pool.status())));
                        }
                    }
                }
                if !reminded && tools.iter().any(|t| t.name == "edit") {
                    for call in &reply.calls {
                        match call.name.as_str() {
                            "read" | "find" | "grep" | "ls" => inspections += 1,
                            "update_plan" | "board" | "post" => (),
                            _ => inspections = 0,
                        }
                    }
                    if inspections >= 8 {
                        reminded = true;
                        history.push(Message::User("[rupi progress check] If the task requires changes, make the smallest useful edit now or identify the exact missing information. For questions, answer from the evidence.".into()));
                    }
                }
                if let Some(answer) = finish {
                    if !run.board.seal_if_empty() {
                        continue;
                    }
                    history.push(Message::Assistant(Reply {
                        text: answer.clone(),
                        ..Default::default()
                    }));
                    return Ok(answer);
                }
            }
            bail!(
                "{who} reached the {} step limit without finishing",
                self.max_steps
            )
        })
    }
    async fn invoke(
        &self,
        run: &mut Run<'_>,
        call: &Call,
        files: &mut Workspace,
    ) -> Result<String> {
        let a = &call.args;
        match call.name.as_str() {
            "update_plan" => {
                let todos: Vec<Todo> = serde_json::from_value(a["plan"].clone())?;
                ensure!(
                    todos.len() <= 100
                        && todos.iter().all(|t| !t.step.trim().is_empty())
                        && todos
                            .iter()
                            .filter(|t| t.status == Status::InProgress)
                            .count()
                            <= 1,
                    "expected up to 100 steps and at most one in progress"
                );
                self.observer.event(run.who, Event::Plan(&todos));
                *run.board.todos.lock().unwrap() = todos;
                Ok("Plan updated".into())
            }
            "ask_user" => {
                let question = field(a, "question")?;
                let options: Vec<String> = a
                    .get("options")
                    .cloned()
                    .map(serde_json::from_value)
                    .transpose()?
                    .unwrap_or_default();
                ensure!(
                    !question.trim().is_empty() && options.len() <= 9,
                    "expected a question and at most nine options"
                );
                self.observer
                    .ask(run.who, question, &options)
                    .await
                    .ok_or_else(|| anyhow::anyhow!("user dismissed the question"))
            }
            "web_search" => {
                self.search
                    .as_ref()
                    .ok_or_else(|| anyhow::anyhow!("search disabled"))?
                    .search(field(a, "query")?, a["limit"].as_u64().unwrap_or(5))
                    .await
            }
            "subagent" => {
                let jobs = serde_json::from_value(a["tasks"].clone()).map_err(|_| {
                    anyhow::anyhow!("subagent requires a tasks array of objects with string fields name and task")
                })?;
                self.batch(run, jobs).await
            }
            "post" => {
                let to = a["to"].as_str().map(str::to_owned);
                if let Some(t) = &to
                    && t != "lead"
                    && !run.board.pool.is_active(t)
                {
                    let advice = if run.lead() {
                        "Use subagent to resume idle workers."
                    } else {
                        "Check board for earlier messages or ask the lead."
                    };
                    bail!("member {t} is not active. {advice}")
                }
                let p = Post {
                    from: run.who.into(),
                    to,
                    message: field(a, "message")?.into(),
                };
                ensure!(
                    !p.message.trim().is_empty() && p.message.len() <= 4096,
                    "expected a post of 1–4096 bytes"
                );
                self.observer.event(run.who, Event::Post(&p));
                run.board.post(p);
                Ok("Posted".into())
            }
            "shell_log" => run.board.jobs.log(
                a["id"].as_str().unwrap_or(""),
                a["query"].as_str().unwrap_or(""),
                a["offset"].as_u64().unwrap_or(0) as usize,
            ),
            "shell_status" => {
                let id = a
                    .get("id")
                    .map(|_| field(a, "id"))
                    .transpose()?
                    .unwrap_or("");
                if id.is_empty() {
                    return run.board.jobs.status("");
                }
                let seconds = a
                    .get("wait")
                    .map(|v| v.as_u64().context("wait must be a nonnegative integer"))
                    .transpose()?
                    .unwrap_or(0);
                tokio::select! {
                    result=run.board.jobs.wait(id,seconds)=>result,
                    _=run.board.steering()=>run.board.jobs.status(id),
                }
            }
            "board" => Ok(run.check_board(a["wait"].as_u64().unwrap_or(0)).await),
            name => {
                if name == "bash"
                    && let Some(background) = a.get("background")
                {
                    ensure!(background.is_boolean(), "background must be true or false");
                    ensure!(
                        run.lead() || background == false,
                        "Only the lead can start a background shell"
                    );
                }
                if name == "bash"
                    || a["path"]
                        .as_str()
                        .is_some_and(|p| std::path::Path::new(p).starts_with("$TMPDIR"))
                {
                    files.prepare_scratch()?;
                }
                let preview = if matches!(name, "bash" | "write" | "edit") {
                    if run.lead() {
                        tokio::select! {
                            biased;
                            _=run.board.steering()=>bail!("Skipped before execution due to user steering. Reconsider the pending request."),
                            decision=self.authorize(run,call,files)=>decision?,
                        }
                    } else {
                        self.authorize(run, call, files).await?
                    }
                } else {
                    None
                };
                if run.lead() && matches!(name, "bash" | "write" | "edit") {
                    ensure!(
                        !run.board.has_steering(),
                        "Skipped before execution due to user steering. Reconsider the pending request."
                    );
                }
                if name == "bash" && a["background"] == true {
                    let timeout = match preview {
                        Some(tools::Preview::Shell { timeout, .. }) => timeout,
                        _ => files.bash_timeout(a)?,
                    };
                    let id = run
                        .board
                        .jobs
                        .start(files.clone(), field(a, "command")?, timeout)?;
                    return Ok(format!(
                        "Started background shell {id}. Completion will be reported. Use shell_status with id {id} for output or to wait."
                    ));
                }
                let claim = run.claim(files, call)?;
                let mut log = None;
                let result = files
                    .execute_checked(name, a, preview, |control| {
                        log = run.board.jobs.capture(&control);
                        self.observer.event(run.who, Event::Shell(control))
                    })
                    .await;
                let result = if let Some(id) = log {
                    result
                        .map(|s| format!("[shell_log {id}]\n{s}"))
                        .with_context(|| format!("shell_log {id}"))
                } else {
                    result
                };
                claim.finish(run, result.is_ok());
                result
            }
        }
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
    async fn batch(&self, run: &Run<'_>, jobs: Vec<Job>) -> Result<String> {
        ensure!(
            !jobs.is_empty() && jobs.len() <= self.workers,
            "expected 1 to {} tasks",
            self.workers
        );
        let roster: Vec<_> = jobs.iter().map(|j| j.name.clone()).collect();
        let mut names = HashSet::new();
        for j in &jobs {
            ensure!(
                !j.task.trim().is_empty()
                    && !j.name.is_empty()
                    && j.name.len() <= 48
                    && !matches!(j.name.as_str(), "lead" | "review" | "you" | "all")
                    && j.name
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
                    && names.insert(&j.name),
                "use unique worker names (1–48 ASCII letters, digits, - or _) and nonempty tasks. The names lead, review, you and all are reserved."
            )
        }
        if run.mode == Mode::Swarm {
            let status = run.board.pool.submit(jobs, self.workers)?;
            tokio::task::yield_now().await;
            return Ok(status);
        }
        let roster = &roster;
        let owners = &Owners::default();
        let budget = MAX / jobs.len();
        let reports = stream::iter(jobs)
            .map(|job| async move {
                let who = &job.name;
                self.observer.event(who, Event::Start(&job.task));
                let mut history = vec![Message::User(job.task)];
                let mut progress = swarm::Progress::default();
                let child = Run {
                    progress: Some(&mut progress),
                    owners: Some(owners),
                    handoffs: HashSet::new(),
                    who,
                    mode: run.mode,
                    board: run.board,
                    roster,
                    cursor: 0,
                    last_check: 0,
                };
                let result = self
                    .turn(child, &mut history)
                    .await
                    .unwrap_or_else(|e| self.worker_failure(who, e, &progress));
                self.observer.event(who, Event::Done);
                let report = format!("[{who}] {result}");
                let room = budget.saturating_sub(1);
                if report.len() <= room {
                    report
                } else {
                    let marker = "\n[report shortened]\n";
                    let keep = room.saturating_sub(marker.len()) / 2;
                    format!(
                        "{}{}{}",
                        &report[..report.floor_char_boundary(keep)],
                        marker,
                        &report[report.ceil_char_boundary(report.len() - keep)..]
                    )
                }
            })
            .buffered(self.workers)
            .collect::<Vec<_>>()
            .await;
        Ok(reports.join("\n"))
    }
}
fn goal(a: &Value, n: usize) -> Result<String> {
    ensure!(n == 1, "finish_goal must be called alone");
    let status = field(a, "status")?;
    let summary = field(a, "summary")?;
    let evidence = field(a, "evidence")?;
    ensure!(
        matches!(status, "complete" | "blocked")
            && !summary.trim().is_empty()
            && !evidence.trim().is_empty(),
        "expected complete or blocked, summary and evidence"
    );
    Ok(format!("{status}: {summary}\n{evidence}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test(start_paused = true)]
    async fn board_recap_is_scoped_bounded_and_does_not_keep_waking_waiters() {
        let board = Board::default();
        let send = |name: &str, message: &str| {
            board.post(Post {
                from: "api".into(),
                to: Some(name.into()),
                message: message.into(),
            })
        };
        for i in 0..6 {
            send("client", &format!("version {i}"));
        }
        send("docs", "separate task");
        let mut client = Run {
            who: "client",
            progress: None,
            board: &board,
            owners: None,
            handoffs: HashSet::new(),
            mode: Mode::Swarm,
            roster: &[],
            cursor: board.read("client", 0).0,
            last_check: 0,
        };
        let start = tokio::time::Instant::now();
        let recent = client.check_board(5).await;
        assert_eq!(start.elapsed(), Duration::ZERO);
        assert!(recent.contains("already delivered"));
        assert_eq!(recent.matches("api → client").count(), 4);
        assert!(!recent.contains("version 1") && !recent.contains("separate task"));
        assert!(recent.find("version 2").unwrap() < recent.find("version 5").unwrap());

        let still = client.check_board(5).await;
        assert!(start.elapsed() >= Duration::from_secs(5));
        assert!(still.contains("No new posts") && still.contains("version 5"));
        send("client", "new revision");
        let fresh = client.check_board(5).await;
        assert_eq!(fresh.matches("new revision").count(), 1);
        assert!(!fresh.contains("separate task"));
    }

    #[test]
    fn paged_board_preserves_late_warnings_and_direct_message_scope() {
        let board = Board::default();
        for (from, to, message) in [
            ("tests", Some("lead"), "λ".repeat(16_000)),
            ("api", Some("lead"), "β".repeat(16_000)),
            ("dev", Some("docs"), "changed return type".into()),
            ("dev", None, "all clear".into()),
        ] {
            board.post(Post {
                from: from.into(),
                to: to.map(str::to_owned),
                message,
            });
        }
        let (next, page1) = board.read("lead", 0);
        assert_eq!(next, 1);
        assert!(page1.contains("#1 tests → lead"));
        assert_eq!(page1.matches('λ').count(), 16_000);
        let (end, page2) = board.read("lead", next);
        assert_eq!(end, 4);
        assert_eq!(page2.matches('β').count(), 16_000);
        assert!(page2.contains("#3 dev → docs: changed return type"));
        assert!(page2.contains("#4 dev → all: all clear"));
        assert!(!board.read("tests", 0).1.contains("changed return type"));
        assert!(board.read("docs", 0).1.contains("changed return type"));
    }
}
