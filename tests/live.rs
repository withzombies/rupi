//! Explicit local-model evaluation. Ordinary test runs never contact a model.
use anyhow::{Context, Result, ensure};
use rupi::{
    Access, Agent, Event, Mode, Observer, Session,
    discovery::{Config, preset},
    http::Endpoint,
    tools::Workspace,
};
use serde_json::json;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

#[derive(Default)]
struct Stats {
    active: usize,
    peak: usize,
    pending: BTreeMap<String, String>,
    writers: BTreeMap<String, String>,
    reports: BTreeSet<String>,
}
#[derive(Default)]
struct Trace(Mutex<Stats>);
impl Observer for Trace {
    fn event(&self, who: &str, event: Event<'_>) {
        let mut stats = self.0.lock().unwrap();
        match event {
            Event::Start(_) => {
                stats.active += 1;
                stats.peak = stats.peak.max(stats.active);
            }
            Event::Done => stats.active -= 1,
            Event::Tool(call) => {
                let file = call.args["path"]
                    .as_str()
                    .and_then(|s| Path::new(s).file_name()?.to_str())
                    .unwrap_or_default();
                eprintln!(
                    "  {who} {} {}",
                    call.name.escape_debug(),
                    file.escape_debug()
                );
                if matches!(call.name.as_str(), "write" | "edit") {
                    stats.pending.insert(who.into(), file.into());
                }
            }
            Event::Error(e) | Event::Next(e) => eprintln!("  {who} {e:?}"),
            Event::Result(result) => {
                if let Some(file) = stats.pending.remove(who)
                    && !result.error
                {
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

#[tokio::test]
#[ignore = "needs Superalloy on localhost:8080 with a tool-capable model and a sandboxed C++ compiler"]
async fn superalloy_four_writers_and_lead_integration() -> Result<()> {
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
    let directory = tempfile::tempdir()?;
    let workspace = Workspace::new(directory.path())?;
    let mut agent = Agent::new(
        Arc::new(choice.endpoint.model(&choice.id)),
        workspace.clone(),
    );
    let trace = Arc::new(Trace::default());
    agent.observer = trace.clone();
    // The model gets only the disposable project. We run the checks ourselves.
    agent.access = Access::Write;
    agent.workers = 4;
    agent.max_steps = 16;
    let mut session = Session::default();
    let start = Instant::now();
    let task = "Launch exactly four workers together. Each must write one C++17 source with \
                one global function and report back. a.cpp defines int a() returning 5, \
                b.cpp defines int b() returning 7, c.cpp defines int c() returning 11, \
                d.cpp defines int d() returning 19. You, the lead, write main.cpp declaring \
                and calling all four functions and printing only the sum. No extra files. \
                I will compile and test.";
    let answer = tokio::time::timeout(
        Duration::from_secs(300),
        agent.run(&mut session, task, Mode::Swarm),
    )
    .await
    .context("swarm took more than five minutes")??;
    {
        let stats = trace.0.lock().unwrap();
        eprintln!(
            "Finished in {:.1}s · peak {} workers · writers {:?} · {} reports",
            start.elapsed().as_secs_f64(),
            stats.peak,
            stats.writers,
            stats.reports.len()
        );
        assert_eq!(stats.active, 0);
        assert_eq!(stats.peak, 4);
        assert_eq!(stats.reports.len(), 4);
        assert_eq!(
            stats.writers.get("main.cpp").map(String::as_str),
            Some("lead"),
            "lead report {answer:?}"
        );
        let workers: BTreeSet<_> = ["a.cpp", "b.cpp", "c.cpp", "d.cpp"]
            .map(|file| stats.writers[file].clone())
            .into_iter()
            .collect();
        assert_eq!(workers, stats.reports);
        assert!(!workers.contains("lead"));
    }
    assert_eq!(
        workspace.execute("ls", &json!({})).await?,
        "a.cpp\nb.cpp\nc.cpp\nd.cpp\nmain.cpp"
    );
    // Link a second program against the generated units to catch a main
    // that guesses 42 even when one of the definitions is wrong.
    let check = "int a(), b(), c(), d();\nint main(){ return !(a()==5 && b()==7 && c()==11 && d()==19); }\n";
    workspace
        .execute("write", &json!({"path":"check.cpp","content":check}))
        .await?;
    let output = workspace
        .execute(
            "bash",
            &json!({"timeout":30,"command":r#"
        set -e
        c++ -std=c++17 a.cpp b.cpp c.cpp d.cpp check.cpp -o "$HOME/check"
        "$HOME/check"
        c++ -std=c++17 a.cpp b.cpp c.cpp d.cpp main.cpp -o "$HOME/sum"
        "$HOME/sum"
    "#}),
        )
        .await?;
    ensure!(output.trim() == "42", "expected the sum 42");
    Ok(())
}
