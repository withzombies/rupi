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
use tokio::{io::AsyncReadExt, sync::watch, time::Instant};

pub(super) const DEFAULT_LIMITS: (u64, u64) = (120, 600);

fn validate(seconds: u64) -> Result<()> {
    ensure!((1..=86400).contains(&seconds), "expected 1–86400 seconds");
    Ok(())
}

impl crate::Call {
    /// A successful result from this call acknowledges a launch, not an exit.
    pub fn is_background_shell(&self) -> bool {
        self.name == "bash" && self.args["background"] == true
    }
}

impl Workspace {
    /// Run a caller-authorized command with this workspace's shell policy and
    /// default deadline. Dropping the future stops the process group.
    pub async fn run_bash(
        &self,
        command: &str,
        started: impl FnOnce(ShellControl),
    ) -> Result<String> {
        Supervision::new(self.bash_limits().0 as usize)?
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
        Supervision::schedule(
            self.clone(),
            command.to_owned(),
            self.bash_limits().0 as usize,
        )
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
        Ok((command, n.min(max) as usize))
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
/// The owner keeps the receiver from submission through process teardown.
/// This lets callers adjust or cancel even before the first poll.
pub(super) struct Supervision {
    pub control: ShellControl,
    changes: watch::Receiver<Option<Instant>>,
}
impl Supervision {
    pub fn new(seconds: usize) -> Result<Self> {
        validate(seconds as u64)?;
        let started = Instant::now();
        let (deadline, changes) =
            watch::channel(Some(started + Duration::from_secs(seconds as u64)));
        let control = ShellControl {
            started,
            deadline,
            output: Default::default(),
        };
        Ok(Self { control, changes })
    }
}

impl ShellControl {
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
    /// Whole seconds for countdowns. A positive fraction still has time left.
    pub fn remaining_seconds(&self) -> u64 {
        let left = self.remaining();
        left.as_secs() + u64::from(left.subsec_nanos() != 0)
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

impl Supervision {
    pub(super) fn schedule(
        workspace: Workspace,
        command: String,
        seconds: usize,
    ) -> Result<(ShellControl, impl Future<Output = Result<String>> + Send)> {
        ensure!(!command.trim().is_empty(), "expected a command");
        let supervision = Self::new(seconds)?;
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
        let until = (*changes.borrow()).context("stopped by user before launch")?;
        ensure!(until > Instant::now(), "timed out before launch");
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

#[tokio::test(start_paused = true)]
async fn expired_deadlines_do_not_start_a_process() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let ws = Workspace::new(dir.path())?;
    let supervisor = Supervision::new(30)?;
    supervisor.control.set_remaining(2)?;
    tokio::time::advance(Duration::from_secs(2)).await;
    let error = supervisor
        .run(&ws, "touch unwanted", |_| {
            panic!("launched expired command")
        })
        .await
        .unwrap_err();
    assert!(error.to_string().contains("timed out before launch"));
    assert!(!dir.path().join("unwanted").exists());
    Ok(())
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
    let message = Supervision::new(5)
        .unwrap()
        .supervise(launcher, |control| handle = Some(control))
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
    let Supervision {
        control,
        changes: _changes,
    } = Supervision::new(60).unwrap();
    tokio::time::advance(Duration::from_secs(45)).await;
    assert_eq!(control.elapsed(), Duration::from_secs(45));
    assert_eq!(control.remaining(), Duration::from_secs(15));
    control.set_remaining(120).unwrap();
    tokio::time::advance(Duration::from_secs(100)).await;
    assert_eq!(control.remaining(), Duration::from_secs(20));
    tokio::time::advance(Duration::from_millis(500)).await;
    assert_eq!(control.remaining_seconds(), 20);
    assert!(control.cancel());
    assert_eq!(control.remaining_seconds(), 0);
    assert!(!control.cancel());
    assert_eq!(control.remaining(), Duration::ZERO);
    assert!(control.set_remaining(10).is_err());
}

#[tokio::test]
async fn only_the_previewed_command_can_run_with_the_approved_deadline() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut ws = Workspace::new(dir.path())?;
    ws.set_shell_sandbox(false);
    ws.set_bash_timeout(Some(50))?;
    let args = serde_json::json!({"command": "printf approved"});
    let preview = ws.preview("bash", &args)?;
    ws.set_bash_timeout(Some(2))?;
    let result = ws
        .execute_checked("bash", &args, Some(preview), |control| {
            assert!(control.remaining_seconds() > 40);
        })
        .await?;
    assert_eq!(result, "approved");
    let preview = ws.preview("bash", &args)?;
    let result = ws
        .execute_checked(
            "bash",
            &serde_json::json!({"command": "touch changed"}),
            Some(preview),
            |_| {},
        )
        .await;
    assert!(result.is_err());
    assert!(!dir.path().join("changed").exists());
    let preview = ws.preview("bash", &args)?;
    ws.set_shell_sandbox(true);
    assert!(
        ws.execute_checked("bash", &args, Some(preview), |_| {})
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn command_exit_collects_buffered_output_without_waiting_for_other_writers() -> Result<()> {
    use std::os::unix::process::ExitStatusExt;
    use tokio::{io::AsyncWriteExt, net::UnixStream};
    let (mut writer, stdout) = UnixStream::pair()?;
    let (mut errors, stderr) = UnixStream::pair()?;
    writer.write_all(b"last line").await?;
    errors.write_all(b"diagnostic").await?;
    let output = Mutex::new(Output::default());
    let wait = std::future::ready(Ok(std::process::ExitStatus::from_raw(7 << 8)));
    let status = tokio::time::timeout(
        Duration::from_secs(1),
        collect(wait, stdout, stderr, &output),
    )
    .await??;
    assert_eq!(status.code(), Some(7));
    let text = output.into_inner().unwrap().finish();
    assert!(
        text.contains("last line") && text.contains("diagnostic"),
        "{text:?}"
    );
    Ok(())
}
