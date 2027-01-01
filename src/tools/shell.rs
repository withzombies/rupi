//! A shell belongs to a single tool call. Only its observer can change a live
//! deadline. Each worker shares the workspace policy for future commands.
use super::{MAX, Preview, Workspace, field};
use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, atomic::Ordering},
    time::Duration,
};
use tokio::{
    io::AsyncReadExt,
    sync::{Notify, watch},
    time::Instant,
};

pub(super) const DEFAULT_LIMITS: (u64, u64) = (0, *Workspace::BASH_TIMEOUT_SECONDS.end());

fn validate(seconds: u64) -> Result<()> {
    let range = Workspace::BASH_TIMEOUT_SECONDS;
    ensure!(
        range.contains(&seconds),
        "expected {}–{} seconds",
        range.start(),
        range.end()
    );
    Ok(())
}

impl crate::Call {
    /// Command text is opaque. Only compare exact strings.
    pub fn covers_shell_check(&self, previous: &str) -> bool {
        self.name == "bash"
            && !self.is_background_shell()
            && (self.args["command"] == previous || self.args["supersedes"] == previous)
    }

    /// A successful result from this call acknowledges a launch, not an exit.
    pub fn is_background_shell(&self) -> bool {
        self.name == "bash" && self.args["background"] == true
    }
}

impl Workspace {
    /// Allowed duration for an explicit user timer. Omit it for no deadline.
    pub const BASH_TIMEOUT_SECONDS: std::ops::RangeInclusive<u64> = 1..=86_400;

    /// Run a caller-authorized command with this workspace's shell policy and
    /// default deadline. Dropping the future stops the process group.
    pub async fn run_bash(
        &self,
        command: &str,
        started: impl FnOnce(ShellControl),
    ) -> Result<String> {
        Supervision::new(self.bash_seconds(0), command)?
            .run(self, command, started)
            .await
    }

    /// Prepare a caller-authorized command with the default deadline.
    /// The control works immediately, even before the returned future runs.
    /// Drop the future to abandon the command and its process group.
    pub fn prepare_bash(
        &self,
        command: &str,
    ) -> Result<(
        ShellControl,
        impl Future<Output = Result<String>> + Send + use<>,
    )> {
        Supervision::schedule(self.clone(), command.to_owned(), self.bash_seconds(0))
    }

    /// Set the default and maximum duration in seconds for future commands,
    /// including in existing clones. None removes the default deadline.
    pub fn set_bash_timeout(&self, seconds: Option<u64>) -> Result<()> {
        if let Some(value) = seconds {
            validate(value)?;
        }
        self.timeout
            .store(seconds.unwrap_or_default(), Ordering::Relaxed);
        Ok(())
    }

    /// User-selected default and ceiling for new commands, in seconds.
    pub fn bash_timeout(&self) -> Option<u64> {
        let limit = self.timeout.load(Ordering::Relaxed);
        (limit != 0).then_some(limit)
    }

    /// (default, maximum) seconds. A zero default runs without a deadline.
    /// The maximum applies only to an explicitly requested timer.
    pub fn bash_limits(&self) -> (u64, u64) {
        self.bash_timeout().map_or(DEFAULT_LIMITS, |n| (n, n))
    }

    /// Describe the policy applied to newly launched commands.
    pub fn bash_timeout_label(&self) -> String {
        match self.bash_limits() {
            (0, _) => "no timeout".into(),
            (default, max) => format!("{default}s default · {max}s max"),
        }
    }

    /// Resolve a new command once. A previously approved timer is final.
    pub(super) fn bash_seconds(&self, requested: u64) -> usize {
        let (default, max) = self.bash_limits();
        if requested == 0 {
            default as usize
        } else {
            requested.min(max) as usize
        }
    }

    // Both launch paths must honor the same command, workspace and deadline
    // the user saw. Only future approvals pick up a new default timeout.
    pub(crate) fn bash_request<'a>(
        &self,
        args: &'a Value,
        approved: Option<&Preview>,
    ) -> Result<(&'a str, usize)> {
        let command = field(args, "command")?;
        if let Some(approved) = approved {
            let Preview::Shell {
                sandboxed,
                cwd,
                command: seen,
                timeout,
            } = approved
            else {
                bail!("expected a shell approval")
            };
            ensure!(
                seen == command && cwd == self.root() && *sandboxed == self.shell_sandbox(),
                "shell command or workspace changed during approval"
            );
            return Ok((command, *timeout));
        }
        let requested = match args.get("timeout") {
            None | Some(Value::Null) => 0,
            Some(value) => value
                .as_f64()
                .filter(|&x| x >= 0.)
                .context("timeout must be a nonnegative number of seconds")?
                .ceil() as u64,
        };
        Ok((command, self.bash_seconds(requested)))
    }
}

