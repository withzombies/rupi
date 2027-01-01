//! Conversation-owned shells. Tasks hold a weak reference to the table
//! so dropping a conversation can stop its process groups.
use super::*;
use std::{collections::HashSet, sync::Mutex};
use tokio::{sync::Notify, task::JoinHandle};

const MAX_RUNNING: usize = 16;
const RETAINED_JOBS: usize = 64;
const RETAINED_LOGS: usize = 8;

#[derive(Default)]
pub struct ShellJobs {
    table: Arc<Mutex<Table>>,
    changed: Arc<Notify>,
    // This cursor belongs to the transcript, like the message history itself.
    // An interrupted model turn drops its copy. The terminal and the running
    // commands remain shared across all copies of the conversation.
    delivered: Mutex<HashSet<String>>,
}
impl Clone for ShellJobs {
    fn clone(&self) -> Self {
        Self {
            table: self.table.clone(),
            changed: self.changed.clone(),
            delivered: Mutex::new(self.delivered.lock().unwrap().clone()),
        }
    }
}
pub(super) const LOG_CAP: usize = 4 * 1024 * 1024;
pub(super) type Capture = std::sync::Weak<Mutex<Vec<u8>>>;
#[derive(Default)]
struct Table {
    retain: bool,
    logs: std::collections::VecDeque<(String, Arc<Mutex<Vec<u8>>>)>,
    next: u64,
    jobs: Vec<Job>,
    // One-shot strict reporting outlives the bounded display history.
    evicted_failures: Option<Vec<String>>,
    // Latest unresolved failure of each command. The counter dates them, so
    // a goal can ignore jobs that failed before it started.
    failures: Vec<(u64, String)>,
    failed: u64,
}
/// Lightweight read-only listing. Fetch output for the selected ID with status().
pub struct JobSnapshot {
    pub id: String,
    pub owner: String,
    pub control: ShellControl,
    pub success: Option<bool>,
    pub elapsed: std::time::Duration,
}

