//! A shell belongs to a single tool call. Only its observer can change a live
//! deadline. Each worker shares the workspace policy for future commands.
use super::{MAX, Workspace};
use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, atomic::Ordering},
    time::Duration,
};
use tokio::{io::AsyncReadExt, sync::watch, time::Instant};

pub(super) const DEFAULT_LIMITS: (u64, u64) = (120, 600);

fn validate(seconds: u64) -> Result<()> {
    ensure!((1..=86400).contains(&seconds), "expected 1–86400 seconds");
    Ok(())
}

impl Workspace {
    /// Run a caller-authorized command with this workspace's shell policy and
    /// default deadline. Dropping the future stops the process group.
    pub async fn run_bash(
        &self,
        command: &str,
        started: impl FnOnce(ShellControl),
    ) -> Result<String> {
        run(self, command, self.bash_limits().0 as usize, started).await
    }

    /// Set the default and maximum duration in seconds for future commands,
    /// including in existing clones. None restores 120s default and 600s max.
    pub fn set_bash_timeout(&self, seconds: Option<u64>) -> Result<()> {
        if let Some(value) = seconds {
            validate(value)?;
        }
        self.timeout
            .store(seconds.unwrap_or_default(), Ordering::Relaxed);
        Ok(())
    }

    /// (default, maximum) seconds a model can request.
    pub fn bash_limits(&self) -> (u64, u64) {
        match self.timeout.load(Ordering::Relaxed) {
            0 => DEFAULT_LIMITS,
            n => (n, n),
        }
    }
    pub(crate) fn bash_timeout(&self, args: &Value) -> Result<usize> {
        let (default, max) = self.bash_limits();
        let n = match args.get("timeout") {
            None | Some(Value::Null) => default,
            Some(value) => {
                let seconds = value
                    .as_f64()
                    .filter(|&x| x >= 0.)
                    .context("timeout must be a nonnegative number of seconds")?;
                if seconds == 0. {
                    default
                } else {
                    seconds.ceil() as u64
                }
            }
        };
        Ok(n.min(max) as usize)
    }
}

/// Live handle for one running command. A handle never keeps a process alive.
/// Dropping the agent's run future also stops the command's process group.
#[derive(Clone)]
pub struct ShellControl {
    started: Instant,
    deadline: watch::Sender<Option<Instant>>,
    output: Arc<Mutex<Output>>,
}
impl ShellControl {
    fn new(timeout: Duration) -> (Self, watch::Receiver<Option<Instant>>) {
        let started = Instant::now();
        let (deadline, changes) = watch::channel(Some(started + timeout));
        (
            Self {
                started,
                deadline,
                output: Default::default(),
            },
            changes,
        )
    }

    pub(super) fn capture(&self, log: super::jobs::Capture) {
        self.output.lock().unwrap().capture = log;
    }
    pub fn active(&self) -> bool {
        !self.deadline.is_closed() && self.deadline.borrow().is_some()
    }
    /// Resolve when the command is no longer being supervised, including if
    /// the enclosing turn was dropped. Useful for progress reporters.
    pub async fn finished(&self) {
        self.deadline.closed().await;
    }
    pub fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }
    pub fn remaining(&self) -> Duration {
        if self.deadline.is_closed() {
            return Duration::ZERO;
        }
        self.deadline
            .borrow()
            .map(|d| d.saturating_duration_since(Instant::now()))
            .unwrap_or_default()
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
            self.change(Some(Instant::now() + Duration::from_secs(seconds))),
            "command has already stopped"
        );
        Ok(())
    }
    /// Stop this command only. The agent receives the partial output.
    pub fn cancel(&self) -> bool {
        self.change(None)
    }
    fn change(&self, next: Option<Instant>) -> bool {
        !self.deadline.is_closed()
            && self.deadline.send_if_modified(|current| {
                if current.is_none() {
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

pub(super) async fn run(
    workspace: &Workspace,
    command: &str,
    timeout: usize,
    started: impl FnOnce(ShellControl),
) -> Result<String> {
    let scratch;
    let mut launcher = if workspace.shell_sandbox() {
        scratch = tempfile::tempdir()?;
        let mut shell = crate::sandbox::shell(workspace, &scratch.path().canonicalize()?)?;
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
    if workspace.scratch.is_some() {
        launcher.env("TMPDIR", workspace.roots.last().unwrap());
    }
    supervise(launcher, timeout, started).await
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

async fn supervise(
    mut launcher: tokio::process::Command,
    timeout: usize,
    started: impl FnOnce(ShellControl),
) -> Result<String> {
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
    let (control, mut changes) = ShellControl::new(Duration::from_secs(timeout as u64));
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
            tokio::try_join!(
                wait,
                drain(stdout, &control.output),
                drain(stderr, &control.output)
            )
            .map(|(status, (), ())| status)
        };
        tokio::pin!(complete);
        loop {
            let Some(until) = *changes.borrow_and_update() else {
                break Err("stopped by user");
            };
            tokio::select! {
                biased;
                _ = changes.changed() => continue,
                _ = tokio::time::sleep_until(until) => break Err("timed out"),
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
        Err(reason) => bail!(
            "bash {reason} after {}s. Process group stopped. Do not repeat unchanged.\n{text}",
            control.elapsed().as_secs()
        ),
    }
}

#[tokio::test]
async fn launcher_errors_are_returned_to_the_agent_and_close_progress_handles() {
    let dir = tempfile::tempdir().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let workspace = Workspace::new(dir.path()).unwrap();
    let mut launcher =
        crate::sandbox::shell(&workspace, &scratch.path().canonicalize().unwrap()).unwrap();
    // Emulate diagnostics printed before the usual script redirects stderr.
    launcher.arg("printf 'launcher diagnostic' >&2; exit 5");
    let mut handle = None;
    let message = supervise(launcher, 5, |control| handle = Some(control))
        .await
        .unwrap_err()
        .to_string();
    assert!(message.contains("launcher diagnostic"), "{message}");
    let handle = handle.unwrap();
    assert!(!handle.active());
    assert_eq!(handle.remaining(), Duration::ZERO);
    tokio::time::timeout(Duration::from_secs(1), handle.finished())
        .await
        .unwrap();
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

#[tokio::test(start_paused = true)]
async fn changing_a_deadline_counts_from_now_and_cancel_is_final() {
    let (control, _changes) = ShellControl::new(Duration::from_secs(60));
    tokio::time::advance(Duration::from_secs(45)).await;
    assert_eq!(control.elapsed(), Duration::from_secs(45));
    assert_eq!(control.remaining(), Duration::from_secs(15));
    control.set_remaining(120).unwrap();
    tokio::time::advance(Duration::from_secs(100)).await;
    assert_eq!(control.remaining(), Duration::from_secs(20));
    assert!(control.cancel());
    assert!(!control.cancel());
    assert_eq!(control.remaining(), Duration::ZERO);
    assert!(control.set_remaining(10).is_err());
}