const BY_AGENT: &str = "stopped by agent";

/// Cancellation is terminal. An untimed command still accepts live changes.
#[derive(Clone, Copy)]
enum Timer {
    Unlimited,
    Until(Instant),
    Cancelled(&'static str),
}

impl Timer {
    async fn stopped(self) -> &'static str {
        match self {
            Self::Unlimited => std::future::pending().await,
            Self::Cancelled(reason) => reason,
            Self::Until(until) => {
                tokio::time::sleep_until(until).await;
                "timed out"
            }
        }
    }
}

/// Preserve supervisor evidence independently of arbitrary command output.
#[derive(Debug)]
pub(crate) struct ShellInterrupted {
    reason: &'static str,
    seconds: u64,
    output: String,
}

impl ShellInterrupted {
    pub(crate) fn summary(&self) -> String {
        format!("bash {} after {}s", self.reason, self.seconds)
    }
}

impl std::fmt::Display for ShellInterrupted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}. Process group stopped. Do not repeat unchanged.\n{}",
            self.summary(),
            self.output
        )
    }
}
impl std::error::Error for ShellInterrupted {}

/// Live handle for one running command. A handle never keeps a process alive.
/// Dropping the agent's run future also stops the command's process group.
#[derive(Clone)]
pub struct ShellControl {
    command: Arc<str>,
    pub(super) background: Option<Arc<Notify>>,
    started: Instant,
    deadline: watch::Sender<Timer>,
    output: Arc<Mutex<Output>>,
}
/// The owner keeps the receiver from submission through process teardown.
/// This lets callers adjust or cancel even before the first poll.
pub(super) struct Supervision {
    pub control: ShellControl,
    changes: watch::Receiver<Timer>,
}
impl Supervision {
    pub fn new(seconds: usize, command: &str) -> Result<Self> {
        let started = Instant::now();
        let timer = if seconds == 0 {
            Timer::Unlimited
        } else {
            validate(seconds as u64)?;
            Timer::Until(started + Duration::from_secs(seconds as u64))
        };
        let (deadline, changes) = watch::channel(timer);
        let control = ShellControl {
            background: None,
            command: command
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(110)
                .collect::<String>()
                .into(),
            started,
            deadline,
            output: Default::default(),
        };
        Ok(Self { control, changes })
    }
}

impl ShellControl {
    /// Single-line preview. Treat as untrusted terminal text.
    /// Hand the existing process to the conversation's job table.
    pub fn background(&self) -> Result<()> {
        ensure!(self.active(), "Command already stopped");
        self.background
            .as_ref()
            .context("This command cannot move to the background")?
            .notify_one();
        Ok(())
    }
    pub fn command(&self) -> &str {
        &self.command
    }
    /// Compare launches even if the same owner repeats an identical command.
    pub fn same_command(&self, other: &Self) -> bool {
        self.deadline.same_channel(&other.deadline)
    }

    pub(super) fn capture(&self, log: super::jobs::Capture) {
        self.output.lock().unwrap().capture = log;
    }
    pub fn active(&self) -> bool {
        !self.deadline.is_closed() && !matches!(*self.deadline.borrow(), Timer::Cancelled(_))
    }
    /// Resolve when the command is no longer being supervised, including if
    /// the enclosing turn was dropped. Useful for progress reporters.
    pub async fn finished(&self) {
        self.deadline.closed().await;
    }
    pub fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }
    /// Time until this command stops, or None while it has no deadline.
    pub fn time_left(&self) -> Option<Duration> {
        if self.deadline.is_closed() {
            return Some(Duration::ZERO);
        }
        match *self.deadline.borrow() {
            Timer::Unlimited => None,
            Timer::Until(until) => Some(until.saturating_duration_since(Instant::now())),
            Timer::Cancelled(_) => Some(Duration::ZERO),
        }
    }
    /// Sort upcoming deadlines first. Untimed commands return Duration::MAX.
    pub fn remaining(&self) -> Duration {
        self.time_left().unwrap_or(Duration::MAX)
    }
    /// Round partial seconds up. Untimed commands return u64::MAX.
    pub fn remaining_seconds(&self) -> u64 {
        let left = self.remaining();
        left.as_secs()
            .saturating_add(u64::from(left.subsec_nanos() != 0))
    }
    /// Human-readable live timer shared by job reports, the TUI and print mode.
    pub fn countdown(&self) -> String {
        match self.remaining_seconds() {
            u64::MAX => "no timeout".into(),
            seconds => format!("{seconds}s left"),
        }
    }
    /// Last 2048 bytes of combined stdout/stderr, possibly starting mid-line.
    /// Treat as untrusted text and strip control characters before display.
    pub fn recent(&self) -> String {
        self.output.lock().unwrap().recent()
    }
    /// Replace the deadline with a duration measured from now.
    pub fn set_remaining(&self, seconds: u64) -> Result<()> {
        validate(seconds)?;
        ensure!(
            self.change(Timer::Until(Instant::now() + Duration::from_secs(seconds))),
            "command has already stopped"
        );
        Ok(())
    }
    /// Remove the timer from this command without stopping it.
    pub fn clear_timeout(&self) -> Result<()> {
        ensure!(self.change(Timer::Unlimited), "command has already stopped");
        Ok(())
    }
    /// Stop this command only. The agent receives the partial output.
    pub fn cancel(&self) -> bool {
        self.change(Timer::Cancelled("stopped by user"))
    }
    pub(super) fn cancel_from_agent(&self) -> bool {
        self.change(Timer::Cancelled(BY_AGENT))
    }
    pub(super) fn stopped_by_agent(&self) -> bool {
        matches!(*self.deadline.borrow(), Timer::Cancelled(BY_AGENT))
    }
    pub(super) fn cancelled(&self) -> bool {
        matches!(*self.deadline.borrow(), Timer::Cancelled(_))
    }
    fn change(&self, next: Timer) -> bool {
        !self.deadline.is_closed()
            && self.deadline.send_if_modified(|current| {
                if matches!(current, Timer::Cancelled(_)) {
                    return false;
                }
                *current = next;
                true
            })
    }
}

