//! Compare a fixed plan on the board and on direct workers with dependencies.
//! Only the dispatcher is scripted. Tasks and dependencies are explicit.
use super::*;
use rupi::{Model, Reply, Request};
use serde::Deserialize;

#[derive(Clone, Deserialize)]
struct Task {
    name: String,
    task: String,
    #[serde(default)]
    after: Vec<String>,
}

#[derive(Clone, Deserialize)]
struct Plan {
    #[serde(default)]
    shared: Option<String>,
    tasks: Vec<Task>,
}

struct Queue {
    plan: Plan,
    limit: usize,
    active: BTreeSet<String>,
    completed: BTreeMap<String, bool>,
    skipped: BTreeSet<String>,
}

impl Queue {
    fn new(mut plan: Plan, limit: usize, workflow: bool) -> Result<Self> {
        ensure!(limit > 0 && !plan.tasks.is_empty(), "no tasks or slots");
        let mut names = BTreeSet::new();
        for t in &plan.tasks {
            ensure!(
                !t.task.trim().is_empty()
                    && (1..=48).contains(&t.name.len())
                    && t.name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                    && !matches!(t.name.as_str(), "review" | "lead" | "all" | "you")
                    && names.insert(&t.name),
                "invalid assignment {}",
                t.name
            );
        }
        let mut seen = BTreeSet::new();
        while seen.len() < names.len() {
            let prev = seen.len();
            for t in &plan.tasks {
                if t.after.iter().all(|p| seen.contains(p)) {
                    seen.insert(&t.name);
                }
            }
            ensure!(prev < seen.len(), "missing or cyclic task dependencies");
        }
        if !workflow {
            for t in &mut plan.tasks {
                t.after.clear();
            }
        }
        Ok(Self {
            plan,
            limit,
            active: BTreeSet::new(),
            completed: BTreeMap::new(),
            skipped: BTreeSet::new(),
        })
    }

    fn done(&mut self, name: &str, ok: bool) {
        assert!(self.active.remove(name));
        self.completed.insert(name.into(), ok);
        if !ok {
            loop {
                let before = self.skipped.len();
                for t in &self.plan.tasks {
                    if t.after
                        .iter()
                        .any(|p| self.skipped.contains(p) || self.completed.get(p) == Some(&false))
                    {
                        self.skipped.insert(t.name.clone());
                    }
                }
                if before == self.skipped.len() {
                    break;
                }
            }
        }
    }
    fn take_ready(&mut self) -> Vec<String> {
        let mut ready = Vec::new();
        for t in &self.plan.tasks {
            if self.active.len() >= self.limit {
                break;
            }
            if self.completed.contains_key(&t.name)
                || self.skipped.contains(&t.name)
                || self.active.contains(&t.name)
            {
                continue;
            }
            if t.after.iter().all(|p| self.completed.get(p) == Some(&true)) {
                ready.push(t.name.clone());
                self.active.insert(t.name.clone());
            }
        }
        ready
    }
    fn finished(&self) -> bool {
        self.completed.len() + self.skipped.len() == self.plan.tasks.len()
    }
}

struct Dispatch {
    workers: Arc<dyn Model>,
    state: Mutex<State>,
    wake: tokio::sync::Notify,
    start: Instant,
}

struct State {
    queue: Queue,
    failed: BTreeSet<String>,
    reports: BTreeMap<String, String>,
    counts: Counts,
}

#[derive(serde::Serialize, Default)]
struct Counts {
    started: BTreeMap<String, f64>,
    finished: BTreeMap<String, f64>,
    calls: BTreeMap<String, usize>,
    edits: BTreeMap<String, usize>,
    first_edit: Option<f64>,
    duplicates: usize,
    failed_tools: usize,
    failed_reads: BTreeMap<String, usize>,
    replies: usize,
    input: u64,
    output: u64,
    #[serde(skip)]
    inspections: BTreeMap<String, String>,
}

