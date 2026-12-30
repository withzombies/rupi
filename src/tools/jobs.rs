//! Conversation-owned shells. Tasks hold a weak reference to the table
//! so dropping a conversation can stop its process groups.
use super::*;
use std::{collections::HashSet, sync::Mutex};
use tokio::{sync::Notify, task::JoinHandle};

const RETAINED_JOBS: usize = 64;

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
}
struct Job {
    id: String,
    command: String,
    control: ShellControl,
    result: Option<Result<String, String>>,
    task: JoinHandle<()>,
    shown: bool,
}
impl Drop for Job {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl Job {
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
                "running · {}s elapsed · {}s left",
                c.elapsed().as_secs(),
                c.remaining_seconds()
            );
            if full {
                text.push('\n');
                text.push_str(&c.recent());
            }
            text
        } else {
            "stopping".into()
        };
        format!("{} · {} · {status}", self.id, self.command)
    }
}
impl Table {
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
    fn log(&mut self, id: &str) -> Capture {
        if !self.retain {
            return Capture::new();
        }
        let log = Arc::new(Mutex::new(Vec::new()));
        let handle = Arc::downgrade(&log);
        if self.logs.len() >= 8 {
            self.logs.pop_front();
        }
        self.logs.push_back((id.into(), log));
        handle
    }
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
        if !table.retain {
            return None;
        }
        table.next += 1;
        let id = format!("#{}", table.next);
        control.capture(table.log(&id));
        Some(id)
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
    pub fn start(&self, workspace: Workspace, command: &str, seconds: usize) -> Result<String> {
        ensure!(!command.trim().is_empty(), "expected a command");
        let supervision = shell::Supervision::new(seconds)?;
        let mut table = self.table.lock().unwrap();
        ensure!(
            table.running() < 16,
            "16 background shells running · stop or wait for one"
        );
        if table.jobs.len() >= RETAINED_JOBS {
            let old = table.jobs.iter().position(|j| j.result.is_some()).unwrap();
            table.jobs.remove(old);
        }
        table.next += 1;
        let id = format!("#{}", table.next);
        let control = supervision.control.clone();
        control.capture(table.log(&id));
        // Publish the result under the same lock used by status and delivery.
        // A running task must never keep its own job table alive.
        let owner = Arc::downgrade(&self.table);
        let job_id = id.clone();
        let wake = self.changed.clone();
        let script = command.to_owned();
        let task = tokio::spawn(async move {
            let result = supervision
                .run(&workspace, &script, |_| {})
                .await
                .map_err(|e| format!("{e:#}"));
            if let Some(owner) = owner.upgrade() {
                let mut table = owner.lock().unwrap();
                // Only finished jobs can be evicted.
                let index = table.index(&job_id).expect("running job retained");
                table.jobs[index].result = Some(result);
                wake.notify_waiters();
            }
        });
        table.jobs.push(Job {
            id: id.clone(),
            command: command
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(110)
                .collect(),
            control,
            result: None,
            task,
            shown: false,
        });
        Ok(id)
    }
    /// Latest state of each retained job at the end of a one-shot run.
    pub fn outcomes(&self) -> Vec<(String, &'static str, String)> {
        self.table
            .lock()
            .unwrap()
            .jobs
            .iter()
            .map(|job| {
                let status = match &job.result {
                    None => "unfinished",
                    Some(Ok(_)) => "completed",
                    Some(Err(_)) => "failed",
                };
                (job.id.clone(), status, job.report(false))
            })
            .collect()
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
    pub(crate) async fn wait(&self, id: &str, seconds: u64) -> Result<String> {
        let until = tokio::time::Instant::now() + std::time::Duration::from_secs(seconds.min(120));
        loop {
            let wake = self.changed.notified();
            let done = self.table.lock().unwrap().job(id)?.result.is_some();
            if done || seconds == 0 || tokio::time::timeout_at(until, wake).await.is_err() {
                let table = self.table.lock().unwrap();
                let job = table.job(id)?;
                // A completed status reply itself delivers the result.
                if job.result.is_some() {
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
    pub(crate) fn pending(&self) -> bool {
        let table = self.table.lock().unwrap();
        let delivered = self.delivered.lock().unwrap();
        table
            .jobs
            .iter()
            .any(|job| job.result.is_some() && !delivered.contains(&job.id))
    }
    pub(crate) async fn completion(&self) {
        loop {
            let wake = self.changed.notified();
            if self.pending() {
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

    pub(crate) fn messages(&self) -> Vec<String> {
        let mut table = self.table.lock().unwrap();
        let mut delivered = self.cursor(&table);
        table.reports(|job| !delivered.contains(&job.id) && delivered.insert(job.id.clone()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::time::{Duration, timeout};

    #[tokio::test]
    async fn log_retention_is_bounded_and_revocable() -> Result<()> {
        let d = tempfile::tempdir()?;
        let jobs = ShellJobs::default();
        jobs.retain_logs(true);
        let id = jobs.start(
            Workspace::new(d.path())?,
            "printf '%060000d' 1; echo NEEDLE; head -c 4300000 /dev/zero",
            10,
        )?;
        timeout(Duration::from_secs(8), jobs.completion()).await?;
        let hit = jobs.log(&id, "NEEDLE", 0)?;
        assert!(hit.contains("capped") && hit.contains("NEEDLE"));
        assert!(jobs.log(&id, "", 60000)?.contains("NEEDLE"));
        jobs.retain_logs(false);
        assert!(jobs.log(&id, "", 0).is_err());
        Ok(())
    }
    #[tokio::test]
    async fn status_and_both_notifications_agree_even_when_output_looks_like_a_status() -> Result<()>
    {
        let root = tempfile::tempdir()?;
        let jobs = ShellJobs::default();
        for (cmd, state) in [
            ("echo failed", "completed"),
            ("echo completed; exit 2", "failed"),
        ] {
            let id = jobs.start(Workspace::new(root.path())?, cmd, 5)?;
            let model = jobs.clone();
            let report = timeout(Duration::from_secs(5), model.wait(&id, 4)).await??;
            let outcomes = jobs.outcomes();
            let latest = outcomes.last().unwrap();
            assert_eq!((&latest.0, latest.1, &latest.2), (&id, state, &report));
            assert_eq!(jobs.status(&id)?, report);
            assert_eq!(jobs.notifications(), std::slice::from_ref(&report));
            assert_eq!(jobs.messages(), [report]);
            assert!(model.messages().is_empty());
            assert!(jobs.notifications().is_empty());
        }
        Ok(())
    }

    #[tokio::test]
    async fn job_status_and_delivery_are_independent_and_bounded() -> Result<()> {
        let d = tempfile::tempdir()?;
        let jobs = ShellJobs::default();
        let ws = Workspace::new(d.path())?;
        let id = jobs.start(
            ws.clone(),
            "printf '%070000d' 3; echo diagnostic >&2; exit 7",
            5,
        )?;
        timeout(Duration::from_secs(4), jobs.completion()).await?;
        let notices = jobs.notifications();
        assert_eq!(notices.len(), 1);
        assert!(notices[0].contains("exit status: 7") && notices[0].contains("diagnostic"));
        assert!(notices[0].len() < 1500);
        assert!(jobs.notifications().is_empty());
        assert_eq!(jobs.messages(), notices);
        assert!(jobs.messages().is_empty());
        let report = jobs.status(&id)?;
        assert!(report.contains("truncated") && report.ends_with("diagnostic\n"));
        assert!(jobs.status("#missing").is_err());
        let id2 = jobs.start(ws, "printf done", 5)?;
        assert!(jobs.wait(&id2, 3).await?.ends_with("done"));
        assert!(jobs.messages().is_empty());
        assert_eq!(jobs.notifications().len(), 1);
        Ok(())
    }

    #[tokio::test]
    async fn dropping_an_uncommitted_status_read_keeps_the_result() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let jobs = ShellJobs::default();
        let id = jobs.start(Workspace::new(dir.path())?, "echo finished", 5)?;
        let turn = jobs.clone();
        assert!(turn.wait(&id, 5).await?.ends_with("finished\n"));
        assert!(!turn.pending());
        assert!(turn.messages().is_empty());
        assert_eq!(turn.notifications().len(), 1);
        drop(turn);
        assert!(jobs.pending());
        assert_eq!(jobs.messages().len(), 1);
        assert!(jobs.notifications().is_empty());
        assert!(jobs.clone().messages().is_empty());
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn a_background_job_accepts_deadline_changes_and_cancellation_immediately() -> Result<()>
    {
        let d = tempfile::tempdir()?;
        let jobs = ShellJobs::default();
        let id = jobs.start(Workspace::new(d.path())?, "touch must-not-run", 120)?;
        // No yield between returning the ID and controlling the command.
        let control = jobs.control(&id)?;
        control.set_remaining(45)?;
        assert!(control.remaining().as_secs() <= 45);
        let running = jobs.status(&id)?;
        assert!(running.contains("45s left"), "{running}");
        jobs.stop(&id)?;
        assert!(jobs.stop(&id).is_err());
        assert!(control.set_remaining(60).is_err());
        assert!(jobs.control(&id).is_err());
        let status = timeout(Duration::from_secs(5), jobs.wait(&id, 3)).await??;
        assert!(status.contains("stopped by user"), "{status}");
        assert_eq!(jobs.outcomes()[0].1, "failed");
        assert!(!d.path().join("must-not-run").exists());
        Ok(())
    }

    #[tokio::test]
    async fn running_job_has_live_output_and_cancels_on_last_drop() -> Result<()> {
        let d = tempfile::tempdir()?;
        let jobs = ShellJobs::default();
        let id = jobs.start(Workspace::new(d.path())?, "printf marker; sleep 30", 30)?;
        let control = timeout(Duration::from_secs(4), async {
            loop {
                if let Ok(c) = jobs.control(&id)
                    && c.recent() == "marker"
                {
                    break c;
                }
                tokio::task::yield_now().await;
            }
        })
        .await?;
        let another = jobs.clone();
        drop(jobs);
        assert!(another.status(&id)?.ends_with("\nmarker"));
        assert!(another.status("")?.contains("running"));
        drop(another);
        timeout(Duration::from_secs(2), control.finished()).await?;
        Ok(())
    }
}
