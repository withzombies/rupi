mod decision;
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
pub struct Agent {
    pub model: Arc<dyn Model>,
    pub workspace: Workspace,
    pub observer: Arc<dyn Observer>,
    pub access: Access,
    live_access: Option<tokio::sync::watch::Receiver<Access>>,
    queued_turn: Option<tokio::sync::watch::Receiver<bool>>,
    /// Explicit limit per agent. By default persistent leads are open-ended.
    /// Other leads and all workers get 48 steps unless a limit is specified.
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
    decision: decision::Decision,
    queued_turn: Option<tokio::sync::watch::Receiver<bool>>,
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
    reuse_for: Option<PathBuf>,
}

// Nemo sometimes returns a single array item as the whole call. Keep one
// advertised schema and apply all the usual batch checks, including minimum
// team size. Don't infer intent if there are any additional fields.
fn normalize_assignment(call: &mut Call) {
    if call.name == "subagent"
        && call.args.as_object().is_some_and(|obj| {
            obj.len() == 2 || (obj.len() == 3 && call.args["reuse_for"].is_string())
        })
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
            max_steps: usize::MAX,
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
        self.observer.lead_input(inbox.sender());
        let mut board = Board {
            inbox: inbox.0,
            jobs: session.jobs.clone(),
            todos: Mutex::new(session.todos.clone()),
            queued_turn: self.queued_turn.clone().filter(|_| mode.is_persistent()),
            ..Board::default()
        };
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
        if mode.is_swarm() {
            self.observer.event("lead", Event::Swarm(board.input()));
        }
        let result = tokio::select! {
            _ = board.drive_questions(&*self.observer), if mode.is_persistent() => unreachable!("questions last for the turn"),
            _ = board.receive(self), if mode.is_swarm() => unreachable!("input lasts for the turn"),
            result = self.turn(run, &mut history) => result,
            _ = board.pool.drive(self, &board, mode) => unreachable!("pool runs until dropped"),
        };
        session.todos = board.todos.into_inner().unwrap();
        if mode.is_swarm() {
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
            let first_step = history.len();
            let mut turn_input = overflow::TurnInput::new(first_step - 1);
            let who = run.who;
            let mut files = self.workspace.clone();
            let mut reviewer = review::Reviewer::for_run(self, &run, objective);
            let mut persistence = persistent::Work::default();
            let limit = self.step_limit(&run);
            let mut stage = Stage::opening(self, &run, history).await?;
            let mut uncoordinated = 0;
            let mut quiet_polls = 0;
            let mut progress_check = prompt::ProgressCheck::default();
            let mut recovery = recovery::Recovery::default();
            let mut retried_launch = false;
            let mut retried_assignment = false;
            for budget in (1..=limit).rev() {
                // A queue request shortens an open-ended turn to its final
                // report, even if the model would keep issuing tools. Reuse
                // normal final-step handling to collect all worker results.
                let remaining = if budget < limit
                    && run.lead()
                    && run.mode.is_persistent()
                    && run.board.has_queued_turn()
                {
                    stage = Stage::Work;
                    1
                } else {
                    budget
                };
                stage = stage.with_budget(&run, remaining, limit)?;
                if stage == Stage::Work && persistence.regroup(&run, remaining) {
                    stage = Stage::Regroup;
                    self.observer.phase(who, RunPhase::PlanningAssignments);
                    self.observer
                        .event(who, Event::Next("Planning the next swarm assignments"));
                    history.push(Message::User(format!(
                        "[Swarm] {} Reuse available workers for the next independent tasks. Respect current user instructions.",
                        run.board.pool.status(who)
                    )));
                }
                let integrating = stage.integrating();
                let final_swarm_report = stage == Stage::SwarmReport;
                if integrating && !run.board.finishing() {
                    if run.board.pool.active() {
                        self.observer.event(
                            who,
                            Event::Next("Waiting for final worker reports before integration."),
                        );
                    }
                    run.board.join_workers(&*self.observer).await;
                }
                if run.mode.is_swarm() {
                    // Once only the final report remains there is no step
                    // available for another correction. Deliver queued posts.
                    run.board.deliver(self, final_swarm_report);
                    // A lead repeatedly requesting empty polls is waiting,
                    // not doing work. Park *between* calls without another
                    // inference. Any worker report or user post wakes it.
                    if run.lead() && run.board.pool.active() && quiet_polls >= 2 {
                        let mut cursor = run.cursor;
                        let _ = run
                            .board
                            .wait(who, &mut cursor, LEAD_BOARD_WAIT, &*self.observer)
                            .await;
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
                            run.board.pool.status(who)
                        )));
                        if !integrating {
                            break;
                        }
                    }
                }
                let before_input = history.len();
                if run.lead() {
                    if remaining == 1 && run.board.decision.pending() {
                        run.board.decision.wait().await;
                    }
                    if let Some(answer) = run.board.decision.take() {
                        history.push(Message::User(answer));
                    }
                    if remaining == 1 && !run.mode.is_swarm() && run.board.pool.active() {
                        run.board.join_workers(&*self.observer).await;
                    }
                    run.board.append_shell_results(history);
                    run.board
                        .append_messages(history, &mut turn_input, remaining == 1)
                        .await;
                    // A worker can finish while a steering command is running.
                    if !run.mode.is_swarm()
                        && let Some((count, reports)) = run.board.pool.take_reports()
                    {
                        history.push(Message::User(format!("[Worker reports]\n{reports}")));
                        self.observer.phase(who, RunPhase::WorkerReports(count));
                    }
                }
                let step = self.step(&run, &files, stage, remaining, &mut recovery);
                // Keep fresh instructions and answers last. A swarm-wide
                // check can accompany a board update or a regroup step.
                let reminder = if final_swarm_report {
                    Some(run.board.progress.lock().unwrap().swarm_report_hint())
                } else if stage.report() && !run.lead() {
                    Some(Message::User("[rupi] No tools remain. Give your final report now, including unfinished work.".into()))
                } else if remaining <= 2
                    || run.board.has_queued_turn()
                    || history.len() != before_input
                {
                    None
                } else if step.can_assign_changes()
                    && let Some(hint) = progress_check.swarm_reminder(&run, &*self.observer)
                {
                    Some(hint)
                } else if step.allows("edit") && matches!(history.last(), Some(Message::Results(_)))
                {
                    progress_check.reminder(&run)
                } else {
                    None
                };
                let result = step.infer(&run, history, &mut turn_input, reminder).await;
                let result = if final_swarm_report
                    || (run.lead() && stage.report() && run.mode.is_persistent())
                {
                    Ok(run.board.final_report(run.mode, history, result)?)
                } else {
                    result
                };
                let mut reply = match recovery.accept(result, stage, remaining) {
                    Err(error)
                        if run.lead()
                            && run.mode.is_persistent()
                            && history[first_step..]
                                .iter()
                                .any(|m| matches!(m, Message::Assistant(_))) =>
                    {
                        return Err(error.context(run.board.partial_answer(
                            history,
                            "Persistent work interrupted. Check the completed steps before resuming.",
                            "persistent request failed",
                        )));
                    }
                    Err(error) => return Err(error),
                    Ok(recovery::Decision::Ready(reply)) => reply,
                    Ok(recovery::Decision::Retry { notice, prompt }) => {
                        self.observer.event(who, Event::Next(&notice));
                        history.push(Message::User(prompt.into()));
                        continue;
                    }
                    Ok(recovery::Decision::Delegate) => {
                        stage = Stage::Assign;
                        self.observer.event(
                            who,
                            Event::Next(
                                "Inspection hit the output limit. Moving to worker assignment.",
                            ),
                        );
                        history.push(Message::User(self.launch_hint().into()));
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
                        self.launch_hint()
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
                    if run.lead() && run.board.decision.pending() && !run.board.has_queued_turn() {
                        self.observer.phase(who, RunPhase::WaitingForAnswer);
                        self.wait_for_input(&run).await;
                        if !run.board.has_queued_turn() {
                            continue;
                        }
                    }
                    if run.lead() && !run.mode.is_swarm() && run.board.pool.pending() {
                        run.board
                            .pool
                            .wait_for_report(run.board, &*self.observer)
                            .await;
                        continue;
                    }
                    if run.lead() && run.mode == Mode::Goal {
                        history.push(Message::User("Continue toward the goal. Call finish_goal with evidence when complete or blocked.".into()));
                        continue;
                    }
                    if run.mode.is_swarm() {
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
                            let _ = run.board.wait(who, &mut cursor, 30, &*self.observer).await;
                            if run.board.read(who, run.cursor).1.is_empty() {
                                history.push(Message::User(format!(
                                    "Continue coordinating. {}",
                                    run.board.pool.status(who)
                                )));
                            }
                            continue;
                        }
                    }
                    if let Some(reviewer) = &mut reviewer {
                        if let Some(answer) = reviewer
                            .after_answer(history, &mut turn_input, remaining)
                            .await?
                        {
                            return Ok(answer);
                        }
                        continue;
                    }
                    if run.lead()
                        && run.mode.is_persistent()
                        && remaining > 1
                        && !run.board.has_queued_turn()
                    {
                        if remaining > 2 {
                            persistence.follow_up(self, &run, history).await;
                        } else if !run.mode.is_swarm() {
                            // SwarmReport supplies its own final instruction.
                            history.push(Message::User(
                                "[rupi] The step limit leaves only a report. Summarize verified results and unfinished work.".into()
                            ));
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
                    if run.mode.is_swarm() && !run.lead() {
                        run.board.pool.activity(who, Some(&call.name));
                    }
                    self.observer.event(who, Event::Tool(call));
                    let outcome = if !step.allows(&call.name) {
                        Err(anyhow::anyhow!(if stage.launching() {
                            self.launch_hint()
                        } else if stage == Stage::Regroup {
                            "This is the assignment step. Use subagent for independent work or continue_solo to resume your permitted tools for a lead-only check."
                        } else {
                            "tool unavailable in this mode"
                        }))
                    } else if call.name == "subagent" {
                        self.delegate(&run, stage, &call.args).await
                    } else if call.name == "continue_solo" {
                        persistent::solo(&call.args, reply.calls.len())
                    } else if call.name == "finish_persistent" {
                        persistence
                            .finish(&run, &step, &reply.calls, objective, &turn_input, history)
                            .map(|decision| match decision {
                                persistent::Finish::Stop(answer) => {
                                    finish = Some(answer.clone());
                                    answer
                                }
                                persistent::Finish::Continue { notice, prompt } => {
                                    self.observer.event(who, Event::Next(notice));
                                    prompt
                                }
                            })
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
                    if run.mode.is_persistent() && run.lead() {
                        persistence.record(call, &result);
                    }
                    if step.allows("edit") {
                        progress_check.record(call, &result);
                    }
                    if run.mode.is_swarm() || run.mode.is_persistent() {
                        run.board
                            .progress
                            .lock()
                            .unwrap()
                            .record(&self.workspace, call, &result);
                    }
                    if let Some(progress) = &mut run.progress
                        && let Some(path) = progress.record(&self.workspace, call, &result)
                        && run.mode.is_swarm()
                    {
                        let post = Post {
                            from: who.into(),
                            to: Some("lead".into()),
                            message: format!(
                                "[Progress] Changed {path}. Work is still in progress."
                            ),
                        };
                        self.observer.board_post(who, &post, PostKind::FirstEdit);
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
                if run.lead() && run.mode.is_swarm() {
                    // A full wait already paid the polling backoff. Never
                    // park for another interval before returning control.
                    let empty_poll = results.len() == 1
                        && results[0].name == "board"
                        && !results[0].error
                        && reply.calls[0].args["wait"].as_u64().unwrap_or(0) < LEAD_BOARD_WAIT
                        && run.cursor == cursor_before_tools;
                    quiet_polls = if empty_poll { quiet_polls + 1 } else { 0 };
                }
                history.push(Message::Results(results));
                if run.lead() && run.mode.is_persistent() && remaining > 2 && finish.is_none() {
                    persistence.after_step(self, &run, history).await;
                }
                if stage == Stage::Inspect {
                    stage = Stage::Assign;
                    history.push(Message::User(self.launch_hint().into()));
                }
                if run.lead() && run.mode.is_swarm() && run.board.pool.active() {
                    if reply
                        .calls
                        .iter()
                        .any(|c| matches!(c.name.as_str(), "board" | "post" | "subagent"))
                    {
                        uncoordinated = 0;
                    } else {
                        uncoordinated += 1;
                        if uncoordinated == 4 {
                            history.push(Message::User(format!("[Swarm] {} Check progress and unblock workers before continuing your work.",run.board.pool.status(who))));
                        }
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
            bail!("{who} reached the {} step limit without finishing", limit)
        })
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
        ensure!(
            stage.launching() || !run.board.has_steering(),
            "Skipped delegation due to user steering. Reconsider the pending request."
        );
        let jobs: Vec<Job> = serde_json::from_value(args["tasks"].clone()).map_err(|_| {
            anyhow::anyhow!(
                "subagent requires a tasks array of objects with string fields name and task"
            )
        })?;
        let minimum = stage.minimum_tasks(self.workers);
        ensure!(
            jobs.len() >= minimum,
            "Launch at least {minimum} workers together in one subagent call. Split implementation and tests or investigation and review."
        );
        let mut names = HashSet::new();
        for j in &jobs {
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
