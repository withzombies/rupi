//! The lead and its worker pool are sibling futures. Neither outlives a turn.
//! Launches are queued as data, so dropping the turn drops every worker too.
use super::*;
use futures_util::stream::FuturesUnordered;
use std::collections::{BTreeMap, VecDeque};
use std::sync::Weak;

mod files;
mod workflow;
pub(super) use workflow::Dependencies;

const ROSTER_BYTES: usize = 3500;

enum Roster {
    Assignment,
    Board,
    Launch,
    Lead(String),
}

/// Effects observed by the harness during one assignment. A model may fail
/// during a large generation or ignore its final request for a report.
#[derive(Default)]
pub(super) struct Progress {
    files: Vec<String>,
    pub(super) found_context: bool,
    // Rewriting identical content mustn't renew a blocked search forever.
    // Keep counting new edits even beyond the six paths in the report.
    recent_changes: persistent::Recent,
    pub(super) changes: usize,
    shell: Option<String>,
    interruptions: usize,
    latest_interruption: String,
}
impl Progress {
    pub(super) fn has_project_edits(&self) -> bool {
        !self.files.is_empty()
    }

    pub(super) fn swarm_report_hint(&self) -> Message {
        let mut hint = String::from(
            "[rupi] No tools remain. Report the whole turn across all assignments. Include verified results and unfinished work.",
        );
        if !self.files.is_empty() {
            hint.push_str(&format!(
                " Successful write or edit calls across the team touched these paths (up to six): {}. Check each worker's scope. Files may have changed again.",
                json!(self.files)
            ));
        }
        Message::User(hint)
    }

    pub(super) fn interrupted(&mut self, stop: &tools::ShellInterrupted) {
        self.interruptions += 1;
        self.latest_interruption = stop.summary();
    }

    fn annotate(&self, report: &mut String) {
        if self.interruptions > 0 {
            let noun = if self.interruptions == 1 {
                "shell"
            } else {
                "shells"
            };
            report.push_str(&format!(
                "\n[Rupi observed {} interrupted {noun} · latest {}. Check what later verification covered.]",
                self.interruptions, self.latest_interruption
            ));
        }
    }

    // A tool-free final report changes the request prefix. Reprocessing an
    // entire implementation can take longer than the report itself. Excerpt
    // read results only for a writer, preserving calls verbatim plus all
    // checks, errors, instructions and posts. A follow-up still gets the
    // original history.
    pub(super) fn report_input(&self, history: &[Message]) -> Option<Vec<Message>> {
        if self.files.is_empty() {
            return None;
        }
        let mut saved = 0;
        let mut report = Vec::with_capacity(history.len() + 1);
        report.extend_from_slice(history);
        for message in &mut report {
            match message {
                Message::Assistant(reply) => {
                    saved += std::mem::take(&mut reply.reasoning).len();
                    reply.thinking = Default::default();
                }
                Message::Results(results) => {
                    for r in results {
                        if !r.error && matches!(r.name.as_str(), "read" | "ls" | "find" | "grep") {
                            saved += excerpt(&mut r.content);
                        }
                    }
                }
                _ => (),
            }
        }
        // Only excerpt when it saves enough. An unchanged copy can still
        // hold the final instruction without cloning the conversation again.
        (saved == 0 || saved >= 64 * 1024).then_some(report)
    }

    pub(super) fn record(
        &mut self,
        ws: &Workspace,
        call: &Call,
        result: &ToolResult,
    ) -> Option<String> {
        self.found_context |= !result.error
            && prompt::inspection(call)
            && (call.name == "read" || !result.content.trim().is_empty());
        if call.name == "bash" {
            let command = call.args["command"].as_str()?;
            let status = if result.error {
                "error"
            } else if call.is_background_shell() || result.moved_to_background() {
                "started in background"
            } else {
                "succeeded"
            };
            self.shell = Some(format!("Last bash result ({status}): {}", brief(command)));
        }
        let path = project_change(call, result)?;
        if self.recent_changes.record(call, result) {
            self.changes += 1;
        }
        if self.files.len() >= 6 {
            return None;
        }
        let label = brief(
            &path
                .strip_prefix(ws.root())
                .unwrap_or(path)
                .to_string_lossy(),
        );
        if self.files.contains(&label) {
            return None;
        }
        self.files.push(label.clone());
        (self.files.len() == 1).then_some(label)
    }
    pub(super) fn summary(&self, heading: String) -> String {
        let mut details = vec![heading];
        if !self.files.is_empty() {
            details.push(format!(
                "File changes before failure (up to six): {}",
                self.files.join(", ")
            ));
        }
        if let Some(shell) = &self.shell {
            details.push(shell.clone());
        }
        details.join("\n")
    }
}

// File tools only succeed in the shared workspace or an explicit grant.
pub(super) fn project_change<'a>(
    call: &'a Call,
    result: &ToolResult,
) -> Option<&'a std::path::Path> {
    if !result.changed_file() {
        return None;
    }
    call.args["path"].as_str().map(std::path::Path::new)
}

fn excerpt(text: &mut String) -> usize {
    if text.len() <= 4096 {
        return 0;
    }
    let before = text.len();
    let (head, tail) = crate::context::edges(text, 2048);
    let preview = json!({
        "result_bytes":before,
        "report_preview_start": head,
        "report_preview_end": tail,
    })
    .to_string();
    if preview.len() < before {
        *text = preview;
    }
    before - text.len()
}