struct Job {
    id: String,
    owner: String,
    command: String,
    elapsed: Option<std::time::Duration>,
    control: ShellControl,
    result: Option<Result<String, String>>,
    task: JoinHandle<()>,
    shown: bool,
    // Moved here by Rupi. Its agent asked for the result, so it still counts
    // as that agent's check and never outlives the turn.
    overdue: bool,
}
impl Drop for Job {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl Job {
    /// The lead also receives results for commands the user started.
    fn belongs_to(&self, who: &str) -> bool {
        self.owner == who || (who == "lead" && self.owner == "you")
    }
    /// Ending a server on purpose says nothing about the project. Ending a
    /// check that got stuck leaves it unverified.
    fn dismissed(&self) -> bool {
        !self.overdue && self.control.stopped_by_agent()
    }
    fn report(&self, full: bool) -> String {
        let status = if let Some(result) = &self.result {
            let result = match result {
                Ok(output) => format!("completed · exit 0\n{output}"),
                Err(error) => format!("failed · {error}"),
            };
            if full || result.len() <= 1200 {
                result
            } else {
                format!(
                    "{}\n…{}",
                    result.lines().next().unwrap_or_default(),
                    &result[result.ceil_char_boundary(result.len() - 1100)..]
                )
            }
        } else if self.control.active() {
            let c = &self.control;
            let mut text = format!(
                "running · {}s elapsed · {}",
                c.elapsed().as_secs(),
                c.countdown()
            );
            if full {
                text.push('\n');
                text.push_str(&c.recent());
            }
            text
        } else {
            "stopping".into()
        };
        format!("{} · {} · {status}", self.id, self.control.command())
    }
}
impl Table {
    fn settled(&mut self, command: &str, failed: bool) {
        self.failures.retain(|(_, old)| old != command);
        if failed {
            self.failed += 1;
            self.failures.push((self.failed, command.to_owned()));
        }
    }
    fn index(&self, id: &str) -> Result<usize> {
        self.jobs
            .iter()
            .position(|j| j.id == id)
            .context("unknown background shell ID")
    }
    fn job(&self, id: &str) -> Result<&Job> {
        Ok(&self.jobs[self.index(id)?])
    }
    fn reports(&mut self, mut claim: impl FnMut(&mut Job) -> bool) -> Vec<String> {
        let mut reports = Vec::new();
        for job in &mut self.jobs {
            if job.result.is_some() && claim(job) {
                reports.push(job.report(false));
            }
        }
        reports
    }
    fn running(&self) -> usize {
        self.jobs.iter().filter(|j| j.result.is_none()).count()
    }
    /// A foreground capture and a background job share the same namespace.
    /// Evicting a log must never free its ID or discard the job's outcome.
    fn register(&mut self, control: &ShellControl) -> String {
        self.next += 1;
        let id = format!("#{}", self.next);
        if self.retain {
            let log = Arc::new(Mutex::new(Vec::new()));
            control.capture(Arc::downgrade(&log));
            if self.logs.len() >= RETAINED_LOGS {
                self.logs.pop_front();
            }
            self.logs.push_back((id.clone(), log));
        }
        id
    }
}
pub(crate) enum Foreground {
    Finished {
        result: Result<String>,
        log: Option<String>,
        launched: bool,
    },
    /// The job ID, and whether it moved because it ran for too long.
    Moved(String, bool),
}

impl ShellJobs {
    pub fn retain_logs(&self, on: bool) {
        let mut table = self.table.lock().unwrap();
        table.retain = on;
        if !on {
            table.logs.clear();
        }
    }
    pub(crate) fn capture(&self, control: &ShellControl) -> Option<String> {
        let mut table = self.table.lock().unwrap();
        table.retain.then(|| table.register(control))
    }
    pub fn logging(&self) -> bool {
        self.table.lock().unwrap().retain
    }
    pub fn log(&self, id: &str, query: &str, offset: usize) -> Result<String> {
        let table = self.table.lock().unwrap();
        ensure!(
            table.retain,
            "Log retention off · /logs on for future commands"
        );
        if id.is_empty() {
            if table.logs.is_empty() {
                return Ok("No retained logs yet".into());
            }
            return Ok(format!(
                "Retained logs · {}",
                table
                    .logs
                    .iter()
                    .map(|(id, _)| id.as_str())
                    .collect::<Vec<_>>()
                    .join(" ")
            ));
        }
        let log = table
            .logs
            .iter()
            .find(|(key, _)| key == id)
            .context("Unknown or expired log ID")?
            .1
            .clone();
        drop(table);
        let bytes = log.lock().unwrap();
        let data = &bytes[..bytes.len().min(LOG_CAP)];
        ensure!(offset <= data.len(), "Offset exceeds retained bytes");
        let start = if query.is_empty() {
            offset
        } else {
            let at = regex::bytes::RegexBuilder::new(&regex::escape(query))
                .unicode(false)
                .build()?
                .find_at(data, offset)
                .context("No match in retained output")?
                .start();
            at.saturating_sub(400).max(offset)
        };
        let end = data.len().min(start + 8192);
        Ok(format!(
            "{id} bytes {start}..{end} of {}{}\n{}",
            data.len(),
            if bytes.len() > LOG_CAP {
                " · capped"
            } else {
                ""
            },
            String::from_utf8_lossy(&data[start..end])
        ))
    }

    /// Caller must authorize the command first, just like Workspace::execute.
    /// Use zero for the workspace default. The same ceiling applies as for Bash.
    pub fn start(&self, workspace: Workspace, command: &str, seconds: usize) -> Result<String> {
        let resolved = workspace.bash_seconds(seconds as u64);
        self.start_resolved(workspace, command, resolved, "you")
    }

