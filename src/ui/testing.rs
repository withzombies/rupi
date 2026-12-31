//! Tests drive real agent turns by replying at explicit inference boundaries.
use super::*;
use ratatui::{Terminal, backend::TestBackend};
use tokio::sync::oneshot;
pub(super) fn render(ui: &mut Ui, w: u16, h: u16) -> String {
    let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
    t.draw(|f| {
        if ui.panel == Panel::None {
            view::footer(f, ui)
        } else {
            view::panel(f, ui)
        }
    })
    .unwrap();
    t.backend()
        .buffer()
        .content
        .iter()
        .map(|c| c.symbol())
        .collect()
}

pub(super) fn shown(ui: &Ui) -> String {
    ui.pending
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n")
}

#[derive(Default)]
pub(super) struct MemoryClipboard(pub Option<clipboard::Content>);

impl clipboard::Clipboard for MemoryClipboard {
    fn copy(&mut self, text: &str) -> Result<&'static str> {
        ensure!(!text.is_empty(), "nothing to copy");
        self.0 = Some(clipboard::Content::Text(text.into()));
        Ok("Copied")
    }
    fn paste(&mut self) -> Result<clipboard::Content> {
        self.0.clone().context("empty test clipboard")
    }
}

pub(super) fn approval(ui: &mut Ui, who: &str, title: &str) -> oneshot::Receiver<bool> {
    let (prompt, reply) = Prompt::approval(title.into());
    ui.update(who.into(), Update::Input(prompt));
    reply
}

pub(super) fn key(ui: &mut Ui, code: K, modifiers: Mod) {
    assert!(
        ui.input(event::Event::Key(KeyEvent::new(code, modifiers)))
            .is_none()
    );
}

pub(super) fn ui() -> Ui {
    let settings = Settings {
        workspace: Workspace::new(".").unwrap(),
        access: Access::Ask,
        workers: Some(4),
        max_steps: 8,
        worker_worktrees: false,
        workflow: false,
        lsp_socket: None,
        max_requests: None,
        max_idle_steps: None,
        search: None,
    };
    Ui::new(
        settings,
        Mode::Chat,
        None,
        Catalog::default(),
        false,
        Box::<MemoryClipboard>::default(),
    )
}

/// A real workspace and sibling journal, both removed with the returned
/// directory. The provider is always driven in process.
pub(super) fn project() -> Result<(tempfile::TempDir, Ui, Script)> {
    let root = tempfile::tempdir()?;
    let workspace = root.path().join("workspace");
    std::fs::create_dir(&workspace)?;
    let (mut ui, script) = scripted_ui();
    ui.settings.workspace = Workspace::new(workspace)?;
    ui.journal = Some(sessions::Journal::new(
        root.path().join("logs"),
        ui.settings.workspace.root().into(),
    ));
    Ok((root, ui, script))
}

/// An editor-only test has no live provider even if it starts a task.
pub(super) fn ui_with_model() -> Ui {
    scripted_ui().0
}

fn choice() -> Choice {
    let mut endpoint = Endpoint::new(Api::OpenAi, "http://127.0.0.1:1/v1", None).unwrap();
    endpoint.set_max_concurrency(2).unwrap();
    let mut choice = Choice {
        vision: None,
        provider: "local".into(),
        id: "test".into(),
        loaded: true,
        endpoint,
        context: Some(8192),
        input_limit: None,
        output_limit: Some(3072),
    };
    choice.cap_output();
    choice
}

/// Rendering tests supply events directly without starting a provider.
pub(super) fn mark_busy(ui: &mut Ui, mode: Mode) -> bridge::Channel {
    let (tx, updates) = bridge::channel();
    let alive = tx.clone();
    ui.run = Some(turn::Running {
        recorder: sessions::Recorder::new(ui.settings.workspace.root(), ui.journal.as_ref()),
        purpose: turn::Purpose::Prompt(mode),
        task: Task::spawn(async move { alive.closed().await }),
        updates,
        access: tokio::sync::watch::channel(ui.settings.access).0,
        model: tokio::sync::watch::channel(choice()).0,
        lead: None,
        swarm: None,
    });
    tx
}

fn scripted_ui() -> (Ui, Script) {
    let mut ui = ui();
    let choice = choice();
    ui.choice = Some(choice.clone());
    ui.list.models.push(choice);
    let provider = script(&mut ui);
    (ui, provider)
}

