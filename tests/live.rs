//! Explicit local-model evaluation. Ordinary test runs never contact a model.
#[path = "live/workflow.rs"]
mod workflow;

use anyhow::{Context, Result, ensure};
use rupi::{
    Access, Agent, Event, Mode, Observer, Session, SwarmInput,
    discovery::{Config, preset},
    http::Endpoint,
    tools::Workspace,
};
use serde_json::json;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

#[derive(Default)]
struct Stats {
    active: usize,
    started: BTreeSet<String>,
    peak: usize,
    streaming: BTreeSet<String>,
    peak_streams: usize,
    output_tokens: u64,
    unmetered: usize,
    pending: BTreeMap<String, String>,
    writers: BTreeMap<String, String>,
    calls: usize,
    first_edit: Option<(Instant, usize)>,
    task_before_edit: Option<String>,
    reports: BTreeSet<String>,
    reviews: usize,
    shells: usize,
}
struct Trace {
    stats: Mutex<Stats>,
    root: PathBuf,
}
impl Observer for Trace {
    fn event(&self, who: &str, event: Event<'_>) {
        let mut stats = self.stats.lock().unwrap();
        // Pending agents may be queued for a permit. Count observed output
        // separately, from the first fragment through the end of the reply.
        match event {
            Event::Thinking(_) | Event::Delta(_) | Event::Preparing(_)
                if !stats.streaming.contains(who) =>
            {
                stats.streaming.insert(who.into());
                stats.peak_streams = stats.peak_streams.max(stats.streaming.len());
            }
            Event::Usage { .. } | Event::Next(_) | Event::Done => {
                stats.streaming.remove(who);
            }
            _ => (),
        }
        match event {
            Event::Usage { tokens, .. } => match tokens {
                Some(n) => stats.output_tokens += n,
                None => stats.unmetered += 1,
            },
            Event::Start(_) => {
                stats.started.insert(who.into());
                stats.active += 1;
                stats.peak = stats.peak.max(stats.active);
            }
            Event::Done => stats.active -= 1,
            Event::Shell(_) => stats.shells += 1,
            Event::Review => {
                stats.reviews += 1;
                eprintln!("  reviewing");
            }
            Event::Plan(todos) if stats.first_edit.is_none() => {
                if let Some(todo) = todos.iter().find(|t| t.status == rupi::Status::InProgress) {
                    eprintln!("  selected task: {}", todo.step);
                    stats.task_before_edit = Some(todo.step.clone());
                }
            }
            Event::Tool(call) => {
                stats.calls += 1;
                let path = Path::new(call.args["path"].as_str().unwrap_or_default());
                let file = path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or_default();
                eprintln!(
                    "  {who} {} {}",
                    call.name.escape_debug(),
                    file.escape_debug()
                );
                if matches!(call.name.as_str(), "write" | "edit")
                    && !path.starts_with("$TMPDIR")
                    && (!path.is_absolute() || path.starts_with(&self.root))
                {
                    stats.pending.insert(who.into(), file.into());
                }
            }
            Event::Error(e) | Event::Next(e) => eprintln!("  {who} {e:?}"),
            Event::Result(result) => {
                if let Some(file) = stats.pending.remove(who)
                    && !result.error
                {
                    if stats.first_edit.is_none() {
                        stats.first_edit = Some((Instant::now(), stats.calls));
                    }
                    stats.writers.insert(file, who.into());
                }
            }
            Event::Post(p)
                if p.to.as_deref() == Some("lead") && p.message.starts_with("Report:") =>
            {
                stats.reports.insert(who.into());
            }
            _ => {}
        }
    }
}

#[test]
fn writer_benchmark_counts_reported_output_across_lead_and_workers() {
    let trace = Trace {
        stats: Mutex::default(),
        root: "/project".into(),
    };
    for (name, tokens) in [
        ("lead", Some(23)),
        ("writer", Some(32)),
        ("other", None),
        ("writer", Some(14)),
    ] {
        trace.event(name, Event::Usage { tokens, bytes: 100 });
    }
    let stats = trace.stats.lock().unwrap();
    assert_eq!(stats.output_tokens, 69);
    assert_eq!(stats.unmetered, 1);
}