    /// Agent launches already resolved the timer when preparing the approval.
    pub(crate) fn start_resolved(
        &self,
        workspace: Workspace,
        command: &str,
        seconds: usize,
        actor: &str,
    ) -> Result<String> {
        let (control, run) = shell::Supervision::schedule(workspace, command.to_owned(), seconds)?;
        let mut table = self.table.lock().unwrap();
        ensure!(
            table.running() < MAX_RUNNING,
            "{MAX_RUNNING} background shells running · stop or wait for one"
        );
        Ok(self.register(&mut table, control, run, actor, None, command.to_owned()))
    }

    /// Move the same pinned future on a user request or after a fixed time.
    /// Until registration, dropping this future still tears down the
    /// foreground process group.
    pub(crate) async fn foreground(
        &self,
        workspace: Workspace,
        command: String,
        seconds: usize,
        started: impl FnOnce(ShellControl) + Send + 'static,
        actor: &str,
        limit: std::time::Duration,
    ) -> Result<Foreground> {
        let supervision = shell::Supervision::new(seconds, &command)?;
        let control = supervision.control.clone();
        let log = self.capture(&control);
        let request = Arc::new(Notify::new());
        let signal = request.clone();
        let text = command.clone();
        let (tx, mut rx) = tokio::sync::oneshot::channel();
        let mut run = Box::pin(async move {
            supervision
                .run(&workspace, &command, move |mut shell| {
                    shell.background = Some(signal);
                    let _ = tx.send(());
                    started(shell);
                })
                .await
        });
        let release = tokio::time::sleep(limit);
        tokio::pin!(release);
        let mut overdue = false;
        loop {
            // Created before checking capacity, so a job that finishes in
            // between still wakes a move that found the table full.
            let freed = self.changed.notified();
            tokio::select! {
                biased;
                result=&mut run=>return Ok(Foreground::Finished{result,log,launched:rx.try_recv().is_ok()}),
                _=request.notified()=>{
                    let mut table=self.table.lock().unwrap();
                    if table.running()<MAX_RUNNING {
                        let id=self.register(&mut table,control,run,actor,log,text);
                        table.jobs.last_mut().unwrap().overdue=overdue;
                        return Ok(Foreground::Moved(id,overdue));
                    }
                }
                _=&mut release, if !overdue=>{
                    overdue=true;
                    request.notify_one();
                }
                _=freed, if overdue=>request.notify_one(),
            }
        }
    }

    fn register(
        &self,
        table: &mut Table,
        control: ShellControl,
        run: impl Future<Output = Result<String>> + Send + 'static,
        actor: &str,
        log: Option<String>,
        command: String,
    ) -> String {
        if table.jobs.len() >= RETAINED_JOBS {
            let old = table.jobs.iter().position(|j| j.result.is_some()).unwrap();
            let job = table.jobs.remove(old);
            if matches!(job.result, Some(Err(_)))
                && !job.dismissed()
                && let Some(ids) = &mut table.evicted_failures
            {
                ids.push(job.id.clone());
            }
        }
        let id = log.unwrap_or_else(|| table.register(&control));
        // Publish the result under the same lock used by status and delivery.
        // A running task must never keep its own job table alive.
        let owner = Arc::downgrade(&self.table);
        let job_id = id.clone();
        let text = command.clone();
        let wake = self.changed.clone();
        let task = tokio::spawn(async move {
            let result = run.await.map_err(|e| format!("{e:#}"));
            if let Some(owner) = owner.upgrade() {
                let mut table = owner.lock().unwrap();
                // Only finished jobs can be evicted.
                let index = table.index(&job_id).expect("running job retained");
                // The user stopping a server says nothing about the project.
                let job = &table.jobs[index];
                let stopped =
                    job.control.cancelled() && !(job.overdue && job.control.stopped_by_agent());
                if result.is_ok() || !stopped {
                    table.settled(&command, result.is_err());
                }
                let job = &mut table.jobs[index];
                job.elapsed = Some(job.control.elapsed());
                job.result = Some(result);
                wake.notify_waiters();
            }
        });
        table.jobs.push(Job {
            id: id.clone(),
            owner: actor.to_owned(),
            command: text,
            elapsed: None,
            control,
            result: None,
            task,
            shown: false,
            overdue: false,
        });
        id
    }
    /// Reading a snapshot does not acknowledge completion for any consumer.
    pub fn snapshots(&self) -> Vec<JobSnapshot> {
        self.table
            .lock()
            .unwrap()
            .jobs
            .iter()
            .map(|j| JobSnapshot {
                id: j.id.clone(),
                owner: j.owner.clone(),
                control: j.control.clone(),
                success: j.result.as_ref().map(Result::is_ok),
                elapsed: j.elapsed.unwrap_or_else(|| j.control.elapsed()),
            })
            .collect()
    }
    /// Keep failure IDs for strict one-shot reporting without retaining output.
    pub fn track_failures(&self) {
        self.table
            .lock()
            .unwrap()
            .evicted_failures
            .get_or_insert_with(Vec::new);
    }

