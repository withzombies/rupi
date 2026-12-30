mod overflow;
mod ownership;
mod prompt;
mod recovery;
mod review;
mod stage;
mod swarm;
mod toolset;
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
#[cfg_attr(feature = "cli", derive(clap::ValueEnum))]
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
    staged_at_start: Option<usize>,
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
        (
            (board.project_context, session.last_documents),
            board.staged_at_start,
        ) = tokio::task::spawn_blocking(move || {
            (workspace.project_context(), workspace.staged_count().ok())
        })
        .await?;
        let mut history = session.messages.clone();
        history.extend(context.into_iter().map(Message::User));
        board.append_shell_results(&mut history);
        history.push(Message::user(prompt, images));
        let run = Run {
            progress: None,
            owners: Some(&board.pool.owners),
            handoffs: HashSet::new(),
            mode,
            board: &board,
            who: "lead",
            roster: &[],
            cursor: 0,
            last_check: 0,
        };
        if mode == Mode::Swarm {
            self.observer.event("lead", Event::Swarm(board.input()));
        }
        let result = tokio::select! {
            _ = board.receive(self), if mode == Mode::Swarm => unreachable!("input lasts for the turn"),
            result = self.turn(run, &mut history) => result,
            _ = board.pool.drive(self, &board, mode) => unreachable!("pool runs until dropped"),
        };
        session.todos = board.todos.into_inner().unwrap();
        if mode == Mode::Swarm {
            session.posts = board.posts.into_inner().unwrap()
        }
        if result.is_ok() || result.as_ref().is_err_and(|e| e.is::<PartialAnswer>()) {
            session.jobs = board.jobs;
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
            let mut turn_input = overflow::TurnInput::new(history.len() - 1);
            let who = run.who;
            let mut files = self.workspace.clone();
            let mut reviewer = review::Reviewer::for_run(self, &run, objective);
            let mut stage = Stage::opening(self, &run, history).await?;
            let mut uncoordinated = 0;
            let mut quiet_polls = 0;
            let mut inspections = 0;
            let mut reminded = false;
            let mut reduced = None;
            let mut recovery = recovery::Recovery::default();
            let mut retried_launch = false;
            let mut retried_assignment = false;
            for remaining in (1..=self.max_steps).rev() {
                stage = stage.with_budget(&run, remaining, self.max_steps)?;
                let integrating = stage.integrating();
                let final_swarm_report = stage == Stage::SwarmReport;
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
                    run.board.deliver(self, final_swarm_report);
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
                    if remaining == 1 && run.mode != Mode::Swarm && run.board.pool.active() {
                        run.board.join_workers().await;
                    }
                    run.board.append_shell_results(history);
                    run.board
                        .append_messages(history, &mut turn_input, remaining == 1)
                        .await;
                    // A worker can finish while a steering command is running.
                    if run.mode != Mode::Swarm
                        && let Some(reports) = run.board.pool.take_reports()
                    {
                        history.push(Message::User(format!("[Worker reports]\n{reports}")));
                    }
                }
                let (access, tools) = run.toolset(self, &files, stage, remaining);
                if run.mode == Mode::Swarm && !run.lead() {
                    run.board.pool.activity(who, None);
                }
                if stage.report() && (!run.lead() || final_swarm_report) {
                    history.push(Message::User("[rupi] No tools remain. Give your final report now, including unfinished work.".into()));
                }
                let system = self.prompt(&run, &tools, stage, access);
                let options = recovery.options(run.mode, stage);
                let events = swarm::InferenceEvents {
                    pool: &run.board.pool,
                    observer: &*self.observer,
                    launching: stage.launching(),
                };
                let report = if final_swarm_report {
                    run.board.progress.lock().unwrap().report_input(history)
                } else if stage.report() {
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
                    let brief = turn_input.reduce(history);
                    result =
                        sdk::infer(&*self.model, &events, who, &system, &brief, &tools, options)
                            .await;
                    reduced = Some((brief, history.len()));
                }
                let result = if final_swarm_report {
                    Ok(run.board.final_report(history, result)?)
                } else {
                    result
                };
                let mut reply = match recovery.accept(result, stage, remaining)? {
                    recovery::Decision::Ready(reply) => reply,
                    recovery::Decision::Retry { notice, prompt } => {
                        self.observer.event(who, Event::Next(&notice));
                        history.push(Message::User(prompt.into()));
                        continue;
                    }
                    recovery::Decision::Delegate => {
                        stage = Stage::Assign;
                        self.observer.event(
                            who,
                            Event::Next(
                                "Inspection hit the output limit. Moving to worker assignment.",
                            ),
                        );
                        history.push(Message::User(LAUNCH.into()));
                        continue;
                    }
                };
                for call in &mut reply.calls {
                    tools::normalize_inspection_keys(call);
                    normalize_assignment(call);
                }
                // Some servers accept a forced tool choice but return prose
                // or calls from the previous tool set.
                // Replaying an inspection-time claim that workers are unavailable
                // can trap the model in a loop after its tool set changes.
                if stage == Stage::Assign && !reply.calls.iter().any(|c| c.name == "subagent") {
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
                if stage.launching() && reply.calls.is_empty() {
                    let next = if stage == Stage::Inspect {
                        stage = Stage::Assign;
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
                    if run.lead() && run.mode != Mode::Swarm && run.board.pool.pending() {
                        run.board.pool.wait_for_report(run.board).await;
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
                    if let Some(reviewer) = &mut reviewer {
                        if let Some(answer) = reviewer
                            .after_answer(history, &turn_input, remaining)
                            .await?
                        {
                            return Ok(answer);
                        }
                        continue;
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
                        Err(anyhow::anyhow!(if stage.launching() {
                            LAUNCH
                        } else {
                            "tool unavailable in this mode"
                        }))
                    } else if stage == Stage::Assign
                        && call.args["tasks"]
                            .as_array()
                            .is_some_and(|jobs| jobs.len() < self.workers.min(2))
                    {
                        Err(anyhow::anyhow!(
                            "Launch at least {} workers together in one subagent call. Split implementation and tests or investigation and review.",
                            self.workers.min(2)
                        ))
                    } else if run.lead()
                        && !stage.launching()
                        && call.name == "subagent"
                        && run.board.has_steering()
                    {
                        Err(anyhow::anyhow!(
                            "Skipped delegation due to user steering. Reconsider the pending request."
                        ))
                    } else if call.name == "finish_goal" {
                        if run.board.pool.pending() {
                            Err(anyhow::anyhow!(
                                "Review outstanding worker reports before finishing."
                            ))
                        } else {
                            goal(&call.args, reply.calls.len())
                                .inspect(|s| finish = Some(s.clone()))
                        }
                    } else {
                        self.invoke(&mut run, call, &mut files).await
                    };
                    if call.name == "subagent" && outcome.is_ok() {
                        // A follow-up may put any former writer back to work.
                        run.handoffs.clear();
                        stage = Stage::Work;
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
                if stage == Stage::Assign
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
                if stage == Stage::Inspect {
                    stage = Stage::Assign;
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
            "wait_for_workers" => {
                run.board.pool.wait_for_report(run.board).await;
                Ok("Resumed. Check incoming reports and messages.".into())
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
                    _=run.board.steering()=>run.board.jobs.wait(id, 0).await,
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
                if call.is_background_shell() {
                    let (command, timeout) = files.bash_request(a, preview.as_ref())?;
                    let id = run.board.jobs.start(files.clone(), command, timeout)?;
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
        let mut names = HashSet::new();
        for j in &jobs {
            ensure!(
                !j.task.trim().is_empty()
                    && !j.name.is_empty()
                    && j.name.len() <= 48
                    && !matches!(j.name.as_str(), "lead" | "review" | "you" | "all")
                    && j.name.chars().all(worker_name_char)
                    && names.insert(&j.name),
                "use unique worker names (1–48 ASCII letters, digits, - or _) and nonempty tasks. The names lead, review, you and all are reserved."
            )
        }
        let status = run.board.pool.submit(jobs, self.workers, run.mode)?;
        tokio::task::yield_now().await;
        Ok(status)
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
mod tests;