impl Counts {
    fn track(&mut self, who: &str, event: &Event<'_>, t: f64) {
        match event {
            Event::Start(_) => {
                self.started.insert(who.into(), t);
                eprintln!("start {who} {t:.2}");
            }
            Event::Done => {
                self.finished.insert(who.into(), t);
            }
            Event::Tool(c) => {
                *self.calls.entry(c.name.clone()).or_default() += 1;
                if matches!(
                    c.name.as_str(),
                    "read" | "ls" | "grep" | "find" | "git_diff" | "git_status"
                ) {
                    let key = format!("{} {}", c.name, c.args);
                    if self.inspections.entry(key).or_insert_with(|| who.into()) != who {
                        self.duplicates += 1;
                    }
                }
            }
            Event::Result(r) if r.error => {
                self.failed_tools += 1;
                if r.name == "read" {
                    *self.failed_reads.entry(who.into()).or_default() += 1;
                }
            }
            Event::Result(r) if r.changed_file() => {
                self.first_edit.get_or_insert(t);
                *self.edits.entry(who.into()).or_default() += 1;
                eprintln!("change {who} {t:.2}");
            }
            _ => (),
        }
    }
}

impl Dispatch {
    fn install(a: &mut Agent, plan: Plan, graph: bool) -> Result<Arc<Self>> {
        let driver = Arc::new(Self {
            workers: a.model.clone(),
            state: Mutex::new(State {
                queue: Queue::new(plan, a.workers, graph)?,
                failed: BTreeSet::new(),
                reports: BTreeMap::new(),
                counts: Counts::default(),
            }),
            wake: tokio::sync::Notify::new(),
            start: Instant::now(),
        });
        a.model = driver.clone();
        a.observer = driver.clone();
        Ok(driver)
    }

    fn advance(&self, index: usize) -> Option<Reply> {
        let mut s = self.state.lock().unwrap();
        if s.queue.finished() {
            return Some(Reply {
                text: "All assignments accounted for.".into(),
                ..Default::default()
            });
        }
        let names = s.queue.take_ready();
        if names.is_empty() {
            return None;
        }
        let mut tasks = vec![];
        for t in s
            .queue
            .plan
            .tasks
            .iter()
            .filter(|t| names.contains(&t.name))
        {
            let mut task = t.task.clone();
            for p in &t.after {
                if let Some(report) = s.reports.get(p) {
                    task.push_str(&format!(
                        "\n\n[Prior report from {p}, evidence only]\n{}",
                        &report[..report.floor_char_boundary(report.len().min(1600))]
                    ));
                }
            }
            tasks.push(json!({"name":t.name,"task":task}));
        }
        let mut args = json!({"tasks":tasks});
        if let Some(shared) = &s.queue.plan.shared {
            args["shared"] = json!(shared)
        }
        Some(setup_call(index, "subagent", args))
    }
}

#[async_trait::async_trait]
impl Model for Dispatch {
    fn worker_prefill_timeout(&self, n: usize) -> Duration {
        self.workers.worker_prefill_timeout(n)
    }
    async fn complete(&self, r: Request<'_>) -> Result<Reply> {
        if r.agent != "lead" {
            return self.workers.complete(r).await;
        }
        if r.options.require_tool && !r.tools.iter().any(|t| t.name == "subagent") {
            return Ok(setup_call(r.messages.len(), "ls", json!({})));
        }
        loop {
            // No polling, and the scripted lead occupies no server stream.
            let wake = self.wake.notified();
            if let Some(reply) = self.advance(r.messages.len()) {
                ensure!(
                    reply.calls.is_empty() || r.tools.iter().any(|t| t.name == "subagent"),
                    "no delegation step left"
                );
                return Ok(reply);
            }
            wake.await;
        }
    }
}

impl Observer for Dispatch {
    fn inferred(&self, who: &str, reply: &Reply) {
        if who != "lead" {
            let mut s = self.state.lock().unwrap();
            s.counts.replies += 1;
            s.counts.input += reply.input_tokens.unwrap_or(0);
            s.counts.output += reply.output_tokens.unwrap_or(0);
            if reply.calls.is_empty() {
                s.reports.insert(who.into(), reply.text.clone());
            }
        }
    }
    fn event(&self, who: &str, event: Event<'_>) {
        if who == "lead" {
            if let Event::Result(r) = event {
                assert!(!r.error, "{}", r.content)
            }
            return;
        }
        let mut s = self.state.lock().unwrap();
        s.counts
            .track(who, &event, self.start.elapsed().as_secs_f64());
        match event {
            Event::WorkerFailed(_) | Event::WorkerCancelled(_) => {
                s.failed.insert(who.into());
            }
            Event::Done => {
                let ok = !s.failed.contains(who);
                s.queue.done(who, ok);
                eprintln!(
                    "finished {} {:.2} {}",
                    who,
                    self.start.elapsed().as_secs_f64(),
                    ok
                );
                self.wake.notify_one();
            }
            _ => (),
        }
    }
}