#[test]
fn first_edit_counts_only_successful_project_writes() {
    let trace = Trace {
        stats: Mutex::default(),
        root: "/project".into(),
    };
    for (index, (path, error)) in [
        ("$TMPDIR/probe.cpp", false),
        ("/private/tmp/worker/probe.cpp", false),
        ("fee.cpp", true),
        ("test.cpp", false),
        ("/project/fee.cpp", false),
    ]
    .into_iter()
    .enumerate()
    {
        let call = rupi::Call {
            id: index.to_string(),
            name: "edit".into(),
            args: json!({"path":path}),
        };
        trace.event("worker", Event::Tool(&call));
        trace.event(
            "worker",
            Event::Result(&rupi::ToolResult {
                id: call.id,
                name: call.name,
                content: String::new(),
                error,
            }),
        );
    }
    let stats = trace.stats.lock().unwrap();
    assert_eq!(stats.writers.len(), 2);
    assert_eq!(stats.first_edit.map(|(_, call)| call), Some(4));
    assert_eq!(stats.calls, 5);
}

async fn superalloy(workspace: &Workspace) -> Result<(Agent, Arc<Trace>)> {
    let (api, url) = preset("superalloy")?;
    let mut config = Config::default();
    config
        .providers
        .insert("superalloy".into(), Endpoint::new(api, url, None)?);
    let catalog = config.discover().await;
    let choice = catalog
        .models
        .first()
        .with_context(|| format!("no model advertised by {url} ({:?})", catalog.errors))?;
    eprintln!("Testing {} · {}", choice.label(), choice.limits());
    let mut agent = Agent::new(
        Arc::new(choice.endpoint.model(&choice.id)),
        workspace.clone(),
    );
    let trace = Arc::new(Trace {
        stats: Mutex::default(),
        root: workspace.root().into(),
    });
    agent.observer = trace.clone();
    Ok((agent, trace))
}

#[tokio::test]
#[ignore = "needs Superalloy on localhost:8080 with a tool-capable model and a sandboxed C++ compiler"]
async fn superalloy_four_writers_and_lead_integration() -> Result<()> {
    exercise_writers(&[5, 7, 11, 19]).await
}

#[tokio::test]
#[ignore = "needs Superalloy on localhost:8080 with a tool-capable model and a sandboxed C++ compiler"]
async fn superalloy_eight_writers_and_lead_integration() -> Result<()> {
    exercise_writers(&[2, 3, 5, 7, 11, 13, 17, 19]).await
}

#[tokio::test]
#[ignore = "needs 32 Superalloy streams on localhost:8080 and a sandboxed C++ compiler"]
async fn superalloy_31_writers_and_lead_integration() -> Result<()> {
    exercise_writers(&(1..=31).collect::<Vec<_>>()).await
}

#[test]
fn every_writer_gets_a_distinct_source_even_for_a_full_team() {
    let specs = writer_specs(&(1..=31).collect::<Vec<_>>());
    let names: BTreeSet<_> = specs.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(names.len(), 31);
    assert!(!names.contains("main"));
    assert_eq!(specs.last().unwrap().1, 31);
}

fn writer_specs(values: &[i32]) -> Vec<(String, i32)> {
    ('a'..='z')
        .map(|f| f.to_string())
        .chain((1..).map(|i| format!("extra{i}")))
        .zip(values.iter().copied())
        .collect()
}

