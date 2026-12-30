//! Tests drive real agent turns by replying at explicit inference boundaries.
use super::*;
use tokio::sync::oneshot;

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

pub(super) fn ui() -> Ui {
    let settings = Settings {
        workspace: Workspace::new(".").unwrap(),
        access: Access::Ask,
        workers: 4,
        max_steps: 8,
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

pub(super) fn ui_with_model() -> Ui {
    let mut ui = ui();
    let mut endpoint = Endpoint::new(Api::OpenAi, "http://127.0.0.1:1/v1", None).unwrap();
    endpoint.set_max_concurrency(2).unwrap();
    let choice = Choice {
        vision: None,
        provider: "local".into(),
        id: "test".into(),
        loaded: true,
        endpoint,
        context: Some(8192),
        input_limit: None,
        output_limit: Some(3072),
    };
    // Tests that drive the editor alone must never initiate HTTP requests.
    drop(script(&mut ui));
    ui.choice = Some(choice.clone());
    ui.list.models.push(choice);
    ui
}

pub(super) struct Inference {
    pub users: Vec<String>,
    pub images: usize,
    pub results: Vec<ToolResult>,
    reply: oneshot::Sender<Result<Reply>>,
}
impl Inference {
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

pub(super) fn script(ui: &mut Ui) -> Script {
    let (tx, rx) = mpsc::unbounded_channel();
    ui.model_for = Arc::new(move |_| Arc::new(Scripted(tx.clone())));
    Script(rx)
}

impl Script {
    async fn pump(&mut self, ui: &mut Ui) -> Option<Inference> {
        loop {
            ui.tick().await;
            if !ui.busy() {
                return None;
            }
            tokio::select! {
                biased;
                update = ui.rx.recv() => {
                    let (who, update) = update.expect("agent exited without finishing");
                    ui.update(who, update);
                }
                request = self.0.recv() => return Some(request.expect("script disconnected")),
            }
        }
    }
    pub async fn prompt(&mut self, ui: &mut Ui) {
        loop {
            ui.tick().await;
            if !ui.inputs.is_empty() {
                return;
            }
            assert!(ui.busy(), "turn ended before input was requested");
            tokio::select! {
                biased;
                update = ui.rx.recv() => {
                    let (who, update) = update.expect("expected user interaction");
                    ui.update(who, update);
                }
                _ = self.0.recv() => panic!("inference arrived before user interaction"),
            }
        }
    }
    pub async fn next(&mut self, ui: &mut Ui) -> Inference {
        self.pump(ui)
            .await
            .unwrap_or_else(|| panic!("expected inference, got {}", ui.last_error))
    }
    pub async fn failed(&mut self, ui: &mut Ui, expected: &str) {
        assert!(self.pump(ui).await.is_none(), "unexpected extra inference");
        assert!(ui.last_error.contains(expected), "{}", ui.last_error);
    }
    pub async fn finish(&mut self, ui: &mut Ui, expected: &str) {
        assert!(self.pump(ui).await.is_none(), "unexpected extra inference");
        // A recovered tool error remains available to /copy error.
        assert_eq!(ui.last_answer, expected, "{}", ui.last_error);
    }
}

#[tokio::test]
async fn retry_replaces_only_the_inflight_request_and_preserves_the_draft() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut ui = ui_with_model();
    ui.settings.workspace = Workspace::new(root.path())?;
    let mut model = script(&mut ui);
    tokio::time::timeout(Duration::from_secs(5), async {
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
    })
    .await?;
    assert_eq!(ui.edit.lines(), ["still drafting"]);
    assert_eq!(ui.last_answer, "answer");
    Ok(())
}

#[tokio::test]
async fn cancelling_an_inflight_request_preserves_its_job_notification() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut ui = ui_with_model();
    ui.settings.workspace = Workspace::new(root.path())?;
    let mut model = script(&mut ui);
    ui.submit("/bg printf job-output");
    tokio::time::timeout(Duration::from_secs(5), async {
        while ui.session.jobs.running() > 0 {
            tokio::task::yield_now().await;
        }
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
    })
    .await?;
    Ok(())
}