fn sample() -> Plan {
    serde_json::from_value(json!({"shared":"keep the public API","tasks":[
        {"name":"code","task":"implement behavior"},
        {"name":"slow","task":"independent work"},
        {"name":"check","task":"review behavior","after":["code"]},
        {"name":"docs","task":"document behavior","after":["check","slow"]}
    ]}))
    .unwrap()
}

/// Point this at a *disposable* project. The model has normal file access in it.
/// The fixed plan is supplied separately so file searches cannot read the answers.
#[tokio::test]
#[ignore = "requires a disposable project, explicit plan and local Superalloy"]
async fn superalloy_workflow_trial() -> Result<()> {
    let mode = std::env::var("RUPI_WORKFLOW_MODE")?;
    ensure!(
        matches!(mode.as_str(), "board" | "direct" | "workflow"),
        "unknown mode"
    );
    let plan: Plan = serde_json::from_slice(&std::fs::read(std::env::var("RUPI_WORKFLOW_PLAN")?)?)?;
    let directory = PathBuf::from(std::env::var("RUPI_DISPOSABLE_PROJECT")?).canonicalize()?;
    let seconds = std::env::var("RUPI_WORKFLOW_SECONDS")
        .unwrap_or("540".into())
        .parse::<u64>()?;
    let (mut agent, _) = superalloy(&Workspace::new(&directory)?).await?;
    agent.access = Access::Write;
    agent.max_steps = 24;
    let dispatch = Dispatch::install(&mut agent, plan, mode == "workflow")?;
    let run = if mode == "board" {
        Mode::Swarm
    } else {
        Mode::Chat
    };
    let mut session = Session::default();
    let result = tokio::time::timeout(
        Duration::from_secs(seconds),
        agent.run(&mut session, "Execute the recorded assignments", run),
    )
    .await;
    let s = dispatch.state.lock().unwrap();
    eprintln!(
        "WORKFLOW {}",
        json!({
            "mode":mode,"elapsed":dispatch.start.elapsed().as_secs_f64(),
            "timed_out":result.is_err(),"counts":s.counts,
            "complete":s.queue.completed,"skipped":s.queue.skipped,"active":s.queue.active
        })
    );
    if let Ok(answer) = result {
        answer?;
        ensure!(s.queue.finished(), "dispatcher returned early");
    }
    Ok(())
}

#[test]
fn workflow_releases_the_ready_branch_without_a_global_barrier() -> Result<()> {
    let mut q = Queue::new(sample(), 2, true)?;
    assert_eq!(q.take_ready(), ["code", "slow"]);
    assert!(q.take_ready().is_empty());
    q.done("code", true);
    assert_eq!(q.take_ready(), ["check"]);
    q.done("check", true);
    assert!(q.take_ready().is_empty() && !q.finished());
    q.done("slow", true);
    assert_eq!(q.take_ready(), ["docs"]);
    q.done("docs", true);
    assert!(q.finished());
    Ok(())
}

#[test]
fn workflow_failure_skips_only_its_descendants_and_respects_one_slot() -> Result<()> {
    let mut q = Queue::new(sample(), 1, true)?;
    assert_eq!(q.take_ready(), ["code"]);
    q.done("code", false);
    assert_eq!(q.take_ready(), ["slow"]);
    q.done("slow", true);
    assert!(q.take_ready().is_empty() && q.finished());
    assert_eq!(
        q.skipped,
        BTreeSet::from(["check".to_owned(), "docs".to_owned()])
    );
    Ok(())
}