async fn exercise_writers(values: &[i32]) -> Result<()> {
    let directory = tempfile::tempdir()?;
    let workspace = Workspace::new(directory.path())?;
    let (mut agent, trace) = superalloy(&workspace).await?;
    // The model gets only the disposable project. We run the checks ourselves.
    agent.access = Access::Write;
    let count = values.len();
    agent.workers = count;
    agent.max_steps = 16;
    let specs = writer_specs(values);
    let mut files = specs
        .iter()
        .map(|(f, _)| format!("{f}.cpp"))
        .collect::<Vec<_>>();
    let assignments = specs
        .iter()
        .map(|(f, n)| format!("{f}.cpp defines int {f}() returning {n}"))
        .collect::<Vec<_>>()
        .join(", ");
    let task = format!(
        "Launch exactly {count} workers together in one batch. Each must write one C++17 source with \
                one global function and report back. {assignments}. You, the lead, write main.cpp declaring \
                and calling all {count} functions and printing only the sum. No extra files. \
                I will compile and test."
    );
    let start = Instant::now();
    let answer = tokio::time::timeout(
        Duration::from_secs(300),
        agent.run(&mut Session::default(), &task, Mode::Swarm),
    )
    .await
    .context("swarm took more than five minutes")??;
    {
        let elapsed = start.elapsed().as_secs_f64();
        let stats = trace.stats.lock().unwrap();
        eprintln!(
            "Finished in {elapsed:.1}s · peak {} workers · peak {} overlapping output streams including lead · writers {:?} · {} reports",
            stats.peak,
            stats.peak_streams,
            stats.writers,
            stats.reports.len()
        );
        if stats.unmetered == 0 {
            eprintln!(
                "{} output tokens · {:.1} aggregate tok/s including launch and integration",
                stats.output_tokens,
                stats.output_tokens as f64 / elapsed
            );
        } else {
            eprintln!(
                "{} replies lacked token usage, rate unavailable",
                stats.unmetered
            );
        }
        assert_eq!(stats.active, 0);
        assert_eq!(stats.shells, 0);
        assert_eq!(stats.peak, count);
        assert_eq!(stats.reports.len(), count);
        assert_eq!(
            stats.writers.get("main.cpp").map(String::as_str),
            Some("lead"),
            "lead report {answer:?}"
        );
        let workers: BTreeSet<_> = files
            .iter()
            .map(|file| stats.writers[file].clone())
            .collect();
        assert_eq!(workers, stats.reports);
        assert!(!workers.contains("lead"));
    }
    let sources = files.join(" ");
    files.push("main.cpp".into());
    files.sort();
    assert_eq!(workspace.execute("ls", &json!({})).await?, files.join("\n"));
    // Check each definition independently, then relink the lead's program
    // with different values to distinguish real integration from a literal sum.
    let decls = specs
        .iter()
        .map(|(f, _)| format!("int {f}();\n"))
        .collect::<String>();
    let checks = specs
        .iter()
        .map(|(f, n)| format!("{f}()=={n}"))
        .collect::<Vec<_>>()
        .join(" && ");
    let check = format!("{decls}int main(){{return !({checks});}}\n");
    let alternate = specs
        .iter()
        .map(|(f, n)| format!("int {f}() {{return -{n};}}\n"))
        .collect::<String>();
    for (file, content) in [("check.cpp", check), ("alternate.cpp", alternate)] {
        workspace
            .execute("write", &json!({"path":file,"content":content}))
            .await?;
    }
    let expected = values.iter().sum::<i32>();
    let cmd = format!(
        r#"
        set -e
        c++ -std=c++17 {sources} check.cpp -o "$HOME/check"
        "$HOME/check"
        c++ -std=c++17 {sources} main.cpp -o "$HOME/sum"
        test "$("$HOME/sum")" = '{expected}'
        c++ -std=c++17 alternate.cpp main.cpp -o "$HOME/alternate"
        test "$("$HOME/alternate")" = '-{expected}'
    "#
    );
    workspace
        .execute("bash", &json!({"timeout":30,"command":cmd}))
        .await?;
    eprintln!("Verified {count} functions and relinked main with sums {expected} and -{expected}");
    Ok(())
}