struct ProcessGroup(nix::unistd::Pid);
impl Drop for ProcessGroup {
    fn drop(&mut self) {
        let _ = nix::sys::signal::killpg(self.0, nix::sys::signal::Signal::SIGKILL);
    }
}

impl Supervision {
    pub(super) fn schedule(
        workspace: Workspace,
        command: String,
        seconds: usize,
    ) -> Result<(ShellControl, impl Future<Output = Result<String>> + Send)> {
        ensure!(!command.trim().is_empty(), "expected a command");
        let supervision = Self::new(seconds, &command)?;
        Ok((supervision.control.clone(), async move {
            supervision.run(&workspace, &command, |_| {}).await
        }))
    }

    pub(super) async fn run(
        self,
        workspace: &Workspace,
        command: &str,
        started: impl FnOnce(ShellControl),
    ) -> Result<String> {
        let scratch;
        let mut launcher = if workspace.shell_sandbox() {
            scratch = tempfile::tempdir()?;
            // Only the shell receives this grant. File tools use the project
            // workspace, including for approvals and concurrent file claims.
            let mut grants = workspace.clone();
            if let Some(root) = workspace.scratch_root() {
                grants.grant(root)?;
            }
            let mut shell = crate::sandbox::shell(&grants, &scratch.path().canonicalize()?)?;
            shell.arg(crate::sandbox::script(command));
            shell
        } else {
            let mut shell = tokio::process::Command::new("/bin/bash");
            shell
                .current_dir(workspace.root())
                .args(["--noprofile", "--norc", "-c"])
                .arg(format!("exec 2>&1\n{command}"));
            if !workspace.toolchains().is_empty() {
                let path = std::env::var_os("PATH").unwrap_or_default();
                let bins = workspace.toolchains().iter().map(|p| p.join("bin"));
                shell.env(
                    "PATH",
                    std::env::join_paths(bins.chain(std::env::split_paths(&path)))?,
                );
            }
            shell
        };
        if let Some(root) = workspace.scratch_root() {
            launcher.env("TMPDIR", root);
        }
        self.supervise(launcher, started).await
    }
    async fn supervise(
        self,
        mut launcher: tokio::process::Command,
        started: impl FnOnce(ShellControl),
    ) -> Result<String> {
        let Self {
            control,
            mut changes,
        } = self;
        match *changes.borrow() {
            Timer::Cancelled(reason) => bail!("{reason} before launch"),
            Timer::Until(until) if until <= Instant::now() => bail!("timed out before launch"),
            _ => (),
        }
        let mut child = launcher
            .process_group(0)
            .kill_on_drop(true)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            // The script merges command output. Capture failures from the
            // sandbox launcher too, before the shell has run that redirection.
            .stderr(std::process::Stdio::piped())
            .spawn()
            .context("shell launch failed")?;
        let group = ProcessGroup(nix::unistd::Pid::from_raw(
            child.id().context("no pid")? as i32
        ));
        let stdout = child.stdout.take().context("no stdout")?;
        let stderr = child.stderr.take().context("no stderr")?;
        started(control.clone());

        // Poll a single drain/wait future, even when the user changes the timer.
        // Keep diagnostics in a bounded buffer outside it so timeouts retain output.
        let result = {
            let complete = async {
                let wait = async {
                    let status = child.wait().await;
                    // A background helper can keep the pipes open indefinitely.
                    // Stop it as soon as the command exits, then drain both pipes.
                    // Dropping the future also drops the group guard.
                    drop(group);
                    status
                };
                collect(wait, stdout, stderr, &control.output).await
            };
            tokio::pin!(complete);
            loop {
                let timer = *changes.borrow_and_update();
                tokio::select! {
                    biased;
                    _ = changes.changed() => continue,
                    reason = timer.stopped() => break Err(reason),
                    status = &mut complete => break Ok(status?),
                }
            }
        };
        if result.is_err() {
            // Kill and reap the launcher even if it changed groups.
            let _ = child.kill().await;
        }
        drop(changes);
        let text = std::mem::take(&mut *control.output.lock().unwrap()).finish();
        match result {
            Ok(status) if status.success() => Ok(text),
            Ok(status) => bail!("{status}\n{text}"),
            Err(reason) => Err(ShellInterrupted {
                reason,
                seconds: control.elapsed().as_secs(),
                output: text,
            }
            .into()),
        }
    }
}