fn brief(s: &str) -> String {
    let mut escaped = s.escape_debug();
    let mut out: String = escaped.by_ref().take(180).collect();
    if escaped.next().is_some() {
        out.push('…');
    }
    out
}

#[derive(Default)]
pub(super) struct Inbox {
    pending: Mutex<Pending>,
    cancellations: Mutex<HashMap<String, tokio::sync::oneshot::Sender<()>>>,
    steering: tokio::sync::Notify,
    wake: tokio::sync::Notify,
}
struct Steer {
    text: String,
    context: BoxFuture<'static, Vec<String>>,
    received: tokio::sync::oneshot::Sender<()>,
}
#[derive(Default)]
struct Pending {
    messages: Vec<Steer>,
    posts: Vec<Post>,
    closed: bool,
}

/// Input for one turn. Create it before spawning the agent so an editor
/// can send corrections immediately, even before the first poll. Dropping
/// the inbox or ending the turn closes every sender.
#[derive(Default)]
pub struct LeadInbox(pub(super) Arc<Inbox>);
impl LeadInbox {
    pub fn sender(&self) -> LeadInput {
        LeadInput(Arc::downgrade(&self.0))
    }
}

/// Send user messages to the main conversation between steps of one turn.
#[derive(Clone)]
pub struct LeadInput(Weak<Inbox>);
impl LeadInput {
    pub fn send(&self, message: &str) -> Result<()> {
        self.send_with_context(message, std::future::ready(Vec::new()))
    }

    /// Reserve the message's place immediately. Resolve any user-provided
    /// context (for example a running shell command) before the next request.
    pub fn send_with_context(
        &self,
        message: &str,
        context: impl Future<Output = Vec<String>> + Send + 'static,
    ) -> Result<()> {
        self.send_tracked(message, context).map(drop)
    }
    /// Acknowledge the batch once all staged context is ready for inference.
    pub fn send_tracked(
        &self,
        message: &str,
        context: impl Future<Output = Vec<String>> + Send + 'static,
    ) -> Result<tokio::sync::oneshot::Receiver<()>> {
        ensure!(!message.trim().is_empty(), "empty message");
        let inbox = self
            .0
            .upgrade()
            .ok_or_else(|| anyhow::anyhow!("turn ended"))?;
        let mut pending = inbox.pending.lock().unwrap();
        ensure!(!pending.closed, "turn is finishing");
        ensure!(pending.messages.len() < 16, "message queue full");
        let (received, receipt) = tokio::sync::oneshot::channel();
        pending.messages.push(Steer {
            text: message.into(),
            context: Box::pin(context),
            received,
        });
        inbox.steering.notify_waiters();
        inbox.wake.notify_one();
        Ok(receipt)
    }
}

/// A bounded input for a single swarm turn, provided via [Event::Swarm].
/// Posts are delivered between model steps. Dropping this handle leaves the
/// team running. Closing the turn invalidates every copy.
#[derive(Clone)]
pub struct SwarmInput(Weak<Inbox>);
impl SwarmInput {
    /// Interrupt only the currently active assignment with this name. A
    /// later reuse gets its own sender, never a stale cancellation.
    pub fn cancel(&self, name: &str) -> Result<()> {
        let inbox = self.0.upgrade().context("swarm ended")?;
        let tx = inbox
            .cancellations
            .lock()
            .unwrap()
            .remove(name)
            .context("worker is not active")?;
        tx.send(())
            .map_err(|_| anyhow::anyhow!("assignment already ended"))
    }

    pub fn post(&self, to: Option<&str>, message: &str) -> Result<()> {
        ensure!(
            !message.trim().is_empty() && message.len() <= 4096,
            "expected a post of 1–4096 bytes"
        );
        let inbox = self
            .0
            .upgrade()
            .ok_or_else(|| anyhow::anyhow!("swarm ended"))?;
        let mut pending = inbox.pending.lock().unwrap();
        ensure!(!pending.closed, "swarm is giving its final report");
        ensure!(pending.posts.len() < 16, "swarm message queue full");
        pending.posts.push(Post {
            from: "you".into(),
            to: to.map(str::to_owned),
            message: message.into(),
        });
        inbox.wake.notify_one();
        Ok(())
    }
}
impl Board {
    // The roster is idle and the inbox sealed before the last request. A
    // model can still hallucinate a tool here. Never journal it as executed
    // or let it erase the work the whole team just finished.
    pub(super) fn final_report(
        &self,
        mode: Mode,
        history: &mut Vec<Message>,
        reply: Result<Reply>,
    ) -> Result<Reply> {
        let cause = match reply {
            Ok(r) if !r.calls.is_empty() => {
                anyhow::anyhow!("unexpected tool calls on the final step. None were run")
            }
            Ok(r) if r.text.trim().is_empty() => anyhow::anyhow!("empty final report"),
            Ok(r) => return Ok(r),
            Err(e) => e,
        };
        let (heading, reason) = if mode.is_swarm() {
            ("Swarm incomplete", "swarm final report failed")
        } else {
            (
                "Persistent work incomplete",
                "persistent final report failed",
            )
        };
        let message = format!("{heading}. The lead could not give a final report.");
        Err(cause.context(self.partial_answer(history, &message, reason)))
    }

    pub(super) fn partial_answer(
        &self,
        history: &mut Vec<Message>,
        heading: &str,
        reason: &'static str,
    ) -> PartialAnswer {
        let mut answer = self.progress.lock().unwrap().summary(heading.into());
        if self.pool.active() {
            answer.push_str(&format!(
                "\nWorker status at interruption: {}",
                self.pool.status("lead")
            ));
        }
        for todo in self
            .todos
            .lock()
            .unwrap()
            .iter()
            .filter(|t| t.status != Status::Completed)
            .take(6)
        {
            answer.push_str(&format!("\nOpen task: {}", brief(&todo.step)));
        }
        history.push(Message::Assistant(Reply {
            text: answer.clone(),
            ..Default::default()
        }));
        PartialAnswer { answer, reason }
    }