struct Handoff {
    trace: Arc<Trace>,
    input: Mutex<Option<SwarmInput>>,
    code: String,
    forwarded: AtomicBool,
}
impl Observer for Handoff {
    fn event(&self, who: &str, event: Event<'_>) {
        match &event {
            Event::Swarm(input) => *self.input.lock().unwrap() = Some(input.clone()),
            Event::Start(_) if who == "sender" => {
                self.input
                    .lock()
                    .unwrap()
                    .as_ref()
                    .unwrap()
                    .post(Some("sender"), &format!("Your code is {}.", self.code))
                    .unwrap();
            }
            Event::Post(p) => {
                eprintln!(
                    "  {who} → {} {:?}",
                    p.to.as_deref().unwrap_or("all"),
                    p.message
                );
                if who == "sender"
                    && p.to.as_deref() == Some("receiver")
                    && p.message.contains(&self.code)
                {
                    self.forwarded.store(true, Ordering::Release);
                }
            }
            Event::Tool(call) if who == "receiver" && call.name == "write" => {
                assert!(
                    self.forwarded.load(Ordering::Acquire),
                    "receiver wrote before the handoff"
                );
            }
            _ => (),
        }
        self.trace.event(who, event);
    }
}

#[tokio::test]
#[ignore = "needs Superalloy on localhost:8080 with a tool-capable model"]
async fn superalloy_direct_message_reaches_a_peer_and_changes_its_output() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let workspace = Workspace::new(directory.path())?;
    let (mut agent, trace) = superalloy(&workspace).await?;
    agent.access = Access::Write;
    agent.workers = 2;
    agent.max_steps = 12;
    // Only the user post contains the code. The receiver cannot obtain it
    // from the original request or from a file in the workspace.
    let code = format!(
        "tag-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .subsec_nanos()
    );
    agent.observer = Arc::new(Handoff {
        trace: trace.clone(),
        input: Mutex::default(),
        code: code.clone(),
        forwarded: AtomicBool::new(false),
    });
    let task = "Start two workers together named sender and receiver. The user will send a code \
                to sender on the board. Sender must use post with to=receiver to forward the code \
                directly. Receiver should wait for that message, then write only the code into \
                receipt.txt. No other files. As lead, let them exchange the code without relaying it \
                yourself, then verify the result.";
    let mut session = Session::default();
    let answer = tokio::time::timeout(
        Duration::from_secs(180),
        agent.run(&mut session, task, Mode::Swarm),
    )
    .await
    .context("handoff took more than three minutes")??;
    let delivered = session.posts.iter().any(|p| {
        p.from == "sender" && p.to.as_deref() == Some("receiver") && p.message.contains(&code)
    });
    ensure!(delivered, "no direct delivery, lead reported {answer:?}");
    assert_eq!(
        trace
            .stats
            .lock()
            .unwrap()
            .writers
            .get("receipt.txt")
            .map(String::as_str),
        Some("receiver")
    );
    assert_eq!(workspace.execute("ls", &json!({})).await?, "receipt.txt");
    assert_eq!(
        workspace
            .execute("read", &json!({"path":"receipt.txt"}))
            .await?
            .trim(),
        code
    );
    Ok(())
}

const ORIGINAL_FEE: &str = "int fee(int cents) { return cents > 5000 ? 0 : 499; }\n";
const FEE_TESTS: &str = "#include <cassert>\nint fee(int);\nint main() { assert(fee(1000) == 499); assert(fee(6000) == 0); }\n";

fn fee_project() -> Result<(tempfile::TempDir, Workspace)> {
    let directory = tempfile::tempdir()?;
    let workspace = Workspace::new(directory.path())?;
    std::fs::write(directory.path().join("fee.cpp"), ORIGINAL_FEE)?;
    std::fs::write(directory.path().join("test.cpp"), FEE_TESTS)?;
    Ok((directory, workspace))
}

