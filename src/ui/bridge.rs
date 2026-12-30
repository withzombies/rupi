use super::*;
use tokio::sync::{mpsc::UnboundedSender, oneshot};

pub(super) enum Update {
    Changes(String),
    Context(u64, u64),
    Inference(tokio::time::Instant, oneshot::Sender<()>),
    Lead(LeadInput),
    Swarm(SwarmInput),
    Shell(tools::ShellControl),
    Text(String, bool),
    Preparing(String, usize, usize),
    Tool(Call),
    Result(ToolResult),
    Start(String),
    WorkerFailed(String),
    Done,
    Review,
    Note(String),
    Post(Post),
    Plan(Vec<Todo>),
    Usage(Option<u64>, usize),
    Input(Prompt),
    Finished(Session, Result<String>),
}
pub(super) struct Prompt {
    pub title: String,
    pub options: Vec<String>,
    pub permission: bool,
    pub answer: oneshot::Sender<Option<String>>,
}
pub(super) type Channel = UnboundedSender<(String, Update)>;
pub(super) struct Bridge(pub Channel, pub PathBuf, pub sessions::Recorder);
impl Bridge {
    async fn input(
        &self,
        who: &str,
        title: String,
        options: Vec<String>,
        permission: bool,
    ) -> Option<String> {
        let (tx, rx) = oneshot::channel();
        let p = Prompt {
            title: format!("{who}  ·  {title}"),
            options,
            permission,
            answer: tx,
        };
        self.0.send((who.into(), Update::Input(p))).ok()?;
        rx.await.ok().flatten()
    }
}
#[async_trait::async_trait]
impl Observer for Bridge {
    fn lead_input(&self, input: LeadInput) {
        let _ = self.0.send(("lead".into(), Update::Lead(input)));
    }
    fn event(&self, who: &str, event: Event<'_>) {
        if let Err(e) = self.2.observe(who, &event) {
            let _ = self.0.send((
                who.into(),
                Update::Note(format!("Session write failed: {e:#}")),
            ));
        }
        let u = match event {
            Event::Shell(control) => Update::Shell(control),
            Event::Swarm(input) => Update::Swarm(input),
            Event::Delta(s) => Update::Text(clean(s), false),
            Event::Thinking(s) => Update::Text(clean(s), true),
            Event::Usage { tokens, bytes } => Update::Usage(tokens, bytes),
            Event::Plan(t) => Update::Plan(t.to_vec()),
            Event::Preparing(p) => Update::Preparing(short(p.name, 48), p.bytes, p.added),
            Event::Tool(c) => Update::Tool(c.clone()),
            Event::Result(t) => Update::Result(t.clone()),
            Event::Post(p) => Update::Post(p.clone()),
            Event::Start(task) => Update::Start(clean(task)),
            Event::WorkerFailed(reason) => Update::WorkerFailed(clean(reason)),
            Event::Done => Update::Done,
            Event::Review => Update::Review,
            Event::Next(s) => Update::Note(format!("Next  {}", clean(s))),
            Event::Stop(s) => Update::Note(clean(s)),
            Event::Error(s) if who == "you" => Update::Note(clean(s)),
            Event::Error(_) => return,
        };
        let _ = self.0.send((who.into(), u));
    }
    fn can_ask(&self) -> bool {
        true
    }
    async fn ask(&self, who: &str, q: &str, opts: &[String]) -> Option<String> {
        self.input(
            who,
            clean(q),
            opts.iter().map(|s| clean(s)).collect(),
            false,
        )
        .await
    }
    async fn approve_preview(&self, who: &str, c: &Call, preview: &tools::Preview) -> bool {
        self.input(
            who,
            if c.name == "bash" && c.args["background"] == true {
                format!(
                    "Background command · continues after this turn\n{}",
                    describe(&c.name, preview, &self.1)
                )
            } else {
                describe(&c.name, preview, &self.1)
            },
            vec!["Deny".into(), "Allow once".into()],
            true,
        )
        .await
        .as_deref()
            == Some("Allow once")
    }
}