pub(super) struct Inference {
    pub agent: String,
    pub users: Vec<String>,
    pub answers: Vec<String>,
    pub tools: Vec<String>,
    pub images: usize,
    pub results: Vec<ToolResult>,
    reply: oneshot::Sender<Result<Reply>>,
}
impl Inference {
    pub(super) async fn cancelled(&mut self) {
        tokio::time::timeout(Duration::from_secs(1), self.reply.closed())
            .await
            .expect("a detached request kept running");
    }

    pub fn fail(self, message: &str) {
        self.reply
            .send(Err(anyhow::anyhow!("{message}")))
            .expect("request cancelled");
    }
    pub fn call(self, name: &str, args: serde_json::Value) {
        self.reply
            .send(Ok(Reply {
                calls: vec![Call {
                    id: "script".into(),
                    name: name.into(),
                    args,
                }],
                ..Default::default()
            }))
            .expect("request cancelled");
    }
    pub fn answer(self, text: &str) {
        self.reply
            .send(Ok(Reply {
                text: text.into(),
                ..Default::default()
            }))
            .expect("request cancelled");
    }
}
struct Scripted(mpsc::UnboundedSender<Inference>);

#[async_trait::async_trait]
impl Model for Scripted {
    async fn complete(&self, request: Request<'_>) -> Result<Reply> {
        // Existing UI scripts supply the approved text. Echo it for the
        // private review pass. Terminal tests drive both responses separately.
        if let [.., Message::Assistant(draft), Message::User(check)] = request.messages
            && check.starts_with("[rupi plan self-review]")
        {
            assert!(request.tools.is_empty());
            return Ok(Reply {
                text: draft.text.clone(),
                ..Default::default()
            });
        }
        let (reply, response) = oneshot::channel();
        let results = request
            .messages
            .iter()
            .rev()
            .find_map(|m| match m {
                Message::Results(results) => Some(results.clone()),
                _ => None,
            })
            .unwrap_or_default();
        let images = request
            .messages
            .iter()
            .map(|m| match m {
                Message::UserImages { images, .. } => images.len(),
                _ => 0,
            })
            .sum();
        let users = request
            .messages
            .iter()
            .filter_map(|m| match m {
                Message::User(text) | Message::UserImages { text, .. } => Some(text.clone()),
                _ => None,
            })
            .collect();
        self.0
            .send(Inference {
                agent: request.agent.to_owned(),
                tools: request.tools.iter().map(|tool| tool.name.clone()).collect(),
                answers: request
                    .messages
                    .iter()
                    .filter_map(|message| match message {
                        Message::Assistant(reply) => Some(reply.text.clone()),
                        _ => None,
                    })
                    .collect(),
                users,
                images,
                results,
                reply,
            })
            .map_err(|_| anyhow::anyhow!("script ended"))?;
        response.await?
    }
}

pub(super) struct Script(mpsc::UnboundedReceiver<Inference>);

fn script(ui: &mut Ui) -> Script {
    let (tx, rx) = mpsc::unbounded_channel();
    ui.model_for = Arc::new(move |_, _| Arc::new(Scripted(tx.clone())));
    Script(rx)
}

impl Script {
    pub(super) async fn suggestion_request(&mut self) -> Inference {
        let request = tokio::time::timeout(Duration::from_secs(5), self.0.recv())
            .await
            .expect("suggestion did not start")
            .expect("suggestion provider closed");
        assert!(request.tools.is_empty());
        assert!(request.users[0].contains("Previous user request"));
        request
    }