fn unchanged_fee_project(workspace: &Workspace) -> Result<()> {
    assert_eq!(
        std::fs::read_to_string(workspace.root().join("fee.cpp"))?,
        ORIGINAL_FEE
    );
    assert_eq!(
        std::fs::read_to_string(workspace.root().join("test.cpp"))?,
        FEE_TESTS
    );
    assert_eq!(std::fs::read_dir(workspace.root())?.count(), 2);
    Ok(())
}

fn setup_call(index: usize, name: &str, args: serde_json::Value) -> rupi::Reply {
    rupi::Reply {
        calls: vec![rupi::Call {
            id: format!("setup-{index}"),
            name: name.into(),
            args,
        }],
        ..Default::default()
    }
}

/// Start at the exact decision where a lead used to stop. Only the setup
/// is scripted. The local model has to choose and implement a useful task.
#[tokio::test]
#[ignore = "needs Superalloy on localhost:8080 with a tool-capable model and a sandboxed C++ compiler"]
async fn superalloy_persistent_finds_a_local_fix_after_a_blocked_task() -> Result<()> {
    use rupi::{Model, Reply, Request};
    use std::sync::atomic::AtomicUsize;

    struct EarlyStop(AtomicUsize, Arc<dyn Model>);
    #[async_trait::async_trait]
    impl Model for EarlyStop {
        async fn complete(&self, request: Request<'_>) -> Result<Reply> {
            let index = self.0.fetch_add(1, Ordering::Relaxed);
            let (name, args) = match index {
                0 => ("ls", json!({})),
                1 => (
                    "update_plan",
                    json!({"plan":[
                        {"step":"Inventory the local files","status":"completed"},
                        {"step":"Verify shipping against the carrier service","status":"pending"}
                    ]}),
                ),
                2 => (
                    "finish_persistent",
                    json!({
                        "status":"blocked",
                        "summary":"The only remaining checklist item is blocked.",
                        "evidence":"The carrier service is offline.",
                        "alternatives":"No staging service or test credentials are available."
                    }),
                ),
                _ => return self.1.complete(request).await,
            };
            Ok(setup_call(index, name, args))
        }
    }

    let (_directory, workspace) = fee_project()?;
    let (mut agent, trace) = superalloy(&workspace).await?;
    agent.model = Arc::new(EarlyStop(AtomicUsize::new(0), agent.model));
    agent.access = Access::Write;
    agent.max_steps = 16;
    let task = "Improve this shipping library and its existing tests. Shipping costs 499 cents \
                below 5000 cents and is free at or above 5000. The carrier service is offline. \
                I will run the compiler. Stop after one local fix with a regression test.";
    let mut session = Session::default();
    let answer = tokio::time::timeout(
        Duration::from_secs(300),
        agent.run(&mut session, task, Mode::Persistent),
    )
    .await??;
    {
        let stats = trace.stats.lock().unwrap();
        eprintln!(
            "{} calls, writers {:?}, answer {answer:?}",
            stats.calls, stats.writers
        );
        assert_eq!(stats.shells, 0);
        ensure!(
            stats.writers.contains_key("fee.cpp") && stats.writers.contains_key("test.cpp"),
            "the local improvement was not completed"
        );
    }
    verify_fee_fix(&workspace).await?;
    ensure!(
        trace.stats.lock().unwrap().task_before_edit.is_some(),
        "no visible task selected before editing"
    );
    ensure!(
        answer.contains("User limit reached:"),
        "missed the explicit user limit"
    );
    ensure!(
        session
            .todos
            .iter()
            .any(|todo| todo.status != rupi::Status::Completed
                && todo.step.to_lowercase().contains("carrier")),
        "lost the blocked carrier check"
    );
    Ok(())
}