    pub(super) fn has_messages(&self) -> bool {
        self.pending_message().is_some()
    }
    pub(super) fn pending_message(&self) -> Option<&'static str> {
        let pending = self.inbox.pending.lock().unwrap();
        if !pending.messages.is_empty() {
            Some("New user message")
        } else if self.decision.ready() {
            Some("Question answered")
        } else if !pending.closed && self.jobs.pending("lead") {
            Some("Background shell finished")
        } else {
            None
        }
    }
    // Steering and accepting a batch have one ordering point. Neither
    // the inbox nor the pool guard is held while workers run.
    pub(super) fn accept_jobs(&self, jobs: Vec<Job>, mode: Mode) -> Result<String> {
        let pending = self.inbox.pending.lock().unwrap();
        ensure!(
            pending.messages.is_empty(),
            "Skipped delegation due to user steering. Reconsider the pending request."
        );
        self.pool.submit(jobs, mode)
    }
    pub(super) fn has_steering(&self) -> bool {
        !self.inbox.pending.lock().unwrap().messages.is_empty()
    }
    pub(super) async fn steering(&self) {
        let wake = self.inbox.steering.notified();
        if self.inbox.pending.lock().unwrap().messages.is_empty() {
            wake.await
        }
    }
    pub(super) async fn append_messages(
        &self,
        history: &mut Vec<Message>,
        input: &mut overflow::TurnInput,
        last: bool,
        observer: &dyn Observer,
    ) {
        let mut receipts: Vec<tokio::sync::oneshot::Sender<()>> = vec![];
        loop {
            let messages = {
                let mut pending = self.inbox.pending.lock().unwrap();
                pending.closed |= last;
                if pending.messages.is_empty() {
                    for receipt in receipts {
                        let _ = receipt.send(());
                    }
                    return;
                }
                std::mem::take(&mut pending.messages)
            };
            // Later input may arrive while a user's command is running.
            // Drain it too before the lead starts its next request.
            for Steer {
                text: message,
                context,
                received,
            } in messages
            {
                receipts.push(received);
                history.extend(context.await.into_iter().map(Message::User));
                observer.admitted(&message);
                input.steer(history, message);
            }
        }
    }
    pub(super) fn input(&self) -> SwarmInput {
        SwarmInput(Arc::downgrade(&self.inbox))
    }
    pub(super) async fn receive(&self, agent: &Agent) {
        loop {
            self.inbox.wake.notified().await;
            if self.has_messages() {
                self.wake.notify_waiters();
            }
            self.deliver(agent, false);
        }
    }
    // The model future can complete before the input future gets polled.
    // Synchronize the last delivery with senders before accepting an answer.
    pub(super) fn seal_if_empty(&self) -> bool {
        let mut pending = self.inbox.pending.lock().unwrap();
        if pending.posts.is_empty() && pending.messages.is_empty() {
            pending.closed = true;
        }
        pending.closed
    }
    // The lead reads all posts. An idle worker keeps its board cursor and
    // will read direct messages on reassignment, without a second queue.
    pub(super) fn publish(&self, agent: &Agent, post: Post) -> Result<String> {
        let mut receipt = "Posted".to_owned();
        if let Some(name) = &post.to
            && name != "lead"
        {
            let state = self.pool.state.lock().unwrap();
            if !state.active.contains_key(name) {
                if !state.idle.contains_key(name) {
                    ensure!(
                        state.remaining.get(name) != Some(&0),
                        "{name} exhausted its step limit for this turn. Send the message to @lead."
                    );
                    let advice = match post.from.as_str() {
                        "lead" => "Use subagent to assign a new worker first.",
                        "you" => "Send the message to @lead.",
                        _ => "Check board for earlier messages or ask the lead.",
                    };
                    bail!("Unknown swarm member {name}. {advice}");
                }
                receipt = format!(
                    "Posted. The lead can see this now. {name} is idle and will see it if reassigned."
                );
            }
        }
        self.publish_parts(
            agent,
            &post.from,
            post.to.as_deref(),
            &post.message,
            PostKind::Update,
        );
        Ok(receipt)
    }

    // Keep each part smaller than a board page. Validate the recipient once
    // before delivery so a long update cannot become a partial broadcast.
    fn publish_parts(
        &self,
        agent: &Agent,
        from: &str,
        to: Option<&str>,
        mut rest: &str,
        kind: PostKind,
    ) {
        while !rest.is_empty() {
            let (message, tail) = rest.split_at(rest.floor_char_boundary(32 * 1024));
            let post = Post {
                from: from.into(),
                to: to.map(str::to_owned),
                message: message.into(),
            };
            agent.observer.board_post(from, &post, kind);
            self.post(post);
            rest = tail;
        }
    }

    pub(super) fn deliver(&self, agent: &Agent, close: bool) {
        let posts = {
            let mut pending = self.inbox.pending.lock().unwrap();
            pending.closed |= close;
            std::mem::take(&mut pending.posts)
        };
        for p in posts {
            if let Err(e) = self.publish(agent, p) {
                agent.observer.event("you", Event::Error(&e.to_string()));
            }
        }
    }
}