    /// Include failures evicted from the interactive history when tracking.
    pub fn outcomes(&self) -> Vec<(String, &'static str, String)> {
        let table = self.table.lock().unwrap();
        let older = table.evicted_failures.iter().flatten().map(|id| {
            (
                id.clone(),
                "failed",
                format!("{id} · failed · output expired"),
            )
        });
        older
            .chain(table.jobs.iter().map(|job| {
                let status = match &job.result {
                    _ if job.dismissed() => "stopped",
                    None => "unfinished",
                    Some(Err(_))
                        if job.overdue
                            && !table.failures.iter().any(|(_, c)| *c == job.command) =>
                    {
                        "resolved"
                    }
                    Some(Ok(_)) => "completed",
                    Some(Err(_)) => "failed",
                };
                (job.id.clone(), status, job.report(false))
            }))
            .collect()
    }
    pub(crate) fn failure_count(&self) -> u64 {
        self.table.lock().unwrap().failed
    }
    /// A command that failed after the given count and has not passed since.
    pub(crate) fn unresolved_since(&self, count: u64) -> Option<String> {
        let table = self.table.lock().unwrap();
        let (_, command) = table.failures.iter().find(|(n, _)| *n > count)?;
        Some(command.clone())
    }
    /// A successful foreground check can stand in for a failed background job.
    pub(crate) fn resolve_failures(&self, call: &crate::Call) {
        let mut table = self.table.lock().unwrap();
        table
            .failures
            .retain(|(_, old)| !call.covers_shell_check(old));
    }
    pub fn running(&self) -> usize {
        self.table.lock().unwrap().running()
    }
    pub fn is_empty(&self) -> bool {
        self.table.lock().unwrap().jobs.is_empty()
    }
    pub fn stop(&self, id: &str) -> Result<()> {
        let table = self.table.lock().unwrap();
        ensure!(table.job(id)?.control.cancel(), "Command already stopped");
        Ok(())
    }
    /// Agents can stop their own jobs, never one the user started. A job that
    /// has already finished keeps its result.
    pub(crate) fn stop_from_agent(&self, id: &str, who: &str) -> Result<()> {
        let table = self.table.lock().unwrap();
        let job = table.job(id)?;
        ensure!(
            who == "lead" || job.belongs_to(who),
            "{id} belongs to {}. Ask the lead",
            job.owner
        );
        ensure!(
            job.owner != "you",
            "The user started {id}. Leave it running"
        );
        job.control.cancel_from_agent();
        Ok(())
    }
    /// A worker's shells end with its assignment. Nothing will read their
    /// results, so they must not reach a later assignment of the same name.
    pub(crate) fn end_assignment(&self, who: &str) -> Vec<String> {
        let table = self.table.lock().unwrap();
        let mut stopped = Vec::new();
        for job in table.jobs.iter().filter(|j| j.owner == who) {
            if job.result.is_none() && job.control.cancel_from_agent() {
                stopped.push(job.id.clone());
            }
            self.cursor(&table).insert(job.id.clone());
        }
        stopped
    }
    /// Stop commands that only ran in the background because they were slow,
    /// and everything workers started. Explicit background jobs stay.
    pub(crate) fn end_turn(&self) {
        let table = self.table.lock().unwrap();
        for job in &table.jobs {
            if job.result.is_none()
                && (job.overdue || !matches!(job.owner.as_str(), "lead" | "you"))
            {
                job.control.cancel_from_agent();
            }
        }
    }
    /// A slow command this agent still needs the result of.
    pub(crate) fn awaited(&self, who: &str) -> Option<(String, std::time::Duration)> {
        let table = self.table.lock().unwrap();
        table
            .jobs
            .iter()
            .find(|j| j.overdue && j.owner == who && j.result.is_none())
            .map(|j| (j.id.clone(), j.control.elapsed()))
    }
    pub fn control(&self, id: &str) -> Result<ShellControl> {
        let table = self.table.lock().unwrap();
        let control = &table.job(id)?.control;
        ensure!(control.active(), "No running command with that ID · /jobs");
        Ok(control.clone())
    }
    pub fn status(&self, id: &str) -> Result<String> {
        let table = self.table.lock().unwrap();
        if id.is_empty() {
            if table.jobs.is_empty() {
                return Ok("No background shells".into());
            }
            return Ok(table
                .jobs
                .iter()
                .map(|j| j.report(false).lines().next().unwrap().to_owned())
                .collect::<Vec<_>>()
                .join("\n"));
        }
        Ok(table.job(id)?.report(true))
    }
    /// Reading another agent's job does not deliver it to that agent.
    pub(crate) async fn wait(&self, id: &str, seconds: u64, who: &str) -> Result<String> {
        let until = tokio::time::Instant::now() + std::time::Duration::from_secs(seconds.min(120));
        loop {
            let wake = self.changed.notified();
            let done = self.table.lock().unwrap().job(id)?.result.is_some();
            if done || seconds == 0 || tokio::time::timeout_at(until, wake).await.is_err() {
                let table = self.table.lock().unwrap();
                let job = table.job(id)?;
                // A completed status reply itself delivers the result.
                if job.result.is_some() && job.belongs_to(who) {
                    self.cursor(&table).insert(job.id.clone());
                }
                return Ok(job.report(true));
            }
        }
    }
    // When both locks are needed, take the job table first.
    fn cursor(&self, table: &Table) -> std::sync::MutexGuard<'_, HashSet<String>> {
        let mut delivered = self.delivered.lock().unwrap();
        if delivered.len() >= RETAINED_JOBS {
            delivered.retain(|id| table.jobs.iter().any(|job| job.id == *id));
        }
        delivered
    }
    pub(crate) fn pending(&self, who: &str) -> bool {
        let table = self.table.lock().unwrap();
        let delivered = self.delivered.lock().unwrap();
        table
            .jobs
            .iter()
            .any(|job| job.result.is_some() && job.belongs_to(who) && !delivered.contains(&job.id))
    }
    pub(crate) async fn completion(&self, who: &str) {
        loop {
            let wake = self.changed.notified();
            if self.pending(who) {
                return;
            }
            wake.await;
        }
    }
    /// Terminal delivery and model delivery have independent cursors.
    pub fn notifications(&self) -> Vec<String> {
        self.table
            .lock()
            .unwrap()
            .reports(|job| !std::mem::replace(&mut job.shown, true))
    }

    pub(crate) fn messages(&self, who: &str) -> Vec<String> {
        let mut table = self.table.lock().unwrap();
        let mut delivered = self.cursor(&table);
        table.reports(|job| job.belongs_to(who) && delivered.insert(job.id.clone()))
    }
}

#[cfg(test)]
mod tests;