fn describe(name: &str, preview: &tools::Preview, root: &std::path::Path) -> String {
    match preview {
        tools::Preview::Shell {
            sandboxed,
            cwd,
            command,
            timeout,
        } => format!(
            "Run Bash {}?  ·  {timeout}s limit\n{}\n\n$ {}",
            if *sandboxed { "in sandbox" } else { "on host" },
            clean(&cwd.display().to_string()),
            clean(command)
        ),
        tools::Preview::File {
            path,
            before,
            after,
        } => {
            let verb = if name == "edit" {
                "Edit"
            } else if before.is_some() {
                "Overwrite"
            } else {
                "Create"
            };
            let diff = similar::TextDiff::configure()
                .timeout(Duration::from_millis(200))
                .diff_lines(before.as_deref().unwrap_or(""), after.as_str());
            let mut added = 0;
            let mut removed = 0;
            for c in diff.iter_all_changes() {
                match c.tag() {
                    similar::ChangeTag::Insert => added += 1,
                    similar::ChangeTag::Delete => removed += 1,
                    _ => (),
                }
            }
            let patch = diff.unified_diff().context_radius(2).to_string();
            let patch = if patch.is_empty() {
                "No text changes".into()
            } else {
                clean(&patch)
            };
            format!(
                "{verb} file?  +{added} −{removed}\n{}\n\n{patch}",
                clean(
                    &path
                        .strip_prefix(root)
                        .unwrap_or(path)
                        .display()
                        .to_string()
                )
            )
        }
    }
}
#[test]
fn approval_is_a_reviewable_diff() {
    let text = describe(
        "edit",
        &tools::Preview::File {
            path: "/work/lib.rs".into(),
            before: Some("a\nb\n".into()),
            after: "a\nc\n".into(),
        },
        std::path::Path::new("/work"),
    );
    assert!(text.contains("lib.rs") && !text.contains("/work"));
    assert!(text.contains("Edit file?") && text.contains("-b\n+c") && text.contains("+1 −1"));
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn steering_dismisses_a_real_approval_and_preserves_a_later_draft() -> Result<()> {
        let root = tempfile::tempdir()?;
        let mut ui = testing::ui_with_model();
        ui.settings.workspace = Workspace::new(root.path())?;
        let mut script = testing::script(&mut ui);
        tokio::time::timeout(Duration::from_secs(4), async {
            ui.submit("make a change");
            script
                .next(&mut ui)
                .await
                .call("write", json!({"path":"old.txt","content":"draft"}));
            script.prompt(&mut ui).await;
            assert!(ui.panel == Panel::Question);
            assert!(ui.inputs[0].permission && ui.inputs[0].title.contains("old.txt"));
            ui.key(KeyEvent::new(K::F(2), Mod::NONE));
            ui.paste_text("hold off");
            ui.key(KeyEvent::new(K::Enter, Mod::NONE));
            ui.edit = editor("draft after correction");
            let reconsider = script.next(&mut ui).await;
            assert_eq!(reconsider.users.last().unwrap(), "hold off");
            assert!(reconsider.results[0].error);
            assert!(
                ui.panel == Panel::None && ui.inputs.is_empty(),
                "approval stayed open"
            );
            assert_eq!(ui.edit.lines(), ["draft after correction"]);
            reconsider.answer("stopped");
            script.finish(&mut ui, "stopped").await;
        })
        .await?;
        assert!(!root.path().join("old.txt").exists());
        Ok(())
    }
    #[tokio::test]
    async fn queued_turn_is_persisted_while_the_agent_waits_for_an_answer() -> Result<()> {
        let root = tempfile::tempdir()?;
        let logs = tempfile::tempdir()?;
        let mut ui = testing::ui_with_model();
        ui.settings.workspace = Workspace::new(root.path())?;
        ui.journal = Some(sessions::Journal::new(
            logs.path().into(),
            ui.settings.workspace.root().into(),
        ));
        let mut script = testing::script(&mut ui);
        tokio::time::timeout(Duration::from_secs(4), async {
            ui.submit("/queue save on");
            ui.submit("ask a question");
            let first = script.next(&mut ui).await;
            ui.edit = editor("next");
            ui.key(KeyEvent::new(K::Tab, Mod::NONE));
            first.call(
                "ask_user",
                json!({"question":"Which color?","options":["red","blue"]}),
            );
            script.prompt(&mut ui).await;
            assert!(!ui.inputs[0].permission);
            let saved = ui.journal.as_ref().unwrap().load("latest").unwrap();
            assert_eq!(saved.waiting, Some(vec![("next".into(), Mode::Chat)]));
            ui.key(KeyEvent::new(K::Tab, Mod::NONE));
            ui.key(KeyEvent::new(K::Enter, Mod::NONE));
            let reply = script.next(&mut ui).await;
            assert_eq!(reply.results[0].content, "blue");
            reply.answer("picked");
            let queued = script.next(&mut ui).await;
            assert_eq!(queued.users.last().unwrap(), "next");
            queued.answer("done");
            script.finish(&mut ui, "done").await;
        })
        .await?;
        Ok(())
    }
}