impl Run<'_> {
    // A peer can send the answer before a worker calls board, or the lead
    // can post a reminder immediately afterwards. Keep a small, explicitly
    // labelled recap without replaying old messages as unread ones.
    pub(super) async fn check_board(&mut self, mut wait: u64, observer: &dyn Observer) -> String {
        let mut recent = Vec::new();
        if !self.lead() {
            let posts = self.board.posts.lock().unwrap();
            for (i, p) in posts[..self.cursor].iter().enumerate().rev() {
                if p.to.as_deref() != Some(self.who) || p.from == self.who {
                    continue;
                }
                if i >= self.last_check {
                    wait = 0;
                }
                recent.push(format!("#{} {}: {}", i + 1, p.heading(), p.message));
                if recent.len() == 4 {
                    break;
                }
            }
        }
        let posts = self
            .board
            .wait(self.who, &mut self.cursor, wait, observer)
            .await;
        self.last_check = self.cursor;
        let mut result = format!("{}\n{posts}", self.board.pool.board_status(self.who));
        if !recent.is_empty() {
            recent.reverse();
            let recap = format!(
                "\nRecent direct messages (already delivered):\n{}",
                recent.join("\n")
            );
            if result.len() + recap.len() <= MAX {
                result.push_str(&recap);
            }
        }
        result
    }
}

#[derive(Default)]
pub(super) struct Pool {
    limit: usize,
    checkouts: tokio::sync::Mutex<HashMap<String, Workspace>>,
    state: Mutex<State>,
    launch: tokio::sync::Notify,
    pub owners: Owners,
}

struct Batch {
    team: String,
    report_limit: usize,
    prefill: Option<Prefill>,
}

// A later batch can have different shared instructions even in the same
// project. Only output from this batch's first fresh worker releases it.
pub(super) struct Prefill {
    first: String,
    until: tokio::time::Instant,
    ready: tokio::sync::watch::Sender<bool>,
}

impl Prefill {
    async fn wait(&self, who: &str) {
        if who != self.first && !*self.ready.borrow() {
            let mut ready = self.ready.subscribe();
            // One shared deadline, including any time spent waiting for an
            // HTTP permit or for a provider that buffers its first reply.
            let _ = tokio::time::timeout_at(self.until, ready.wait_for(|&done| done)).await;
        }
    }

    fn release(&self, who: &str) {
        if who == self.first && !*self.ready.borrow() {
            self.ready.send_replace(true);
        }
    }
}

#[derive(Default)]
struct State {
    active: BTreeMap<String, Activity>,
    jobs: VecDeque<Job>,
    waiting: VecDeque<Job>,
    claims: HashMap<PathBuf, String>,
    reports: Vec<String>,
    idle: HashMap<String, (Vec<Message>, usize)>,
    remaining: HashMap<String, usize>,
    first_batch: usize,
    completed: usize,
    next_check: usize,
    files: files::Recent,
}
impl State {
    // A swarm cannot have the separate reviewed-mode supervisor. Keep that
    // reserved identity out of the transcript without regenerating a whole
    // batch for a single literal "review" label. Never resume another owner.
    fn recover_reviewer(&self, jobs: &mut [Job]) -> Result<bool> {
        const NAME: &str = "batch-review";
        let Some(reviewer) = jobs
            .iter_mut()
            .find(|j| j.name == "review" && j.reuse_for.is_none())
        else {
            return Ok(false);
        };
        ensure!(
            !self.reserved(NAME)
                && !self.remaining.contains_key(NAME)
                && !self.idle.contains_key(NAME),
            "Choose a fresh reviewer name. Both review and batch-review are reserved."
        );
        reviewer.name = NAME.into();
        for job in jobs {
            for parent in &mut job.flow.after {
                ensure!(
                    parent != NAME,
                    "Choose a unique reviewer name and use that exact name in after."
                );
                if parent == "review" {
                    *parent = NAME.into();
                }
            }
        }
        Ok(true)
    }

    fn validate_jobs(&self, jobs: &mut [Job]) -> Result<()> {
        let mut names = HashSet::new();
        for (i, job) in jobs.iter_mut().enumerate() {
            // Recover a label such as "response review" without accidentally
            // resuming another worker's history, checkout or step budget.
            if job.name.contains(' ') && job.name.len() <= 48 {
                job.name = job
                    .name
                    .split(' ')
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join("-");
                ensure!(
                    !self.reserved(&job.name)
                        && !self.idle.contains_key(&job.name)
                        && !self.remaining.contains_key(&job.name),
                    "tasks[{i}] would match an existing worker after replacing spaces. Use its exact name to resume it or choose a unique name."
                );
            }
            ensure!(
                !job.task.trim().is_empty()
                    && !job.name.is_empty()
                    && job.name.len() <= 48
                    && !matches!(job.name.as_str(), "lead" | "review" | "you" | "all")
                    && job.name.chars().all(worker_name_char)
                    && names.insert(&job.name),
                "Check tasks[{i}]. Use unique worker names (1–48 ASCII letters, digits, - or _) and nonempty tasks. The names lead, review, you and all are reserved."
            )
        }
        Ok(())
    }

    fn start_job(&mut self, j: Job) {
        let mut task = j.task.split_whitespace().collect::<Vec<_>>().join(" ");
        if task.len() > 100 {
            task.truncate(task.floor_char_boundary(100));
            task.push('…');
        }
        self.active.insert(
            j.name.clone(),
            Activity {
                task,
                predates_edit: false,
                tool: String::new(),
                generating: false,
                preparing: None,
                since: tokio::time::Instant::now(),
            },
        );
        self.jobs.push_back(j);
    }