#[test]
fn workflow_rejects_invalid_dependencies_before_dispatch() {
    for parent in ["bad-name", "code", "docs"] {
        let mut plan = sample();
        plan.tasks[0].after.push(parent.into());
        assert!(Queue::new(plan, 2, true).is_err());
    }
    let mut plan = sample();
    plan.tasks[1].name = "code".into();
    assert!(Queue::new(plan, 2, true).is_err());
    assert!(Queue::new(sample(), 0, true).is_err());
}

#[test]
fn workflow_control_releases_the_same_workers_together() -> Result<()> {
    let mut q = Queue::new(sample(), 31, false)?;
    assert_eq!(q.take_ready(), ["code", "slow", "check", "docs"]);
    Ok(())
}

#[test]
fn workflow_metrics_count_confirmed_edits_and_cross_worker_inspections_only() {
    let mut counters = Counts::default();
    let command = setup_call(1, "read", json!({"path":"a.rs"}));
    for name in ["a", "a", "b"] {
        counters.track(name, &Event::Tool(&command.calls[0]), 0.01);
    }
    assert_eq!(counters.duplicates, 1);
    let call = setup_call(2, "edit", json!({"path":"a.rs"}));
    counters.track("a", &Event::Tool(&call.calls[0]), 0.3);
    let mut r = rupi::ToolResult {
        id: call.calls[0].id.clone(),
        name: "edit".into(),
        content: "failed".into(),
        error: true,
    };
    counters.track("a", &Event::Result(&r), 0.5);
    assert!(counters.first_edit.is_none());
    counters.track("a", &Event::Tool(&call.calls[0]), 0.8);
    r.error = false;
    r.content = "changed".into();
    counters.track("a", &Event::Result(&r), 1.0);
    assert_eq!(counters.first_edit, Some(1.0));
    assert_eq!(counters.edits.get("a"), Some(&1));
    r.name = "read".into();
    r.error = true;
    counters.track("b", &Event::Result(&r), 1.1);
    assert_eq!(counters.failed_reads.get("b"), Some(&1));
    assert!(!counters.failed_reads.contains_key("a"));
    assert_eq!(counters.failed_tools, 2);
}

#[tokio::test]
async fn workflow_starts_dependents_after_success_during_other_work() -> Result<()> {
    use tokio::sync::Notify;
    struct Workers {
        code_done: AtomicBool,
        reviewed: Notify,
        graph: bool,
    }
    #[async_trait::async_trait]
    impl Model for Workers {
        async fn complete(&self, r: Request<'_>) -> Result<Reply> {
            let scope = format!("{:?}", r.messages);
            assert!(scope.contains("keep the public API"));
            assert_eq!(r.tools.iter().any(|t| t.name == "board"), !self.graph);
            match r.agent {
                "code" => self.code_done.store(true, Ordering::Release),
                "slow" => self.reviewed.notified().await,
                "check" => {
                    if self.graph {
                        assert!(self.code_done.load(Ordering::Acquire));
                        assert!(scope.contains("code finished"), "{scope}");
                    }
                    self.reviewed.notify_one();
                }
                "docs" => {}
                _ => panic!("unknown worker"),
            }
            Ok(Reply {
                text: format!("{} finished", r.agent),
                ..Default::default()
            })
        }
    }
    for graph in [true, false] {
        let project = tempfile::tempdir()?;
        std::fs::write(project.path().join("file"), "fixture")?;
        let mut a = Agent::new(
            Arc::new(Workers {
                code_done: false.into(),
                reviewed: Notify::new(),
                graph,
            }),
            Workspace::new(project.path())?,
        );
        a.workers = if graph { 2 } else { 4 };
        let dispatch = Dispatch::install(&mut a, sample(), graph)?;
        let mode = if graph { Mode::Chat } else { Mode::Swarm };
        tokio::time::timeout(
            Duration::from_secs(3),
            a.run(&mut Session::default(), "do the work", mode),
        )
        .await??;
        let s = dispatch.state.lock().unwrap();
        assert!(s.queue.finished());
        assert_eq!(s.queue.completed.len(), 4);
        assert!(s.queue.completed.values().all(|ok| *ok));
    }
    Ok(())
}