async fn collect(
    wait: impl Future<Output = std::io::Result<std::process::ExitStatus>>,
    mut stdout: impl tokio::io::AsyncRead + Unpin + std::os::fd::AsFd,
    mut stderr: impl tokio::io::AsyncRead + Unpin + std::os::fd::AsFd,
    output: &Mutex<Output>,
) -> std::io::Result<std::process::ExitStatus> {
    tokio::pin!(wait);
    let status = tokio::select! {
        status = &mut wait => status?,
        drained = async { tokio::try_join!(drain(&mut stdout, output), drain(&mut stderr, output)) } => {
            drained?;
            return wait.await;
        }
    };

    // The launcher has exited and the process group has been stopped. Other
    // processes can still hold an inherited writer. Read what is buffered in
    // Tokio's nonblocking pipes without waiting for EOF or another wakeup.
    let mut buf = [0; 8192];
    for pipe in [stdout.as_fd(), stderr.as_fd()] {
        loop {
            match nix::unistd::read(pipe, &mut buf) {
                Ok(0) | Err(nix::errno::Errno::EAGAIN) => break,
                Ok(n) => output.lock().unwrap().append(&buf[..n]),
                Err(nix::errno::Errno::EINTR) => continue,
                Err(error) => return Err(error.into()),
            }
            tokio::task::consume_budget().await;
        }
    }
    Ok(status)
}

async fn drain(
    mut pipe: impl tokio::io::AsyncRead + Unpin,
    output: &Mutex<Output>,
) -> std::io::Result<()> {
    let mut buf = [0; 8192];
    loop {
        let n = pipe.read(&mut buf).await?;
        if n == 0 {
            return Ok(());
        }
        output.lock().unwrap().append(&buf[..n]);
    }
}

/// Preserve the start and the latest diagnostics from verbose compilers.
#[derive(Default)]
struct Output {
    capture: super::jobs::Capture,
    first: Vec<u8>,
    last: VecDeque<u8>,
    omitted: bool,
}
impl Output {
    fn append(&mut self, buf: &[u8]) {
        if let Some(log) = self.capture.upgrade() {
            let mut log = log.lock().unwrap();
            let take = buf
                .len()
                .min((super::jobs::LOG_CAP + 1).saturating_sub(log.len()));
            log.extend_from_slice(&buf[..take]);
        }
        const HEAD: usize = MAX / 3;
        const TAIL: usize = MAX - HEAD - 192;
        let split = buf.len().min(HEAD - self.first.len());
        self.first.extend_from_slice(&buf[..split]);
        let chunk = &buf[split..];
        let extra = (self.last.len() + chunk.len()).saturating_sub(TAIL);
        if extra > 0 {
            self.omitted = true;
            self.last.drain(..extra);
        }
        self.last.extend(chunk);
    }
    fn recent(&self) -> String {
        let skip = (self.first.len() + self.last.len()).saturating_sub(2048);
        let bytes = self
            .first
            .iter()
            .chain(&self.last)
            .skip(skip)
            .copied()
            .collect::<Vec<_>>();
        String::from_utf8_lossy(&bytes).into_owned()
    }
    fn finish(mut self) -> String {
        if self.omitted {
            self.first
                .extend_from_slice(b"\n[output truncated, showing beginning and end]\n");
        }
        self.first.extend(self.last);
        String::from_utf8_lossy(&self.first).into_owned()
    }
}

#[cfg(test)]
mod tests;
