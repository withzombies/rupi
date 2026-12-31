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
    /// For each named dependency, wait for the first successful change of each input.
    #[serde(default)]
    after_write: BTreeMap<String, Handoff>,
}

#[derive(Clone, Deserialize)]
#[serde(untagged)]
enum Handoff {
    File(PathBuf),
    Group { files: Vec<PathBuf>, report: bool },
}

impl Handoff {
    fn files(&self) -> &[PathBuf] {
        match self {
            Self::File(path) => std::slice::from_ref(path),
            Self::Group { files, .. } => files,
        }
    }
}

#[derive(Clone, Deserialize)]
struct Plan {
    #[serde(default)]
    workers: Option<usize>,
    #[serde(default)]
    prefill_ms: Option<u64>,
    #[serde(default)]
    prefer_direct: bool,
    #[serde(default)]
    shared: Option<String>,
    #[serde(default)]
    observe_reads: Vec<PathBuf>,
    tasks: Vec<Task>,
}

struct Queue {
    plan: Plan,
    limit: usize,
    active: BTreeSet<String>,
    completed: BTreeMap<String, bool>,
    skipped: BTreeSet<String>,
    written: BTreeMap<String, BTreeSet<PathBuf>>,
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
            ensure!(
                t.after.iter().collect::<BTreeSet<_>>().len() == t.after.len(),
                "duplicate prerequisite for {}",
                t.name
            );
            for (parent, wait) in &t.after_write {
                ensure!(
                    t.after.contains(parent)
                        && !wait.files().is_empty()
                        && wait.files().iter().all(|path| !path.as_os_str().is_empty()
                            && path
                                .components()
                                .all(|c| matches!(c, std::path::Component::Normal(_)))),
                    "expected a declared prerequisite and a project-relative output for {}",
                    t.name
                );
            }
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
                t.after_write.clear();
            }
        }
        Ok(Self {
            plan,
            limit,
            active: BTreeSet::new(),
            completed: BTreeMap::new(),
            skipped: BTreeSet::new(),
            written: BTreeMap::new(),
        })
    }

    fn pending(&self, task: &Task) -> bool {
        !self.completed.contains_key(&task.name)
            && !self.skipped.contains(&task.name)
            && !self.active.contains(&task.name)
    }

    fn prerequisite(&self, task: &Task, parent: &str) -> Option<bool> {
        let done = self.completed.get(parent).copied();
        if self.skipped.contains(parent) || done == Some(false) {
            return Some(false);
        }
        let Some(wait) = task.after_write.get(parent) else {
            return done;
        };
        if self
            .written
            .get(parent)
            .is_some_and(|paths| wait.files().iter().all(|file| paths.contains(file)))
        {
            if matches!(wait, Handoff::Group { report: true, .. }) {
                return done;
            }
            return Some(true);
        }
        // Returning a report without writing the input leaves no way to produce it.
        done.map(|_| false)
    }

    fn done(&mut self, name: &str, ok: bool) {
        assert!(self.active.remove(name));
        self.completed.insert(name.into(), ok);
        loop {
            let before = self.skipped.len();
            for t in &self.plan.tasks {
                if self.pending(t)
                    && t.after
                        .iter()
                        .any(|p| self.prerequisite(t, p) == Some(false))
                {
                    self.skipped.insert(t.name.clone());
                }
            }
            if before == self.skipped.len() {
                break;
            }
        }
    }
    fn take_ready(&mut self) -> Vec<String> {
        let mut ready = Vec::new();
        for t in &self.plan.tasks {
            if self.active.len() >= self.limit {
                break;
            }
            if !self.pending(t) {
                continue;
            }
            if t.after
                .iter()
                .all(|p| self.prerequisite(t, p) == Some(true))
            {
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
    prefill_ms: Option<u64>,
    prefer_direct: bool,
    workers: Arc<dyn Model>,
    state: Mutex<State>,
    wake: tokio::sync::Notify,
    start: Instant,
    root: PathBuf,
}

struct State {
    queue: Queue,
    failed: BTreeSet<String>,
    reports: BTreeMap<String, String>,
    counts: Counts,
    pending_paths: BTreeMap<(String, String), PathBuf>,
}

#[derive(serde::Serialize, Default)]
struct Reads {
    calls: usize,
    bytes: usize,
    readers: BTreeSet<String>,
}

#[derive(serde::Serialize, Default)]
struct Counts {
    started: BTreeMap<String, f64>,
    startup: BTreeMap<String, f64>,
    finished: BTreeMap<String, f64>,
    calls: BTreeMap<String, usize>,
    edits: BTreeMap<String, usize>,
    first_edit: Option<f64>,
    duplicates: usize,
    failed_tools: usize,
    failed_reads: BTreeMap<String, usize>,
    read_bytes: usize,
    observed_reads: BTreeMap<usize, Reads>,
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
            Event::Delta(_) | Event::Preparing(_) | Event::Thinking(_) => {
                if let Some(start) = self.started.get(who) {
                    self.startup.entry(who.into()).or_insert(t - start);
                }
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
            Event::Result(r) if r.name == "read" => self.read_bytes += r.content.len(),
            _ => (),
        }
    }
}

impl Dispatch {
    fn install(a: &mut Agent, plan: Plan, graph: bool) -> Result<Arc<Self>> {
        let limit = plan.workers.unwrap_or(a.workers).min(a.workers);
        let driver = Arc::new(Self {
            workers: a.model.clone(),
            prefill_ms: plan.prefill_ms,
            prefer_direct: plan.prefer_direct,
            state: Mutex::new(State {
                queue: Queue::new(plan, limit, graph)?,
                failed: BTreeSet::new(),
                reports: BTreeMap::new(),
                counts: Counts::default(),
                pending_paths: BTreeMap::new(),
            }),
            wake: tokio::sync::Notify::new(),
            start: Instant::now(),
            root: a.workspace.root().to_owned(),
        });
        a.workers = limit;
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
                if let Some(wait) = t.after_write.get(p) {
                    for file in wait.files() {
                        task.push_str(&format!("\n\n[Input from {p}] {} was written. The author may still be working. Read the current interface before relying on it.", file.display()));
                    }
                }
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
    fn separate_worker_context(&self) -> bool {
        self.workers.separate_worker_context()
    }
    fn worker_roster_boundary(&self) -> bool {
        self.workers.worker_roster_boundary()
    }
    fn worker_prefill_timeout(&self, n: usize) -> Duration {
        self.prefill_ms
            .map(Duration::from_millis)
            .unwrap_or_else(|| self.workers.worker_prefill_timeout(n))
    }
    fn worker_project_prefill_timeout(&self, n: usize) -> Duration {
        self.prefill_ms
            .map(Duration::from_millis)
            .unwrap_or_else(|| self.workers.worker_project_prefill_timeout(n))
    }
    async fn complete(&self, mut r: Request<'_>) -> Result<Reply> {
        if r.agent != "lead" {
            r.options.prefer_direct |= self.prefer_direct;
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
            Event::Tool(c) if matches!(c.name.as_str(), "write" | "edit" | "read") => {
                if let Some(path) = c.args["path"].as_str()
                    && let Ok(file) = self.root.join(path).strip_prefix(&self.root)
                {
                    s.pending_paths
                        .insert((who.into(), c.id.clone()), file.to_owned());
                }
            }
            Event::Result(r) => {
                let Some(file) = s.pending_paths.remove(&(who.into(), r.id.clone())) else {
                    return;
                };
                if !r.error
                    && r.name == "read"
                    && let Some(i) = s.queue.plan.observe_reads.iter().position(|p| *p == file)
                {
                    let reads = s.counts.observed_reads.entry(i).or_default();
                    reads.calls += 1;
                    reads.bytes += r.content.len();
                    reads.readers.insert(who.into());
                }
                if r.changed_file()
                    && s.queue.plan.tasks.iter().any(|t| {
                        t.after_write
                            .get(who)
                            .is_some_and(|wait| wait.files().contains(&file))
                    })
                    && s.queue.written.entry(who.into()).or_default().insert(file)
                {
                    self.wake.notify_one();
                }
            }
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

fn trial_mode(name: &str) -> Result<(Mode, bool)> {
    match name {
        "board" => Ok((Mode::Swarm, false)),
        "direct" => Ok((Mode::Chat, false)),
        "workflow" => Ok((Mode::Chat, true)),
        "hybrid" => Ok((Mode::Swarm, true)),
        _ => anyhow::bail!("unknown mode"),
    }
}

/// Point this at a *disposable* project. The model has normal file access in it.
/// The fixed plan is supplied separately so file searches cannot read the answers.
#[tokio::test]
#[ignore = "requires a disposable project, explicit plan and local Superalloy"]
async fn superalloy_workflow_trial() -> Result<()> {
    let mode = std::env::var("RUPI_WORKFLOW_MODE")?;
    let (run, graph) = trial_mode(&mode)?;
    let plan: Plan = serde_json::from_slice(&std::fs::read(std::env::var("RUPI_WORKFLOW_PLAN")?)?)?;
    let directory = PathBuf::from(std::env::var("RUPI_DISPOSABLE_PROJECT")?).canonicalize()?;
    let seconds = std::env::var("RUPI_WORKFLOW_SECONDS")
        .unwrap_or("540".into())
        .parse::<u64>()?;
    let (mut agent, _) = superalloy(&Workspace::new(&directory)?).await?;
    agent.access = Access::Write;
    agent.max_steps = 24;
    let dispatch = Dispatch::install(&mut agent, plan, graph)?;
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
            "mode":mode,"workers":agent.workers,"prefer_direct":dispatch.prefer_direct,"prefill_ms":dispatch.prefill_ms,"elapsed":dispatch.start.elapsed().as_secs_f64(),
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

fn interface_plan() -> Plan {
    serde_json::from_value(json!({"tasks":[
        {"name":"api","task":"publish the new interface"},
        {"name":"tests","task":"test the interface","after":["api"],"after_write":{"api":"api.rs"}},
        {"name":"docs","task":"document the tested change","after":["api","tests"]}
    ]}))
    .unwrap()
}

#[test]
fn workflow_export_waits_for_all_named_files_and_optional_report() -> Result<()> {
    for report in [false, true] {
        let plan = serde_json::from_value(json!({"tasks":[
            {"name":"api","task":"publish"},
            {"name":"tests","task":"verify","after":["api"],
             "after_write":{"api":{"files":["api.rs","types.rs"],"report":report}}}
        ]}))?;
        let mut q = Queue::new(plan, 2, true)?;
        assert_eq!(q.take_ready(), ["api"]);
        q.written
            .entry("api".into())
            .or_default()
            .insert("api.rs".into());
        assert!(q.take_ready().is_empty());
        q.written.get_mut("api").unwrap().insert("types.rs".into());
        if report {
            assert!(q.take_ready().is_empty());
            q.done("api", true);
        }
        assert_eq!(q.take_ready(), ["tests"]);
    }
    Ok(())
}

#[test]
fn workflow_rejects_ambiguous_early_inputs() {
    for (owner, path) in [
        ("other", "api.rs"),
        ("api", "/tmp/api.rs"),
        ("api", "../api.rs"),
        ("api", ""),
    ] {
        let mut plan = interface_plan();
        plan.tasks[1].after_write = BTreeMap::from([(owner.into(), Handoff::File(path.into()))]);
        assert!(Queue::new(plan, 2, true).is_err());
    }
    let mut plan = interface_plan();
    plan.tasks[1].after.push("api".into());
    assert!(Queue::new(plan, 2, true).is_err());
}

struct Never;
#[async_trait::async_trait]
impl Model for Never {
    async fn complete(&self, _: Request<'_>) -> Result<Reply> {
        panic!("observer only")
    }
}

#[test]
fn workflow_counts_reads_of_selected_inputs_without_recording_contents_or_paths() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut a = Agent::new(Arc::new(Never), Workspace::new(dir.path())?);
    let fixture = json!({"observe_reads":["private.hpp"], "tasks":[
        {"name":"a","task":"code"},{"name":"b","task":"test"}
    ]});
    let d = Dispatch::install(&mut a, serde_json::from_value(fixture)?, true)?;
    let request = |who, path: &Path| {
        let call = setup_call(42, "read", json!({"path":path}));
        d.event(who, Event::Tool(&call.calls[0]));
    };
    let finish = |who, error| {
        d.event(
            who,
            Event::Result(&rupi::ToolResult {
                id: "setup-42".into(),
                name: "read".into(),
                content: "secret".into(),
                error,
            }),
        );
    };
    request("a", Path::new("./private.hpp"));
    request("b", Path::new("unrelated.hpp"));
    finish("b", false);
    finish("a", false);
    request("a", &a.workspace.root().join("private.hpp"));
    finish("a", false);
    request("b", Path::new("private.hpp"));
    finish("b", true);
    let stats = serde_json::to_value(&d.state.lock().unwrap().counts)?;
    assert_eq!(stats["read_bytes"], 18);
    assert_eq!(
        stats["observed_reads"]["0"],
        json!({"calls":2,"bytes":12,"readers":["a"]})
    );
    assert!(!stats.to_string().contains("secret"));
    assert!(!stats.to_string().contains("private.hpp"));
    Ok(())
}

#[test]
fn workflow_observes_only_successful_changes_by_the_declared_producer() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut a = Agent::new(Arc::new(Never), Workspace::new(dir.path())?);
    let d = Dispatch::install(&mut a, interface_plan(), true)?;
    let claim = |i| {
        d.advance(i).unwrap().calls[0].args["tasks"][0]["name"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    assert_eq!(claim(0), "api");
    let publish = |author: &str, path: &Path, fail| {
        let call = setup_call(7, "edit", json!({"path":path}));
        d.event(author, Event::Tool(&call.calls[0]));
        d.event(
            author,
            Event::Result(&rupi::ToolResult {
                id: call.calls[0].id.clone(),
                name: "edit".into(),
                content: "changed".into(),
                error: fail,
            }),
        );
    };
    publish("other", Path::new("api.rs"), false);
    publish("api", Path::new("wrong.rs"), false);
    publish("api", Path::new("api.rs"), true);
    assert!(d.advance(1).is_none());
    publish("api", &a.workspace.root().join("api.rs"), false);
    assert_eq!(claim(1), "tests");
    publish("api", Path::new("api.rs"), false);
    assert!(d.advance(2).is_none());
    // A late producer failure keeps tests already in flight and skips the join.
    d.event("api", Event::WorkerFailed("stopped"));
    d.event("api", Event::Done);
    assert!(d.advance(3).is_none());
    d.event("tests", Event::Done);
    let s = d.state.lock().unwrap();
    assert!(s.queue.finished());
    assert_eq!(s.queue.skipped, BTreeSet::from(["docs".into()]));
    Ok(())
}

#[test]
fn workflow_a_report_without_the_required_change_cannot_release_a_consumer() -> Result<()> {
    let mut q = Queue::new(interface_plan(), 2, true)?;
    assert_eq!(q.take_ready(), ["api"]);
    q.done("api", true);
    assert!(q.take_ready().is_empty());
    assert_eq!(q.skipped, BTreeSet::from(["tests".into(), "docs".into()]));
    assert!(q.finished());
    let mut control = Queue::new(interface_plan(), 3, false)?;
    assert_eq!(control.take_ready(), ["api", "tests", "docs"]);
    Ok(())
}

#[tokio::test]
async fn workflow_dispatches_on_the_named_write_before_the_author_returns() -> Result<()> {
    struct Pair {
        wrote: AtomicBool,
        started: tokio::sync::Notify,
    }
    #[async_trait::async_trait]
    impl Model for Pair {
        async fn complete(&self, r: Request<'_>) -> Result<Reply> {
            match r.agent {
                "api" if !self.wrote.swap(true, Ordering::SeqCst) => {
                    return Ok(setup_call(
                        1,
                        "write",
                        json!({"path":"./api.rs","content":"pub fn f() {}"}),
                    ));
                }
                "api" => self.started.notified().await,
                "tests" => {
                    let messages = format!("{:?}", r.messages);
                    assert!(
                        messages.contains("api.rs") && !messages.contains("api done"),
                        "{messages}"
                    );
                    self.started.notify_one();
                }
                "docs" => {
                    let messages = format!("{:?}", r.messages);
                    assert!(messages.contains("api done") && messages.contains("tests done"));
                }
                _ => panic!("unexpected assignment"),
            }
            Ok(Reply {
                text: format!("{} done", r.agent),
                ..Default::default()
            })
        }
    }
    let project = tempfile::tempdir()?;
    let mut agent = Agent::new(
        Arc::new(Pair {
            wrote: false.into(),
            started: tokio::sync::Notify::new(),
        }),
        Workspace::new(project.path())?,
    );
    agent.workers = 2;
    agent.access = Access::Write;
    let d = Dispatch::install(&mut agent, interface_plan(), true)?;
    tokio::time::timeout(
        Duration::from_secs(3),
        agent.run(&mut Session::default(), "build and test", Mode::Chat),
    )
    .await??;
    assert_eq!(
        std::fs::read_to_string(project.path().join("api.rs"))?,
        "pub fn f() {}"
    );
    let state = d.state.lock().unwrap();
    assert!(state.queue.finished());
    assert!(state.counts.started["tests"] < state.counts.finished["api"]);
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
        board: bool,
        graph: bool,
    }
    #[async_trait::async_trait]
    impl Model for Workers {
        async fn complete(&self, r: Request<'_>) -> Result<Reply> {
            let scope = format!("{:?}", r.messages);
            assert!(scope.contains("keep the public API"));
            assert_eq!(r.tools.iter().any(|t| t.name == "board"), self.board);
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
    for arm in ["board", "direct", "workflow", "hybrid"] {
        let (mode, graph) = trial_mode(arm)?;
        let project = tempfile::tempdir()?;
        std::fs::write(project.path().join("file"), "fixture")?;
        let mut a = Agent::new(
            Arc::new(Workers {
                code_done: false.into(),
                reviewed: Notify::new(),
                board: matches!(arm, "board" | "hybrid"),
                graph,
            }),
            Workspace::new(project.path())?,
        );
        a.workers = if graph { 2 } else { 4 };
        let dispatch = Dispatch::install(&mut a, sample(), graph)?;
        assert_eq!(graph, matches!(arm, "workflow" | "hybrid"));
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

#[test]
fn workflow_trial_compares_widths_without_changing_the_plan_or_exceeding_capacity() -> Result<()> {
    let dir = tempfile::tempdir()?;
    for (requested, expected) in [(None, 3), (Some(2), 2), (Some(10), 3)] {
        let mut a = Agent::new(Arc::new(Never), Workspace::new(dir.path())?);
        a.workers = 3;
        let plan = serde_json::from_value(json!({"workers":requested,"tasks":[
            {"name":"a","task":"work"},{"name":"b","task":"work"},
            {"name":"c","task":"work"},{"name":"d","task":"work"}
        ]}))?;
        let d = Dispatch::install(&mut a, plan, false)?;
        let mut s = d.state.lock().unwrap();
        assert_eq!(s.queue.plan.tasks.len(), 4);
        assert_eq!(s.queue.take_ready().len(), expected);
        assert_eq!(a.workers, expected);
    }
    let mut a = Agent::new(Arc::new(Never), Workspace::new(dir.path())?);
    let invalid =
        serde_json::from_value(json!({"workers":0,"tasks":[{"name":"a","task":"check"}]}))?;
    assert!(Dispatch::install(&mut a, invalid, false).is_err());
    Ok(())
}

#[test]
fn workflow_trial_can_disable_the_prefill_wait_or_use_the_provider_default() -> Result<()> {
    struct Timed;
    #[async_trait::async_trait]
    impl Model for Timed {
        fn worker_prefill_timeout(&self, _: usize) -> Duration {
            Duration::from_secs(2)
        }
        async fn complete(&self, _: Request<'_>) -> Result<Reply> {
            panic!("timing only")
        }
    }
    let root = tempfile::tempdir()?;
    for (timeout, expected) in [(None, 2000), (Some(0), 0), (Some(750), 750)] {
        let mut a = Agent::new(Arc::new(Timed), Workspace::new(root.path())?);
        let plan = serde_json::from_value(json!({
            "prefill_ms": timeout, "tasks":[{"name":"job","task":"work"}]
        }))?;
        let d = Dispatch::install(&mut a, plan, false)?;
        assert_eq!(
            d.worker_prefill_timeout(16),
            Duration::from_millis(expected)
        );
    }
    Ok(())
}

#[tokio::test]
async fn workflow_trial_can_request_direct_worker_responses() -> Result<()> {
    struct Direct;
    #[async_trait::async_trait]
    impl Model for Direct {
        async fn complete(&self, r: Request<'_>) -> Result<Reply> {
            assert_eq!(r.agent, "author");
            assert!(r.options.prefer_direct);
            Ok(Reply {
                text: "ready".into(),
                ..Default::default()
            })
        }
    }
    let root = tempfile::tempdir()?;
    let mut a = Agent::new(Arc::new(Direct), Workspace::new(root.path())?);
    let plan = serde_json::from_value(json!({
        "prefer_direct":true,"tasks":[{"name":"author","task":"work"}]
    }))?;
    let d = Dispatch::install(&mut a, plan, false)?;
    a.run(&mut Session::default(), "go", Mode::Chat).await?;
    assert_eq!(d.state.lock().unwrap().counts.replies, 1);
    Ok(())
}

#[test]
fn workflow_startup_counts_the_first_output_once_relative_to_each_start() {
    let mut c = Counts::default();
    c.track("author", &Event::Start("scope"), 17.0);
    c.track("author", &Event::Thinking("first"), 19.0);
    c.track("author", &Event::Delta("later"), 20.0);
    let metrics = serde_json::to_value(&c).unwrap();
    assert_eq!(metrics["startup"]["author"], 2.0);
}