    fn reserved(&self, name: &str) -> bool {
        self.active.contains_key(name) || self.waiting.iter().any(|j| j.name == name)
    }
    fn finish_assignment(&mut self, name: &str) {
        if self.active.remove(name).is_some_and(|a| !a.predates_edit) {
            self.completed += 1;
        }
    }

    fn available(&self, limit: usize) -> usize {
        limit.saturating_sub(self.active.len())
    }
    // A queued follow-up is active immediately. Its previous conversation
    // stays in idle until the worker future first runs.
    fn idle_names(&self) -> impl Iterator<Item = &str> {
        self.idle
            .keys()
            .filter(|name| !self.reserved(name))
            .map(String::as_str)
    }
}
struct Activity {
    task: String,
    predates_edit: bool,
    tool: String,
    generating: bool,
    preparing: Option<String>,
    since: tokio::time::Instant,
}
impl Activity {
    fn progress(&self) -> String {
        let seconds = self.since.elapsed().as_secs();
        if let Some(what) = &self.preparing {
            format!("preparing {what} · {seconds}s")
        } else if self.generating {
            if self.tool.is_empty() {
                format!("generating {seconds}s")
            } else {
                format!("generating {seconds}s after {}", self.tool)
            }
        } else if self.tool.is_empty() {
            "queued".to_string()
        } else {
            format!("{} {seconds}s", self.tool)
        }
    }
}
impl Pool {
    // A long generation has no tool events. Give the lead enough liveness
    // information to distinguish it from a failed or idle worker.
    pub fn activity(&self, name: &str, tool: Option<&str>) {
        if let Some(active) = self.state.lock().unwrap().active.get_mut(name) {
            active.since = tokio::time::Instant::now();
            active.generating = tool.is_none();
            active.preparing = None;
            if let Some(tool) = tool {
                active.tool = tool.chars().take(48).collect();
            }
        }
    }