    pub(super) async fn suggest(&mut self, ui: &mut Ui, reply: &str) {
        self.suggestion_request().await.answer(reply);
        tokio::time::timeout(Duration::from_secs(5), async {
            while ui.tick().await.is_some() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("suggestion did not settle");
    }

    pub(super) async fn pump_until(
        &mut self,
        ui: &mut Ui,
        ready: impl Fn(&Ui) -> bool,
    ) -> Option<Inference> {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                ui.tick().await;
                if !ui.busy() || ready(ui) {
                    return None;
                }
                tokio::select! {
                    biased;
                    update = ui.run.as_mut().unwrap().updates.recv() => {
                        let (who, update) = update.expect("agent exited without finishing");
                        ui.update(who, update);
                    }
                    request = self.0.recv() => return Some(request.expect("script disconnected")),
                }
            }
        })
        .await
        .expect("agent did not reach the expected interaction")
    }
    pub async fn prompt(&mut self, ui: &mut Ui) {
        assert!(
            self.pump_until(ui, |ui| !ui.inputs.is_empty())
                .await
                .is_none(),
            "inference arrived before user interaction"
        );
        assert!(
            !ui.inputs.is_empty(),
            "turn ended before input was requested"
        );
    }

    /// Finish the current turn through the real agent, stopping before the
    /// next queued turn asks for its own response.
    pub async fn complete(&mut self, ui: &mut Ui, answer: &str) {
        let id = ui.run.as_ref().expect("no active turn").task.id();
        self.next(ui).await.answer(answer);
        let extra = self
            .pump_until(ui, |ui| {
                ui.run.as_ref().is_some_and(|run| run.task.id() != id)
            })
            .await;
        assert!(
            extra.is_none(),
            "unexpected extra inference in the same turn"
        );
        assert_eq!(ui.last_answer, answer, "{}", ui.last_error);
    }
    pub async fn next(&mut self, ui: &mut Ui) -> Inference {
        self.pump_until(ui, |_| false)
            .await
            .unwrap_or_else(|| panic!("expected inference, got {}", ui.last_error))
    }
    async fn idle(&mut self, ui: &mut Ui) {
        assert!(
            self.pump_until(ui, |_| false).await.is_none(),
            "unexpected extra inference"
        );
    }
    pub async fn failed(&mut self, ui: &mut Ui, expected: &str) {
        self.idle(ui).await;
        assert!(ui.last_error.contains(expected), "{}", ui.last_error);
    }
    pub async fn finish(&mut self, ui: &mut Ui, expected: &str) {
        self.idle(ui).await;
        // A recovered tool error remains available to /copy error.
        assert_eq!(ui.last_answer, expected, "{}", ui.last_error);
    }
}

#[tokio::test]
async fn retry_replaces_only_the_inflight_request_and_preserves_the_draft() -> Result<()> {
    let (_root, mut ui, mut model) = project()?;
    ui.submit("original");
    let old = model.next(&mut ui).await;
    ui.edit = editor("still drafting");
    ui.commands.set_live("/retry");
    ui.key(KeyEvent::new(K::Enter, Mod::NONE));
    let retry = model.next(&mut ui).await;
    assert!(old.reply.is_closed());
    assert_eq!(retry.users, old.users);
    retry.answer("answer");
    model.finish(&mut ui, "answer").await;
    assert_eq!(ui.edit.lines(), ["still drafting"]);
    assert_eq!(ui.last_answer, "answer");
    Ok(())
}

#[tokio::test]
async fn cancelling_an_inflight_request_preserves_its_job_notification() -> Result<()> {
    let (_root, mut ui, mut model) = project()?;
    ui.submit("/bg printf job-output");
    wait_for_jobs(&ui).await?;
    assert_eq!(ui.session.jobs.notifications().len(), 1);
    ui.submit("check the job");
    let original = model.next(&mut ui).await;
    assert!(original.users[0].starts_with("[Background Bash result"));
    assert!(original.users[0].ends_with("job-output"));
    ui.key(KeyEvent::new(K::Esc, Mod::NONE));
    ui.submit("retry");
    let retry = model.next(&mut ui).await;
    assert_eq!(retry.users, [original.users[0].as_str(), "retry"]);
    retry.answer("ok");
    model.finish(&mut ui, "ok").await;
    assert!(ui.session.jobs.notifications().is_empty());
    Ok(())
}

pub(super) async fn wait_for_jobs(ui: &Ui) -> Result<()> {
    tokio::time::timeout(Duration::from_secs(5), async {
        while ui.session.jobs.running() != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await?;
    Ok(())
}

#[tokio::test]
async fn dropping_the_terminal_cancels_the_current_model_request() -> Result<()> {
    let (_root, mut ui, mut model) = project()?;
    ui.submit("/plan design an endpoint");
    let mut pending = model.next(&mut ui).await;
    drop(ui);
    pending.cancelled().await;
    Ok(())
}

pub(super) fn copied(ui: &mut Ui) -> String {
    let clipboard::Content::Text(text) = ui.clipboard.paste().unwrap() else {
        panic!("expected text")
    };
    text
}