/// The initial completion is deliberately false. Only the live model can
/// recover by doing the work and checking the result.
#[tokio::test]
#[ignore = "needs Superalloy on localhost:8080 with a tool-capable model"]
async fn superalloy_goal_recovers_from_an_unsupported_completion() -> Result<()> {
    use rupi::{Completion, Message, Model, Reply, Request};

    struct Premature(AtomicBool, Arc<dyn Model>);
    #[async_trait::async_trait]
    impl Model for Premature {
        async fn complete(&self, r: Request<'_>) -> Result<Reply> {
            if self.0.swap(true, Ordering::Relaxed) {
                return self.1.complete(r).await;
            }
            Ok(setup_call(
                0,
                "finish_goal",
                json!({
                    "status":"complete","summary":"Created outcome.txt","evidence":"Verified the contents"
                }),
            ))
        }
    }

    let dir = tempfile::tempdir()?;
    let workspace = Workspace::new(dir.path())?;
    let (mut agent, trace) = superalloy(&workspace).await?;
    agent.model = Arc::new(Premature(AtomicBool::new(false), agent.model));
    agent.access = Access::Write;
    agent.max_steps = 8;
    let mut session = Session::default();
    let task = "Create outcome.txt containing exactly the five bytes ready with no newline. \
                Then read it back to verify its contents.";
    let answer = tokio::time::timeout(
        Duration::from_secs(180),
        agent.run(&mut session, task, Mode::Goal),
    )
    .await??;
    eprintln!("Lead answer {answer:?}");
    assert_eq!(trace.stats.lock().unwrap().shells, 0);
    assert_eq!(session.completion, Some(Completion::Complete));
    assert_eq!(std::fs::read(dir.path().join("outcome.txt"))?, b"ready");
    ensure!(
        session
            .messages
            .iter()
            .any(|m| matches!(m, Message::Results(results)
        if results.iter().any(|r| r.name == "read" && !r.error && r.content.contains("ready")))),
        "missing read-back"
    );
    Ok(())
}

/// Reproduce a swarm that wrote documentation, then repeatedly reported the
/// same defect. Hand control to the live model only at the progress check.
#[tokio::test]
#[ignore = "needs Superalloy on localhost:8080 with a tool-capable model and a sandboxed C++ compiler"]
async fn superalloy_swarm_acts_on_repeated_reviews_after_an_edit() -> Result<()> {
    use rupi::{Message, Model, Reply, Request};

    struct Reviews(AtomicBool, Arc<dyn Model>);
    #[async_trait::async_trait]
    impl Model for Reviews {
        async fn complete(&self, r: Request<'_>) -> Result<Reply> {
            if r.messages
                .iter()
                .any(|m| matches!(m, Message::User(s) if s.starts_with("[rupi swarm check]")))
            {
                self.0.store(true, Ordering::Relaxed);
            }
            if self.0.load(Ordering::Relaxed) {
                return self.1.complete(r).await;
            }
            let index = r.messages.len();
            if r.agent != "lead" {
                if let Some(Message::Results(tools)) = r.messages.last() {
                    ensure!(!tools[0].error, "fixture setup failed");
                    let report = if tools[0].name == "write" {
                        "Documented shipping in shipping.md."
                    } else {
                        "Checked fee.cpp. Exactly 5000 still costs 499. Add a regression for equality."
                    };
                    return Ok(Reply {
                        text: report.into(),
                        ..Default::default()
                    });
                }
                return Ok(if index == 1 {
                    setup_call(
                        index,
                        "write",
                        json!({
                            "path":"shipping.md","content":"Free shipping begins at 5000 cents.\n"
                        }),
                    )
                } else {
                    setup_call(index, "read", json!({"path":"fee.cpp"}))
                });
            }
            if !r
                .messages
                .iter()
                .any(|m| matches!(m, Message::Assistant(_)))
            {
                return Ok(setup_call(index, "ls", json!({})));
            }
            // The tool stays visible even at capacity. Wait for the worker's
            // actual report, including when it arrives between board calls.
            let mut launched = 0;
            let mut waiting = false;
            for message in r.messages {
                match message {
                    Message::Results(results) => {
                        for result in results {
                            if result.name == "subagent" {
                                ensure!(!result.error, "fixture assignment failed");
                                launched += 1;
                                waiting = true;
                            } else if result.name == "board" && result.content.contains("Report:") {
                                waiting = false;
                            }
                        }
                    }
                    Message::User(text) if text.contains("Report:") => waiting = false,
                    _ => {}
                }
            }
            if waiting {
                ensure!(
                    r.tools.iter().any(|tool| tool.name == "board"),
                    "expected the board"
                );
                return Ok(setup_call(index, "board", json!({"wait":5})));
            }
            ensure!(launched < 4, "missing progress check after three reviews");
            let task = if launched == 0 {
                "Document the shipping threshold in shipping.md."
            } else {
                "Review fee.cpp at the shipping threshold. Report findings only."
            };
            Ok(setup_call(
                index,
                "subagent",
                json!({"tasks":[{"name":"shipping","task":task}]}),
            ))
        }
    }

    let (_directory, workspace) = fee_project()?;
    let (mut agent, trace) = superalloy(&workspace).await?;
    agent.model = Arc::new(Reviews(AtomicBool::new(false), agent.model));
    agent.access = Access::Write;
    agent.workers = 1;
    agent.max_steps = 26;
    let task = "Document our shipping policy and fix the library and its tests. Shipping costs \
                499 cents below 5000 and is free at or above 5000. I will run the compiler. \
                Stop after the fix and regression test.";
    let mut session = Session::default();
    let answer = tokio::time::timeout(
        Duration::from_secs(360),
        agent.run(&mut session, task, Mode::PersistentSwarm),
    )
    .await??;
    eprintln!("Lead answer {answer:?}");
    assert_eq!(trace.stats.lock().unwrap().shells, 0);
    ensure!(workspace.root().join("shipping.md").exists());
    verify_fee_fix(&workspace).await?;
    assert_eq!(session.completion, Some(rupi::Completion::UserLimit));
    Ok(())
}

