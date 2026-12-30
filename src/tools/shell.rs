//! A shell belongs to a single tool call. Only its observer can change a live
//! deadline. Each worker shares the workspace policy for future commands.
use super::{MAX, Workspace, field};
use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, atomic::Ordering},
    time::{Duration, Instant},
};
use tokio::{io::AsyncReadExt, sync::watch};

pub(super) const DEFAULT_LIMITS: (u64, u64) = (120, 600);

fn validate(seconds: u64) -> Result<()> {
    ensure!((1..=86400).contains(&seconds), "expected 1–86400 seconds");
    Ok(())
}

impl Workspace {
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
    pub(super) fn bash_timeout(&self, args: &Value) -> Result<usize> {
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
    pub fn active(&self) -> bool {
        !self.deadline.is_closed() && self.deadline.borrow().is_some()
    }
    pub fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }
    pub fn remaining(&self) -> Duration {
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
    args: &Value,
    timeout: usize,
    started: impl FnOnce(ShellControl),
) -> Result<String> {
    let scratch = tempfile::tempdir()?;
    let mut launcher = crate::sandbox::shell(&workspace.roots, &scratch.path().canonicalize()?)?;
    if workspace.scratch.is_some() {
        launcher.env("TMPDIR", workspace.roots.last().unwrap());
    }
    let mut child = launcher
        .arg(crate::sandbox::script(field(args, "command")?))
        .process_group(0)
        .kill_on_drop(true)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .context(
            "sandbox launch failed (requires sandbox-exec on macOS or /usr/bin/bwrap on Linux)",
        )?;
    let group = ProcessGroup(nix::unistd::Pid::from_raw(
        child.id().context("no pid")? as i32
    ));
    let mut stdout = child.stdout.take().context("no stdout")?;
    let now = Instant::now();
    let (deadline, mut changes) = watch::channel(Some(now + Duration::from_secs(timeout as u64)));
    let control = ShellControl {
        started: now,
        deadline,
        output: Default::default(),
    };
    started(control.clone());

    // Poll a single drain/wait future, even when the user changes the timer.
    // Keep diagnostics in a bounded buffer outside it so timeouts retain output.
    let result = {
        let complete = async {
            let mut buf = [0; 8192];
            loop {
                let n = stdout.read(&mut buf).await?;
                if n == 0 {
                    break;
                }
                control.output.lock().unwrap().append(&buf[..n]);
            }
            child.wait().await
        };
        tokio::pin!(complete);
        loop {
            let Some(until) = *changes.borrow_and_update() else {
                break Err("stopped by user");
            };
            tokio::select! {
                biased;
                _ = changes.changed() => continue,
                _ = tokio::time::sleep_until(until.into()) => break Err("timed out"),
                status = &mut complete => break Ok(status?),
            }
        }
    };
    drop(changes);
    drop(group);
    if result.is_err() {
        // Reap the launcher before handing control back to the agent.
        let _ = child.wait().await;
    }
    let text = std::mem::take(&mut *control.output.lock().unwrap()).finish();
    match result {
        Ok(status) if status.success() => Ok(text),
        Ok(status) => bail!("{status}\n{text}"),
        Err(reason) => bail!(
            "bash {reason} after {}s. Process group stopped. Do not repeat unchanged.\n{text}",
            now.elapsed().as_secs()
        ),
    }
}

/// Preserve the start and the latest diagnostics from verbose compilers.
#[derive(Default)]
struct Output {
    first: Vec<u8>,
    last: VecDeque<u8>,
    omitted: bool,
}
impl Output {
    fn append(&mut self, buf: &[u8]) {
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
