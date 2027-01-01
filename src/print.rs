//! One-shot execution. Tool results and final answers go to stdout while
//! optional human-readable progress remains on stderr.
use super::*;

struct Print {
    json: bool,
    outcomes: OutcomeLog,
    progress: Progress,
}

/// Time only inference, including any queueing at the endpoint. Keep a
/// single future alive so a progress tick can never replay a model request.
struct VerboseModel(Arc<dyn Model>);

#[async_trait::async_trait]
impl Model for VerboseModel {
    fn separate_worker_context(&self) -> bool {
        self.0.separate_worker_context()
    }
    fn worker_roster_boundary(&self) -> bool {
        self.0.worker_roster_boundary()
    }
    fn worker_prefill_timeout(&self, batch_size: usize) -> std::time::Duration {
        self.0.worker_prefill_timeout(batch_size)
    }
    fn worker_project_prefill_timeout(&self, batch_size: usize) -> std::time::Duration {
        self.0.worker_project_prefill_timeout(batch_size)
    }
    async fn complete(&self, r: Request<'_>) -> Result<Reply> {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::time::{Duration, Instant, sleep};
        let start = Instant::now();
        let bytes = AtomicUsize::new(0);
        let who = clean(r.agent);
        let request = async {
            self.0
                .complete(Request {
                    delta: &|s| {
                        bytes.fetch_add(s.len(), Ordering::Relaxed);
                        (r.delta)(s);
                    },
                    thinking: &|s| {
                        bytes.fetch_add(s.len(), Ordering::Relaxed);
                        (r.thinking)(s);
                    },
                    progress: &|p| {
                        bytes.fetch_add(p.added, Ordering::Relaxed);
                        (r.progress)(p);
                    },
                    ..r
                })
                .await
        };
        tokio::pin!(request);
        loop {
            tokio::select! {
                biased;
                result = &mut request => return result,
                _ = sleep(Duration::from_secs(30)) => eprintln!(
                    "  · {who} model request {}s · {:.1} KiB received",
                    start.elapsed().as_secs(), bytes.load(Ordering::Relaxed) as f64 / 1024.
                ),
            }
        }
    }
}

#[async_trait::async_trait]
impl Observer for Print {
    fn tracks_edit_retries(&self) -> bool {
        self.json
    }
    fn inferred(&self, who: &str, reply: &Reply) {
        if let Err(e) = self.progress.recorder.inferred(who, reply) {
            eprintln!("Session write failed: {e:#}");
        }
    }
    fn phase(&self, who: &str, phase: RunPhase) {
        if phase == RunPhase::ModelRequest {
            self.outcomes.lock().unwrap().requests += 1;
        }
        if let Err(e) = self.progress.recorder.phase(who, phase) {
            eprintln!("Session write failed: {e:#}");
        }
    }
    async fn shell_boundary(&self, who: &str, call: &Call, phase: ShellPhase) {
        if self.progress.verbose || self.progress.recorder.recording() {
            self.progress
                .recorder
                .shell_boundary(who, call, phase)
                .await;
        }
    }
    fn event(&self, who: &str, event: Event<'_>) {
        let (operations, saved) = self.progress.recorder.operations(who, &event);
        if let Err(error) = saved {
            eprintln!("Session write failed: {error:#}");
        }
        if self.json && !operations.is_empty() {
            let mut log = self.outcomes.lock().unwrap();
            for op in operations {
                if let Some(row) = log.operation(op, Some(&event)) {
                    println!("{row}");
                }
            }
        }
        match self.progress.recorder.observe(who, &event) {
            Ok(Some(paths)) if self.progress.verbose => eprintln!("  · {} · {paths}", clean(who)),
            Err(e) => eprintln!("Session write failed: {e:#}"),
            _ => {}
        }
        if let Some(text) = self.progress.render(who, &event) {
            eprint!("{text}");
        }
        if self.progress.verbose
            && let Event::Shell(shell) = event
        {
            tokio::spawn(watch_shell(clean(who), shell, |line| eprintln!("{line}")));
        }
    }
}

struct Progress {
    recorder: sessions::Recorder,
    verbose: bool,
    thinking: bool,
}

impl Progress {
    fn render(&self, who: &str, event: &Event<'_>) -> Option<String> {
        let who = clean(who);
        let line = match event {
            Event::Thinking(text) if self.thinking => return Some(clean(text)),
            Event::Usage { .. } if self.thinking => return Some("\n".into()),
            _ if !self.verbose => return None,
            Event::Preparing(p)
                if p.added == p.bytes
                    || p.bytes / 8192 > p.bytes.saturating_sub(p.added) / 8192 =>
            {
                let unit = if p.bytes == 1 { "byte" } else { "bytes" };
                format!("{who} preparing {} · {} {unit}", clean(p.name), p.bytes)
            }
            Event::Tool(c) => format!("{who} {}", activity::summary(c, &self.recorder.root)),
            Event::Post(p) => format!(
                "{who} → {}  {}",
                clean(p.to.as_deref().unwrap_or("*")),
                clean(&p.message)
            ),
            Event::Start(_) => format!("{who} started"),
            Event::WorkerFailed(error) => {
                return Some(format!("  ! {who} failed · {}\n", clean(error)));
            }
            Event::WorkerCancelled(_) => format!("{who} cancelled"),
            Event::Done => format!("{who} idle"),
            Event::Review => "reviewing the result".into(),
            Event::Next(text) => format!("{who} next  {}", clean(text)),
            Event::Stop(text) => format!("{who} stopped · {}", clean(text)),
            Event::Error(error) => format!("{who} {}", clean(error)),
            _ => return None,
        };
        Some(format!("  · {line}\n"))
    }
}