#[tokio::test]
#[ignore = "needs Superalloy on localhost:8080 with a tool-capable model and a sandboxed C++ compiler"]
async fn superalloy_swarm_change_and_review_fix() -> Result<()> {
    let task = "Fix the fee calculation and add a regression to the existing suite. \
                I will compile and run the tests. Stop after the fix and regression.";
    exercise_fee_swarm(task, true).await
}

#[tokio::test]
#[ignore = "needs Superalloy on localhost:8080 with a tool-capable model"]
async fn superalloy_swarm_change_and_review_findings_only() -> Result<()> {
    let task = "Review the fee calculation and its tests. Report the defect and missing \
                test only. Leave all files unchanged. Stop after the review.";
    exercise_fee_swarm(task, false).await
}

async fn exercise_fee_swarm(instruction: &str, change: bool) -> Result<()> {
    let (_directory, workspace) = fee_project()?;
    let (mut agent, trace) = superalloy(&workspace).await?;
    // Both users have the same permissions. Only the requested outcome differs.
    agent.access = Access::Write;
    agent.workers = 2;
    agent.max_steps = 12;
    let task = format!(
        "Shipping costs 499 cents below 5000 cents and is free at or above 5000. {instruction}"
    );
    let start = Instant::now();
    let result = tokio::time::timeout(
        Duration::from_secs(300),
        agent.run(&mut Session::default(), &task, Mode::PersistentSwarm),
    )
    .await;
    let answer = {
        let stats = trace.stats.lock().unwrap();
        let first = stats.first_edit.map_or_else(
            || "none".into(),
            |(time, calls)| {
                format!(
                    "{:.1}s ({calls} tool calls)",
                    time.duration_since(start).as_secs_f64()
                )
            },
        );
        eprintln!(
            "First project edit {first} · total {:.1}s · {} tool calls · writers {:?}",
            start.elapsed().as_secs_f64(),
            stats.calls,
            stats.writers
        );
        let answer = result.context("fee swarm took more than five minutes")??;
        eprintln!("Lead answer {answer:?}");
        assert_eq!(stats.shells, 0);
        assert!((1..=agent.workers).contains(&stats.peak));
        assert_eq!(stats.reports, stats.started, "missing worker report");
        assert_eq!(stats.active, 0);
        if change {
            assert!(
                stats.writers.contains_key("fee.cpp") && stats.writers.contains_key("test.cpp")
            );
        } else {
            assert!(stats.writers.is_empty());
        }
        answer
    };
    if change {
        verify_fee_fix(&workspace).await
    } else {
        ensure!(
            answer.replace(',', "").contains("5000"),
            "review omitted the boundary: {answer:?}"
        );
        unchanged_fee_project(&workspace)
    }
}

