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
mod tests {
    use super::*;
    use crate::ui::{testing::ui, view::tests::render};

    fn enter(ui: &mut Ui, text: &str) {
        ui.edit = editor(text);
        assert!(ui.key(KeyEvent::new(K::Enter, Mod::NONE)).is_none());
    }

    async fn finish(ui: &mut Ui) {
        tokio::time::timeout(Duration::from_secs(5), async {
            while ui.user_shell.is_some() {
                ui.poll_command().await;
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn direct_commands_can_be_retimed_and_stopped_before_launch() -> Result<()> {
        let (_dir, mut ui, _model) = testing::project()?;
        ui.settings.workspace.set_shell_sandbox(false);
        for prefix in ["!", "!!"] {
            enter(&mut ui, &format!("{prefix}touch should-not-run"));
            // Current-thread runtime, no yield between Enter and control.
            ui.bash_command("/timeout", "you 45");
            assert_eq!(ui.hint, "you · 45s left");
            assert_eq!(ui.shells().next().unwrap().1.remaining_seconds(), 45);
            ui.bash_command("/kill", "you");
            assert_eq!(ui.hint, "Stopping your command");
            finish(&mut ui).await;
            assert!(!ui.settings.workspace.root().join("should-not-run").exists());
            let staged = std::mem::take(&mut ui.staged).resolve().await;
            if prefix == "!!" {
                assert!(staged.is_empty());
            } else {
                assert_eq!(staged.len(), 1);
                assert!(staged[0].contains("stopped by user before launch"));
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn direct_commands_need_no_model_or_permission_and_only_share_on_submit() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut ui = ui();
        ui.settings.workspace = Workspace::new(dir.path())?;
        ui.settings.workspace.set_shell_sandbox(false);
        ui.settings.access = Access::Read;
        ui.mode = Mode::Plan;
        enter(&mut ui, "!printf 'hello' > sample; cat sample");
        assert!(!ui.busy() && ui.inputs.is_empty());
        finish(&mut ui).await;
        assert_eq!(std::fs::read_to_string(dir.path().join("sample"))?, "hello");
        assert!(ui.session.messages.is_empty());
        assert!(render(&mut ui, 90, 6).contains("1 command staged"));
        ui.session.jobs.retain_logs(true);
        enter(&mut ui, "!!printf hidden >&2; exit 7");
        finish(&mut ui).await;
        assert!(ui.pending.iter().any(|s| s.to_string().contains("hidden")));
        assert!(ui.history.search("hidden").is_empty());
        ui.key(KeyEvent::new(K::Up, Mod::NONE));
        assert!(ui.shell_draft());
        assert_eq!(ui.edit.lines(), ["!printf 'hello' > sample; cat sample"]);
        ui.key(KeyEvent::new(K::Down, Mod::NONE));
        assert!(ui.session.jobs.log("#1", "hidden", 0).is_err());
        assert!(ui.last_error.is_empty());
        assert_eq!(ui.staged.len(), 1);
        ui.submit("missing model");
        assert_eq!(ui.staged.len(), 1);
        let results = ui.staged.clone().resolve().await;
        assert!(results[0].contains("host · exit 0") && results[0].ends_with("hello"));
        assert!(!results[0].contains("hidden"));
        ui.clear();
        assert_eq!(ui.staged.len(), 0);
        Ok(())
    }

    #[tokio::test]
    async fn a_private_paste_cannot_be_sent_to_the_lead_or_tab_queue() {
        let mut ui = ui();
        ui.job = Some(tokio::spawn(std::future::pending()));
        ui.paste_text(&format!("!!printf private_result # {}", "x".repeat(2000)));
        assert!(ui.edit.lines()[0].starts_with("!![pasted "));
        assert!(render(&mut ui, 72, 6).contains("sandbox · private"));
        ui.key(KeyEvent::new(K::Tab, Mod::NONE));
        assert!(ui.queue.items.is_empty() && ui.shell_draft());
        ui.key(KeyEvent::new(K::Enter, Mod::NONE));
        finish(&mut ui).await;
        assert!(ui.pending.iter().any(|s| s.to_string() == "private_result"));
        assert!(ui.session.messages.is_empty() && ui.busy());
        assert_eq!(ui.staged.len(), 0);
        assert!(ui.history.search("private_result").is_empty());
        ui.cancel();
    }

    #[tokio::test]
    async fn queued_turn_owns_its_shell_results_and_recall_keeps_them_in_order() {
        let mut ui = ui();
        ui.job = Some(tokio::spawn(std::future::pending()));
        enter(&mut ui, "!printf first");
        ui.edit = editor("explain");
        ui.key(KeyEvent::new(K::Tab, Mod::NONE));
        assert_eq!(ui.staged.len(), 0);
        finish(&mut ui).await;
        enter(&mut ui, "!printf second >&2; exit 3");
        finish(&mut ui).await;
        assert_eq!(ui.staged.len(), 1);
        ui.recall_queued();
        assert_eq!(ui.edit.lines(), ["explain"]);
        let results = std::mem::take(&mut ui.staged).resolve().await;
        assert_eq!(results.len(), 2);
        assert!(results[0].ends_with("first"));
        assert!(results[1].contains("exit status: 3") && results[1].ends_with("second"));
        ui.cancel();
    }

    #[tokio::test]
    async fn escape_stops_only_the_user_shell_and_keeps_the_partial_result() {
        let mut ui = ui();
        ui.job = Some(tokio::spawn(std::future::pending()));
        enter(&mut ui, "!printf partial; sleep 30");
        tokio::time::timeout(Duration::from_secs(4), async {
            while !ui
                .shells()
                .any(|(n, s)| n == "you" && s.recent() == "partial")
            {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        ui.bash_command("/timeout", "you 60");
        assert!(ui.shells().next().unwrap().1.remaining().as_secs() > 30);
        let frame = render(&mut ui, 80, 6);
        assert!(
            frame.contains("you") && frame.contains("partial"),
            "{frame}"
        );
        ui.key(KeyEvent::new(K::Esc, Mod::NONE));
        finish(&mut ui).await;
        let results = std::mem::take(&mut ui.staged).resolve().await;
        assert!(results[0].contains("stopped by user") && results[0].ends_with("partial"));
        assert!(ui.busy());
        ui.cancel();
    }

    #[test]
    fn a_space_escapes_the_prefix_and_empty_commands_keep_the_draft() {
        let mut ui = ui();
        enter(&mut ui, "!!   ");
        assert!(ui.user_shell.is_none() && !ui.edit.is_empty());
        ui.edit = editor(" !literal");
        assert_eq!(
            ui.key(KeyEvent::new(K::Enter, Mod::NONE)).as_deref(),
            Some(" !literal")
        );
    }
}
