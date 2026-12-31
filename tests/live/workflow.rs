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
}

impl Dispatch {
    fn install(a: &mut Agent, plan: Plan, graph: bool) -> Result<Arc<Self>> {
        let driver = Arc::new(Self {
            workers: a.model.clone(),
            state: Mutex::new(State {
                queue: Queue::new(plan, a.workers, graph)?,
                failed: BTreeSet::new(),
                reports: BTreeMap::new(),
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
        if who != "lead" && reply.calls.is_empty() {
            self.state
                .lock()
                .unwrap()
                .reports
                .insert(who.into(), reply.text.clone());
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