    pub fn remaining(&self, who: &str, limit: usize) -> usize {
        self.state
            .lock()
            .unwrap()
            .remaining
            .get(who)
            .copied()
            .unwrap_or(limit)
    }
    pub fn spend(&self, who: &str, remaining: usize) {
        self.state
            .lock()
            .unwrap()
            .remaining
            .insert(who.to_owned(), remaining);
    }
    pub fn is_active(&self, name: &str) -> bool {
        self.state.lock().unwrap().active.contains_key(name)
    }
    pub fn new(limit: usize) -> Self {
        Self {
            limit,
            ..Self::default()
        }
    }
    fn slots(&self, state: &State) -> String {
        format!("Worker slots available: {}.", state.available(self.limit))
    }
    pub fn active(&self) -> bool {
        !self.state.lock().unwrap().active.is_empty()
    }
    pub fn active_names(&self) -> Vec<String> {
        let mut names: Vec<_> = self.state.lock().unwrap().active.keys().cloned().collect();
        names.sort();
        names
    }
    pub fn has_idle(&self) -> bool {
        self.state.lock().unwrap().idle_names().next().is_some()
    }
    // Allow a verification round after a change. Older assignments, including
    // the writer itself, may still be running when the change is observed.
    pub fn project_changed(&self) {
        let mut state = self.state.lock().unwrap();
        for worker in state.active.values_mut() {
            worker.predates_edit = true;
        }
        state.completed = 0;
        state.first_batch = 0;
        state.next_check = 3;
    }
    // A single batch can contain many independent checks. Space reminders
    // out if the team is still investigating or the request is review-only.
    pub fn take_progress_check(&self) -> Option<usize> {
        let mut state = self.state.lock().unwrap();
        if state.completed <= state.first_batch || state.completed < state.next_check {
            return None;
        }
        state.next_check = state.completed.saturating_mul(2);
        Some(state.completed)
    }
    pub fn status(&self, who: &str) -> String {
        self.render_status(who, false)
    }
    pub fn board_status(&self, who: &str) -> String {
        self.render_status(who, true)
    }
    fn render_status(&self, who: &str, coordinating: bool) -> String {
        let state = self.state.lock().unwrap();
        let view = if who == "lead" {
            let mut slots = self.slots(&state);
            if coordinating && !state.active.is_empty() && state.available(self.limit) > 0 {
                slots.push_str(
                    " Reuse idle owners or assign unowned work within scope before waiting.",
                );
            }
            Roster::Lead(slots)
        } else {
            Roster::Board
        };
        Self::roster(&state, view)
    }
    fn roster(state: &State, view: Roster) -> String {
        let mut idle = state.idle_names().collect::<Vec<_>>();
        idle.sort();
        let prefix = match &view {
            Roster::Lead(notice) => format!("{notice} "),
            _ => String::new(),
        };
        let idle = idle.join(", ");
        let roster = |describe: fn(&str, &Activity) -> String| {
            let active = state
                .active
                .iter()
                .map(|(name, activity)| describe(name, activity))
                .collect::<Vec<_>>()
                .join(", ");
            let mut status = format!("{prefix}Active: [{active}]. Idle: [{idle}].");
            if !state.waiting.is_empty() {
                let waiting = state
                    .waiting
                    .iter()
                    .map(|j| j.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                status.push_str(&format!(" Waiting: [{waiting}]."));
            }
            status
        };
        // The lead already has the tasks in its launch calls. Keep live
        // activity in updates without repeating every assignment on each poll.
        let progress = || roster(|name, a| format!("{name} ({})", a.progress()));
        let mut status = match view {
            Roster::Assignment => roster(|name, _| name.to_owned()),
            Roster::Lead(_) => progress(),
            Roster::Launch | Roster::Board => {
                let details = roster(|name, a| format!("{name} ({} · {})", a.task, a.progress()));
                if details.len() > ROSTER_BYTES {
                    progress()
                } else {
                    details
                }
            }
        };
        if status.len() > ROSTER_BYTES {
            status = roster(|name, _| name.to_owned());
        }
        if matches!(view, Roster::Launch | Roster::Lead(_)) {
            state.suggest_workers(&mut status);
        }
        if status.len() > ROSTER_BYTES {
            status.truncate(status.floor_char_boundary(ROSTER_BYTES - "…".len()));
            status.push('…');
        }
        status
    }
    pub fn submit(&self, mut jobs: Vec<Job>, mode: Mode) -> Result<String> {
        let mut state = self.state.lock().unwrap();
        // A queued consumer needs a bounded place in the graph, but reserves
        // a model stream only when all its prerequisites have arrived.
        let ready = jobs.iter().filter(|j| j.flow.ready()).count();
        ensure!(
            jobs.len() <= self.limit && ready <= state.available(self.limit),
            "worker limit {}. {} No assignments started. Reduce the batch or wait for a report.",
            self.limit,
            self.slots(&state)
        );
        let renamed = mode.is_swarm() && state.recover_reviewer(&mut jobs)?;
        state.validate_jobs(&mut jobs)?;
        let routes = if jobs.iter().any(|j| !j.flow.empty()) {
            // Never substitute a name in a workflow. An independent output
            // owner may redundantly refer to its own previous edit.
            let independent = jobs.len() == ready;
            ensure!(
                jobs.iter().all(|job| match &job.reuse_for {
                    None => true,
                    Some(file) =>
                        independent && job.flow.uses_files() && state.idle_editor(&job.name, file),
                }),
                "Use exact names with workflow dependencies. Omit reuse_for in this batch."
            );
            ensure!(
                state.waiting.len() + (jobs.len() - ready) <= self.limit,
                "Too many waiting assignments. Let the current graph advance."
            );
            Vec::new()
        } else {
            state.reuse_workers(&mut jobs)?
        };
        for job in &jobs {
            ensure!(
                state.remaining.get(&job.name) != Some(&0),
                "{} exhausted its step limit for this turn",
                job.name
            );
            ensure!(!state.reserved(&job.name), "{} is already active", job.name);
        }
        state.prepare_workflow(&mut jobs)?;
        if state.first_batch == 0 {
            state.first_batch = jobs.len();
        }
        let names = state.enqueue(jobs, self.limit);
        let names = names.join(", ");
        // Use the same locked snapshot that accepted the whole batch.
        // Later board updates and reports carry fresh counts without
        // repeating the invitation to delegate on every model step.
        let available = state.available(self.limit);
        let capacity = if available == 0 {
            self.slots(&state)
        } else {
            let unit = if available == 1 { "worker" } else { "workers" };
            let next = if mode.is_swarm() {
                "Use as many as possible on independent work before waiting. For permitted changes, use subagent now for unowned code and tests while reviews run. Respect the user's scope and limits. Give each file and check one owner."
            } else {
                "Use subagent for other independent work before waiting. Respect the user's scope and limits. Leave slots free if tasks overlap or depend on active work."
            };
            format!("You can start {available} more {unit}. {next}")
        };
        let result = if mode.is_swarm() {
            let rename = if renamed {
                " Renamed review → batch-review. Use batch-review for posts and follow-ups."
            } else {
                ""
            };
            let reused = if routes.is_empty() {
                String::new()
            } else {
                format!(
                    " reuse_for kept file context (requested → running). {}. Send posts to the running names.",
                    routes.join(", ")
                )
            };
            format!(
                "Started {names}.{rename}{reused} {} Share decisions via post. Reuse idle owners for gaps. Skip repeat reviews unless requested or justified by new evidence. Do independent work before waiting on a dependency. Verify the integrated result yourself. {capacity}",
                Self::roster(&state, Roster::Launch)
            )
        } else {
            format!(
                "Started {names}. {capacity} Continue independent work. Reports arrive automatically."
            )
        };
        drop(state);
        self.launch.notify_one();
        Ok(result)
    }
    // For ordinary delegation publish a report and
    // retire its worker under the same lock so the lead cannot finish early.
    pub fn pending(&self) -> bool {
        let state = self.state.lock().unwrap();
        !state.active.is_empty() || !state.reports.is_empty()
    }
    pub(super) fn has_reports(&self) -> bool {
        !self.state.lock().unwrap().reports.is_empty()
    }
    pub async fn wait_for_report(&self, board: &Board, observer: &dyn Observer) {
        let mut announced = false;
        loop {
            let wake = board.wake.notified();
            let ready = {
                let state = self.state.lock().unwrap();
                state.active.is_empty() || !state.reports.is_empty()
            };
            if ready || board.decision.ready() {
                return;
            }
            if !announced {
                observer.phase("lead", RunPhase::WaitingForWorkers);
                announced = true;
            }
            tokio::select! {
                _ = wake => (),
                _ = board.steering() => return,
                _ = board.jobs.completion("lead") => return,
            }
        }
    }
    pub fn take_reports(&self) -> Option<(usize, String)> {
        let mut state = self.state.lock().unwrap();
        if state.reports.is_empty() {
            return None;
        }
        let mut reports = std::mem::take(&mut state.reports);
        let count = reports.len();
        if !state.active.is_empty() {
            let active = state.active.keys().cloned().collect::<Vec<_>>().join(", ");
            reports.push(format!(
                "Still running: {active}. More reports will arrive automatically."
            ));
        }
        reports.push(self.slots(&state));
        Some((count, reports.join("\n")))
    }
    // Snapshot names once per batch, before a fast sibling can finish.
    fn take_jobs(&self, mode: Mode) -> (VecDeque<Job>, String) {
        let mut state = self.state.lock().unwrap();
        let queued = std::mem::take(&mut state.jobs);
        let team = if queued.is_empty() {
            String::new()
        } else if mode.is_swarm() {
            Self::roster(&state, Roster::Assignment)
        } else {
            let names = queued.iter().map(|j| j.name.as_str()).collect::<Vec<_>>();
            format!("lead, {}", names.join(", "))
        };
        (queued, team)
    }
    fn prefill(
        &self,
        agent: &Agent,
        board: &Board,
        jobs: &VecDeque<Job>,
        opening: bool,
    ) -> Option<Prefill> {
        if jobs.len() < 2
            || agent.worker_worktrees
            || (!opening && !agent.worker_roster_boundary(board))
        {
            return None;
        }
        // Returning workers already have private histories. Neither count
        // them towards the threshold nor wait for them to start generating.
        let (first, count) = {
            let state = self.state.lock().unwrap();
            let mut fresh = jobs.iter().filter(|j| {
                state
                    .idle
                    .get(&j.name)
                    .is_none_or(|(history, _)| history.is_empty())
            });
            (fresh.next()?, 1 + fresh.count())
        };
        if count < 2 {
            return None;
        }
        let timeout = if !board.project_context.is_empty() {
            agent.model.worker_project_prefill_timeout(count)
        } else if first.shared.is_some() && jobs.iter().all(|j| j.shared == first.shared) {
            agent.model.worker_prefill_timeout(count)
        } else {
            return None;
        };
        (!timeout.is_zero()).then(|| Prefill {
            first: first.name.clone(),
            until: tokio::time::Instant::now() + timeout,
            ready: tokio::sync::watch::channel(false).0,
        })
    }
    pub async fn drive(&self, agent: &Agent, board: &Board, mode: Mode) {
        let mut running = FuturesUnordered::new();
        let mut opening = true;
        loop {
            let (queued, mut team) = self.take_jobs(mode);
            if !queued.is_empty() {
                // Share one observation with the first batch only. Once
                // workers start, any of them can change the workspace.
                if opening
                    && !agent.worker_worktrees
                    && mode.is_swarm()
                    && board.project_context.is_empty()
                    && agent.current_access() != Access::Read
                {
                    let ws = agent.workspace.clone();
                    if tokio::task::spawn_blocking(move || ws.root_is_empty())
                        .await
                        .unwrap_or(false)
                    {
                        team = format!(
                            "{team}\nThe project root was empty at launch. For assigned new files, call write directly. Only read a teammate's file for a dependency or requested review."
                        );
                    }
                }
                let batch = Arc::new(Batch {
                    team,
                    report_limit: (MAX / queued.len()).saturating_sub(1),
                    prefill: self.prefill(agent, board, &queued, opening),
                });
                opening = false;
                for job in queued {
                    running.push(self.worker(agent, board, job, mode, batch.clone()))
                }
            }
            tokio::select! {
                _=self.launch.notified()=>(),
                _=running.next(),if !running.is_empty()=>(),
            }
        }
    }
    async fn checkout(&self, agent: &Agent, name: &str) -> Result<Agent> {
        // Serialize Git metadata updates, then let the workers run independently.
        let mut checkouts = self.checkouts.lock().await;
        let mut worker = agent.clone();
        if let Some(ws) = checkouts.get(name) {
            worker.workspace = ws.clone();
        } else {
            let base = agent.workspace.clone();
            let stamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_nanos();
            let branch = format!("rupi-{stamp:x}-{name}");
            let ws = tokio::task::spawn_blocking(move || base.worktree(&branch)).await??;
            checkouts.insert(name.into(), ws.clone());
            worker.workspace = ws;
        }
        Ok(worker)
    }

    async fn worker(&self, agent: &Agent, board: &Board, job: Job, mode: Mode, batch: Arc<Batch>) {
        let name = job.name;
        let (mut history, cursor) = self
            .state
            .lock()
            .unwrap()
            .idle
            .remove(&name)
            .unwrap_or_default();
        let team = &batch.team;
        let prefill = batch.prefill.as_ref().filter(|_| history.is_empty());
        let (cancel, cancelled) = tokio::sync::oneshot::channel();
        board
            .inbox
            .cancellations
            .lock()
            .unwrap()
            .insert(name.clone(), cancel);
        // Keep the task first in activity views. Retry tracking must
        // distinguish identical tasks given different batch instructions.
        let shared = if let Some(shared) = job.shared {
            agent.observer.event(
                &name,
                Event::Start(&format!("{}\n\n[Shared instructions]\n{shared}", job.task)),
            );
            format!("[Shared instructions]\n{shared}")
        } else {
            agent.observer.event(&name, Event::Start(&job.task));
            String::new()
        };
        let task = if shared.is_empty() {
            job.task
        } else {
            format!("[Your assignment]\n{}", job.task)
        };
        // Nemo merges adjacent user messages. Its template checkpoints the
        // roster separately. Only Rupi's names go in that assistant message.
        // attach_project prepends the reference to the first user message.
        let assignment = if history.is_empty() && agent.worker_roster_boundary(board) {
            history.push(Message::User(shared));
            history.push(Message::Assistant(Reply {
                text: format!("[Team] {team}"),
                ..Default::default()
            }));
            task
        } else {
            let prefix = if shared.is_empty() {
                shared
            } else {
                format!("{shared}\n\n")
            };
            format!("{prefix}{task}\n\n[Team] {team}")
        };
        history.push(Message::User(format!(
            "{assignment}\nYour worker name is {name}."
        )));
        let mut progress = Progress::default();
        let run = Run {
            progress: Some(&mut progress),
            prefill,
            owners: Some(&self.owners),
            handoffs: HashSet::new(),
            who: &name,
            mode,
            board,
            cursor,
            last_check: cursor,
        };
        let mut location = None;
        let result = tokio::select! {
            biased;
            _ = cancelled => None,
            result=async {
                if let Some(prefill) = prefill {
                    prefill.wait(&name).await;
                }
                if agent.worker_worktrees {
                    let isolated=self.checkout(agent,&name).await?;
                    let path=isolated.workspace.root().display().to_string();
                    agent.observer.event(&name,Event::Next(&format!("Working in {path}")));
                    location=Some(path);
                    isolated.turn(run,&mut history).await
                } else {
                    agent.turn(run,&mut history).await
                }
            } => Some(result),
        };
        if let Some(prefill) = prefill {
            // Also release on cancellation, errors or a response without deltas.
            prefill.release(&name);
        }
        board.inbox.cancellations.lock().unwrap().remove(&name);
        let stopped = board.jobs.end_assignment(&name);
        let succeeded = matches!(result, Some(Ok(_)));
        let mut report = match result {
            Some(Ok(text)) if mode.is_swarm() => format!("Report: {text}"),
            Some(Ok(text)) => text,
            None => {
                history.clear();
                let reason = progress.summary("assignment cancelled by user".into());
                agent.observer.event(&name, Event::WorkerCancelled(&reason));
                format!("CANCELLED: {reason}")
            }
            Some(Err(e)) => {
                // Don't replay a failed request with an incomplete tool exchange.
                history.clear();
                agent.worker_failure(&name, e, &progress)
            }
        };
        progress.annotate(&mut report);
        if !stopped.is_empty() {
            report.push_str(&format!(
                "\n[Stopped with the assignment: background shell {}]",
                stopped.join(", ")
            ));
        }
        if let Some(path) = location {
            report =
                format!("[Worker checkout {path} · review and integrate explicitly]\n{report}");
        }
        let cursor = board.posts.lock().unwrap().len();
        {
            let mut state = self.state.lock().unwrap();
            state.finish_assignment(&name);
            if !state.waiting.is_empty() || !state.claims.is_empty() {
                state.resolve(&name, succeeded, &mut report, self.limit);
                if !state.jobs.is_empty() {
                    self.launch.notify_one();
                }
            }
            if mode.is_swarm() {
                let exhausted = state.remaining.get(&name) == Some(&0);
                if history.is_empty() || exhausted {
                    state.files.forget(&name);
                }
                // Keep the explicit budget, but don't offer a worker whose
                // conversation can no longer be resumed this turn.
                if !exhausted {
                    state.idle.insert(name.clone(), (history, cursor));
                }
            } else {
                state.reports.push(crate::context::with_marker(
                    &format!("[{name}] {report}"),
                    batch.report_limit,
                    "\n[report shortened]\n",
                ));
            }
            // A still-running sibling may have read an old version. Release
            // claims together at the boundary between waves of work.
            if state.active.is_empty() {
                self.owners.lock().unwrap().clear();
            }
        }
        if !mode.is_swarm() {
            agent.observer.event(&name, Event::Done);
            board.wake.notify_waiters();
            return;
        }
        board.publish_parts(agent, &name, Some("lead"), &report, PostKind::Report);
        agent.observer.event(&name, Event::Done);
    }
}

/// Forward only inference events. Approval and input go straight to the
/// application's observer in Agent::invoke.
pub(super) struct InferenceEvents<'a> {
    pub board: &'a Board,
    pub agent: &'a Agent,
    pub prefill: Option<&'a Prefill>,
    pub suppress_text: bool,
}
impl Observer for InferenceEvents<'_> {
    fn reserve_request(&self) -> Result<()> {
        self.agent.observer.reserve_request()?;
        self.board.reserve_request(self.agent)
    }
    fn inferred(&self, who: &str, reply: &Reply) {
        self.agent.observer.inferred(who, reply);
    }
    fn phase(&self, who: &str, phase: RunPhase) {
        self.agent.observer.phase(who, phase);
    }

    fn event(&self, who: &str, event: Event<'_>) {
        if let Some(prefill) = self.prefill
            && match &event {
                Event::Delta(text) | Event::Thinking(text) => !text.is_empty(),
                Event::Preparing(p) => p.bytes > 0 || !p.name.is_empty(),
                Event::Usage { .. } => true,
                _ => false,
            }
        {
            prefill.release(who);
        }
        // The UI shows actual launches and the accepted proposal, never
        // provisional text from a discarded reply or a superseded draft.
        if self.suppress_text && matches!(event, Event::Delta(_)) {
            return;
        }
        if let Event::Preparing(p) = &event
            && let Some(active) = self.board.pool.state.lock().unwrap().active.get_mut(who)
        {
            let name = p.name.chars().take(48).collect::<String>();
            active.preparing = Some(format!("{name} ({} B)", p.bytes));
        }
        self.agent.observer.event(who, event);
    }
}

#[cfg(test)]
mod tests;
