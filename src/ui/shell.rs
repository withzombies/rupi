//! Only an explicit Enter in the main editor runs a user shell. Keep it
//! independent of the agent job, its event channel and its permissions.
use super::*;
use futures_util::{FutureExt, future::Shared};
use tokio::sync::oneshot;

/// Capture the commands that preceded a prompt at submission time, even
/// when that prompt will run later. A failed steer can keep the same draft.
#[derive(Default, Clone)]
pub(super) struct Staged(Vec<Shared<oneshot::Receiver<String>>>);

impl Staged {
    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn append(&mut self, other: &mut Self) {
        self.0.append(&mut other.0);
    }

    pub async fn resolve(self) -> Vec<String> {
        let mut results = Vec::with_capacity(self.len());
        for command in self.0 {
            results.push(
                command
                    .await
                    .unwrap_or_else(|_| "[User command interrupted]".into()),
            );
        }
        results
    }
}

pub(super) struct Running {
    task: JoinHandle<Result<String>>,
    control: tools::ShellControl,
    pub private: bool,
}

impl Running {
    pub fn control(&self) -> Option<&tools::ShellControl> {
        self.control.active().then_some(&self.control)
    }

    pub fn stop(&self) {
        self.control.cancel();
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        // A detached JoinHandle would let a command outlive /new or /quit.
        self.task.abort();
    }
}

impl Ui {
    pub(super) fn shell_draft(&self) -> bool {
        self.edit.lines()[0].starts_with('!')
    }

    pub(super) fn run_command(&mut self, draft: &str) {
        let (prefix, private) = if draft.starts_with("!!") {
            ("!!", true)
        } else {
            ("!", false)
        };
        let command = self.pastes.expand(&draft[prefix.len()..]);
        if command.trim().is_empty() {
            self.hint = "Type a command after ! or !!".into();
            return;
        }
        if self.user_shell.is_some() {
            self.hint = "Your command is still running · Esc stops it · draft kept".into();
            return;
        }
        let workspace = &self.settings.workspace;
        let (control, run) = match workspace.prepare_bash(&command) {
            Ok(prepared) => prepared,
            Err(error) => {
                self.hint = format!("{error:#}");
                return;
            }
        };
        let scope = if workspace.shell_sandbox() {
            "sandbox"
        } else {
            "host"
        };
        let shared = if private {
            self.history.reset();
            None
        } else {
            let (tx, rx) = oneshot::channel();
            self.staged.0.push(rx.shared());
            self.history.push_shell(&command);
            Some(tx)
        };
        self.edit = editor("");
        let visibility = if private {
            "private"
        } else {
            "share with next message"
        };
        self.note(format!("  {draft}  · {scope} · {visibility}"), LILAC);
        let task = tokio::spawn(async move {
            let result = run.await;
            if let Some(tx) = shared {
                let (status, output) = match &result {
                    Ok(output) => ("exit 0", output.clone()),
                    Err(error) => ("failed", format!("{error:#}")),
                };
                let _ = tx.send(format!(
                    "[User command · Bash · {scope} · {status}]\n$ {command}\n[Command output for reference]\n{output}"
                ));
            }
            result
        });
        self.user_shell = Some(Running {
            task,
            control,
            private,
        });
    }

    pub(super) async fn poll_command(&mut self) {
        if !self
            .user_shell
            .as_ref()
            .is_some_and(|run| run.task.is_finished())
        {
            return;
        }
        let mut run = self.user_shell.take().unwrap();
        match (&mut run.task).await {
            Ok(Ok(output)) if output.is_empty() => self.note("  ✓ exit 0", MINT),
            Ok(Ok(output)) => self.note(output, Color::Reset),
            Ok(Err(error)) => self.note(format!("  ! {error:#}"), Color::LightRed),
            Err(error) if error.is_cancelled() => self.note("  Command stopped", GOLD),
            Err(error) => self.note(format!("  ! {error}"), Color::LightRed),
        }
    }
}

#[cfg(test)]
mod tests;