async fn watch_shell(who: String, shell: tools::ShellControl, mut emit: impl FnMut(String)) {
    while shell.active() {
        tokio::select! {
            _ = shell.finished() => break,
            _ = tokio::time::sleep(std::time::Duration::from_secs(10)) => {}
        }
        if shell.active() {
            let latest = activity::latest(&shell.recent(), 120).unwrap_or_default();
            emit(format!(
                "  · {who} bash {}s · {}  {latest}",
                shell.elapsed().as_secs(),
                shell.countdown()
            ));
        }
    }
}

pub(super) struct Options {
    pub json: bool,
    pub verbose: bool,
    pub shell_logs: bool,
}

pub(super) async fn run(
    mut choice: rupi::discovery::Choice,
    settings: Settings,
    Startup {
        mode,
        thinking,
        first,
        images,
        mut journal,
        saved,
    }: Startup,
    options: Options,
    outcomes: OutcomeLog,
) -> Result<()> {
    let (mut session, mut followup) = match saved {
        Some(mut saved) => {
            let followup = std::mem::take(&mut saved.followup);
            (journal.as_mut().unwrap().resume(saved), followup)
        }
        None => Default::default(),
    };
    if let Some(log) = &mut journal {
        log.begin(&(&choice).into(), &first, mode, images.len(), &session)?;
        choice.endpoint.trace = log.trace();
    }
    followup.begin(&mut session, &first, mode, images.len());
    if options.json {
        session.jobs.track_failures();
    }
    session.jobs.retain_logs(options.shell_logs);
    let recorder = sessions::Recorder::new(settings.workspace.root(), journal.as_ref());
    outcomes.lock().unwrap().turn_id = Some(recorder.turn_id());
    let mut agent = settings.agent(
        Arc::new(choice.endpoint.model(&choice.id)),
        Arc::new(Print {
            json: options.json,
            outcomes: outcomes.clone(),
            progress: Progress {
                recorder: recorder.clone(),
                verbose: options.verbose,
                thinking,
            },
        }),
    );
    if options.verbose {
        agent.model = Arc::new(VerboseModel(agent.model));
    }
    let result = tokio::select! {
        result=agent.run_with_images(&mut session,&first,images,mode)=>result,
        _ = tokio::signal::ctrl_c()=>{
            outcomes.lock().unwrap().interrupted=true;
            Err(anyhow::anyhow!("cancelled"))
        }
        _ = shutdown::requested()=>{
            outcomes.lock().unwrap().interrupted=true;
            Err(anyhow::anyhow!("terminated"))
        }
    };
    let (unfinished, saved) = recorder.close();
    if let Err(error) = saved {
        eprintln!("Session write failed: {error:#}");
    }
    outcomes.lock().unwrap().finish(session.completion);
    if options.json {
        let turn_id = recorder.turn_id();
        for operation in unfinished {
            if let Some(row) = outcomes.lock().unwrap().operation(operation, None) {
                println!("{row}");
            }
        }
        for (id, status, report) in session.jobs.outcomes() {
            if matches!(status, "failed" | "unfinished") {
                outcomes.lock().unwrap().fail_background(&id);
            }
            println!(
                "{}",
                serde_json::json!({"type":"background_result","turn_id":turn_id,"version":1,"id":id,"status":status,"report":report})
            );
        }
    }
    let running = session.jobs.running();
    if running > 0 {
        let _ = writeln!(
            std::io::stderr(),
            "Stopping {running} unfinished background shell(s) as this one-shot session ends."
        );
    }
    if let Some(answer) = turn_answer(&result) {
        // The work is done. Report the answer even if saving it failed.
        let saved = match &mut journal {
            Some(log) => log.finish(&session, answer, sessions::AnswerKind::Reply, vec![]),
            None => Ok(()),
        };
        if options.json {
            outcomes.lock().unwrap().answer = Some(answer.into());
        } else {
            println!("{}", clean(answer));
        }
        if result.is_ok() {
            saved.context("Answer not saved to the session")?;
        } else if let Err(error) = saved {
            eprintln!("Session write failed: {error:#}");
        }
    }
    result.map(|_| ())
}

#[cfg(test)]
mod tests;