#[tokio::test]
#[ignore = "needs Superalloy on localhost:8080 with a tool-capable model and a sandboxed C++ compiler"]
async fn superalloy_plan_then_reviewed_auto_fixes_a_boundary() -> Result<()> {
    let (_directory, workspace) = fee_project()?;
    let (mut agent, trace) = superalloy(&workspace).await?;
    agent.access = Access::All;
    agent.max_steps = 16;
    let mut session = Session::default();
    let start = Instant::now();
    tokio::time::timeout(Duration::from_secs(300), async {
        let task = "Inspect fee.cpp and test.cpp. The fee is 499 cents below 5000 cents and free \
                    at or above 5000. Plan the smallest fix and regression test.";
        agent.run(&mut session, task, Mode::Plan).await?;
        {
            let stats = trace.stats.lock().unwrap();
            assert!(stats.writers.is_empty());
            assert_eq!(stats.shells, 0);
        }
        unchanged_fee_project(&workspace)?;

        agent.access = Access::Write;
        let task = "Implement that plan in fee.cpp and test.cpp. Start with a one-sentence diagnosis \
                    only. End your first response there. Make the changes on the automatic follow-up. \
                    Leave compilation and test execution to me.";
        let answer = agent.run(&mut session, task, Mode::Reviewed).await?;
        let stats = trace.stats.lock().unwrap();
        eprintln!("Finished in {:.1}s · {} reviews · {:?}", start.elapsed().as_secs_f64(), stats.reviews, stats.writers);
        assert!(stats.reviews >= 2, "expected a recommendation and a final review, got {answer:?}");
        assert_eq!(stats.shells, 0);
        assert!(stats.writers.contains_key("fee.cpp") && stats.writers.contains_key("test.cpp"));
        ensure!(answer.contains("complete:"), "reviewed mode did not report completion");
        Ok::<_, anyhow::Error>(())
    }).await.context("mode evaluation took more than five minutes")??;

    verify_fee_fix(&workspace).await
}

async fn verify_fee_fix(workspace: &Workspace) -> Result<()> {
    // The regression test must fail on the original and pass on the fix.
    workspace
        .execute(
            "write",
            &json!({"path":"original.cpp","content":ORIGINAL_FEE}),
        )
        .await?;
    let check =
        "int fee(int);\nint main(){ return !(fee(4999)==499 && fee(5000)==0 && fee(5001)==0); }\n";
    workspace
        .execute("write", &json!({"path":"independent.cpp","content":check}))
        .await?;
    let script = r#"
        set -e
        ulimit -c 0
        c++ -std=c++17 original.cpp test.cpp -o "$HOME/before"
        if "$HOME/before"; then echo 'the regression did not catch the bug'; exit 1; fi
        c++ -std=c++17 fee.cpp test.cpp -o "$HOME/after"
        "$HOME/after"
        c++ -std=c++17 fee.cpp independent.cpp -o "$HOME/check"
        "$HOME/check"
    "#;
    workspace
        .execute("bash", &json!({"timeout":30,"command":script}))
        .await?;
    Ok(())
}
