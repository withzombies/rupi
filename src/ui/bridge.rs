use super::*;
use tokio::sync::oneshot;
mod channel;
pub(super) use channel::{Channel, channel};

pub(super) enum Update {
    Operation(crate::operations::Operation),
    Changes(String),
    Context(context::HistorySize, u64),
    PromptUsage(u64),
    Inference(Instant, oneshot::Sender<()>),
    Phase(Phase),
    Lead(LeadInput),
    Swarm(SwarmInput),
    Shell(tools::ShellControl),
    Text(String, bool, Instant),
    Batch(channel::Batch),
    Preparing(String, usize, usize, Instant),
    Draft(code::Draft),
    Tool(Call),
    Result(ToolResult, Option<String>),
    Start(String),
    WorkerFailed(String),
    WorkerCancelled(String),
    Done,
    Review,
    Note(String),
    Post(Post, PostKind),
    Plan(Vec<Todo>),
    Usage(Option<u64>, usize, Instant),
    Input(Prompt),
    Finished(Session, Result<String>),
}
// Capture timing at the producer. Rendering, clipboard work or model
// discovery can keep the terminal from draining the channel immediately.
impl Update {
    pub fn text(text: String, thinking: bool) -> Self {
        Self::Text(text, thinking, Instant::now())
    }
    pub fn preparing(name: String, bytes: usize, added: usize) -> Self {
        Self::Preparing(name, bytes, added, Instant::now())
    }
    pub fn usage(tokens: Option<u64>, bytes: usize) -> Self {
        Self::Usage(tokens, bytes, Instant::now())
    }
}

pub(super) struct Bridge(pub Channel, pub sessions::Recorder);
impl Bridge {
    fn record<T>(&self, who: &str, result: Result<T>) -> Option<T> {
        result
            .inspect_err(|e| {
                let _ = self.0.send((
                    who.into(),
                    Update::Note(format!("Session write failed: {e:#}")),
                ));
            })
            .ok()
    }

    async fn input<T>(&self, who: &str, (mut p, rx): (Prompt, oneshot::Receiver<T>)) -> Option<T> {
        p.title = format!("{who}  ·  {}", p.title);
        self.0.send((who.into(), Update::Input(p))).ok()?;
        rx.await.ok()
    }
}
#[async_trait::async_trait]
impl Observer for Bridge {
    fn inferred(&self, who: &str, reply: &Reply) {
        self.record(who, self.1.inferred(who, reply));
    }
    fn phase(&self, who: &str, phase: RunPhase) {
        let display = match phase {
            RunPhase::PlanningAssignments => Some(Phase::Assigning),
            RunPhase::Resting(d) => Some(Phase::Resting(Instant::now() + d)),
            RunPhase::WaitingForBoard(d) => Some(Phase::BoardWait(Instant::now() + d)),
            _ => None,
        };
        if let Some(display) = display {
            let _ = self.0.send((who.into(), Update::Phase(display)));
        }
        self.record(who, self.1.phase(who, phase));
    }
    fn admitted(&self, text: &str) {
        self.record("lead", self.1.admitted(text));
    }
    fn lead_input(&self, input: LeadInput) {
        let _ = self.0.send(("lead".into(), Update::Lead(input)));
    }
    async fn shell_boundary(&self, who: &str, call: &Call, phase: ShellPhase) {
        self.1.shell_boundary(who, call, phase).await;
    }
    fn board_post(&self, who: &str, post: &Post, kind: PostKind) {
        self.record(who, self.1.observe(who, &Event::Post(post)));
        let _ = self.0.send((who.into(), Update::Post(post.clone(), kind)));
    }
    fn event(&self, who: &str, event: Event<'_>) {
        let (operations, saved) = self.1.operations(who, &event);
        self.record(who, saved);
        for op in operations {
            let _ = self.0.send((op.agent.clone(), Update::Operation(op)));
        }
        let recap = self.record(who, self.1.observe(who, &event)).flatten();
        let u = match event {
            Event::Shell(control) => Update::Shell(control),
            Event::Swarm(input) => Update::Swarm(input),
            Event::Delta(s) => Update::text(clean(s), false),
            Event::Thinking(s) => Update::text(clean(s), true),
            Event::Usage { tokens, bytes } => Update::usage(tokens, bytes),
            Event::Plan(t) => Update::Plan(t.to_vec()),
            Event::Preparing(p) => Update::preparing(short(p.name, 48), p.bytes, p.added),
            Event::Tool(c) => Update::Tool(c.clone()),
            Event::FinishDecision { .. } => return,
            Event::Result(t) => Update::Result(t.clone(), recap),
            Event::Post(p) => Update::Post(p.clone(), PostKind::Update),
            Event::Start(task) => Update::Start(clean(task)),
            Event::WorkerFailed(reason) => Update::WorkerFailed(clean(reason)),
            Event::WorkerCancelled(reason) => Update::WorkerCancelled(clean(reason)),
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
    async fn ask_with_recommendation(
        &self,
        who: &str,
        q: &str,
        opts: &[String],
        recommendation: Option<Recommendation>,
    ) -> Option<String> {
        self.input(
            who,
            Prompt::question(
                clean(q),
                opts.iter().map(|s| clean(s)).collect(),
                recommendation,
            ),
        )
        .await
        .flatten()
    }
    async fn approve_preview(&self, who: &str, c: &Call, preview: &tools::Preview) -> bool {
        let mut title = describe(&c.name, preview, &self.1.root);
        if c.is_background_shell() {
            title.insert_str(0, "Background command · continues after this turn\n");
        }
        self.input(who, Prompt::approval(title))
            .await
            .unwrap_or(false)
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
            "Run Bash {}?  ·  {}\n{}\n\n$ {}",
            if *sandboxed { "in sandbox" } else { "on host" },
            if *timeout == 0 {
                "no timeout".into()
            } else {
                format!("{timeout}s limit")
            },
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

#[cfg(test)]
mod tests;
