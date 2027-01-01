use anyhow::{Context, Result, bail, ensure};
use clap::{Parser, ValueEnum};
use rupi::{
    discovery::{Catalog, Config, preset},
    http::{Api, Effort, Endpoint},
    tools::Workspace,
    *,
};
use std::io::Write as _;
use std::{
    env,
    io::{self, IsTerminal, Read},
    path::PathBuf,
    sync::Arc,
};
mod activity;
mod attachments;
mod changes;
mod operations;
mod outcomes;
mod print;
use outcomes::Outcomes;
mod sessions;
mod shutdown;
mod ui;
mod workspace;
#[derive(Parser)]
#[command(version,about="A small local-first coding agent",group=clap::ArgGroup::new("mode").args(["plan","goal","swarm","reviewed"]))]
struct Cli {
    /// Run a single prompt and print the final answer
    #[arg(short, long, conflicts_with = "prompt")]
    print: Option<String>,
    /// Emit JSON Lines tool results and a final outcome for scripts
    #[arg(long, requires = "print", conflicts_with = "models")]
    json: bool,
    /// Retain bounded searchable agent shell logs for this print run
    #[arg(long, requires = "print")]
    shell_logs: bool,
    /// Include parent AGENTS.md and repository-wide Git readers up to the Git root
    #[arg(long)]
    repo_scope: bool,
    /// Initial interactive prompt
    prompt: Vec<String>,
    /// Continue the latest conversation in this workspace
    #[arg(short = 'c', long = "continue", conflicts_with = "resume")]
    latest: bool,
    /// Resume a conversation by ID (or "latest")
    #[arg(long, value_name = "ID")]
    resume: Option<String>,
    /// List saved conversations in this workspace without contacting a server
    #[arg(long, conflicts_with_all=["models","show_session","resume","latest","print","prompt"])]
    sessions: bool,
    /// Print a saved conversation without contacting a server
    #[arg(long, value_name="ID", conflicts_with_all=["models","resume","latest","print","prompt"])]
    show_session: Option<String>,
    /// Include locally saved model reasoning when inspecting a conversation
    #[arg(long, requires = "show_session")]
    show_reasoning: bool,
    /// Export recorded inference exchanges as JSON Lines, without executing tools
    #[arg(long,value_name="ID",conflicts_with_all=["sessions","models","show_session","resume","latest","print","prompt","no_log","sandbox_check"])]
    replay_session: Option<String>,
    /// Select one recorded request by number. Without --replay-to, emit its JSON body
    #[arg(long,requires="replay_session",value_parser=clap::value_parser!(u64).range(1..))]
    replay_request: Option<u64>,
    /// Send frozen request contexts to an explicit loopback model server for comparison
    #[arg(long, requires = "replay_session", value_name = "URL")]
    replay_to: Option<String>,
    /// Replace the selected request's system prompt with the contents of FILE
    #[arg(long, requires = "replay_request", value_name = "FILE")]
    replay_system: Option<PathBuf>,
    /// Save a one-shot conversation too
    #[arg(long)]
    log: bool,
    /// Disable reading and writing conversation logs
    #[arg(long, conflicts_with_all=["log","session_dir","resume","latest","sessions","show_session"])]
    no_log: bool,
    /// Override ~/.rupi/sessions and enable logging
    #[arg(long, value_name = "DIR")]
    session_dir: Option<PathBuf>,
    /// Select provider/model or a discovered model ID
    #[arg(short, long)]
    model: Option<String>,
    /// List discovered models and exit
    #[arg(long, conflicts_with_all=["latest", "resume"])]
    models: bool,
    /// local, ollama, superalloy, ds4, mtplx, openai or anthropic
    #[arg(long)]
    provider: Option<String>,
    /// Discover several named servers (repeat NAME=URL)
    #[arg(long,value_name="NAME=URL",conflicts_with_all=["provider","base_url","ask_key","key_stdin"])]
    endpoint: Vec<String>,
    /// Override the endpoint (root or API base)
    #[arg(long)]
    base_url: Option<String>,
    #[arg(long)]
    api: Option<Api>,
    /// Prompt privately for a single endpoint's API key
    #[arg(long, conflicts_with = "key_stdin")]
    ask_key: bool,
    /// Read a single endpoint's API key from the first line of stdin
    #[arg(long)]
    key_stdin: bool,
    /// Ask interactively by default, read-only in print mode
    #[arg(long)]
    access: Option<Access>,
    /// Set default and maximum Bash duration in seconds (normally no timeout)
    #[arg(long, value_name = "SECONDS", value_parser = clap::value_parser!(u64).range(Workspace::BASH_TIMEOUT_SECONDS))]
    bash_timeout: Option<u64>,
    /// Grant another writable directory inside the sandbox (repeatable)
    #[arg(long)]
    add_dir: Vec<PathBuf>,
    /// Grant another read-only directory (repeatable)
    #[arg(long, value_name = "DIR")]
    read_dir: Vec<PathBuf>,
    /// Grant a single read-only file (repeatable)
    #[arg(long, value_name = "FILE")]
    read_file: Vec<PathBuf>,
    /// Isolate Bash with a temporary home, restricted files and limited network access
    #[arg(long)]
    sandbox: bool,
    /// Trust a read-only SDK tree and put its bin on the shell PATH (repeatable)
    #[arg(long, value_name = "DIR")]
    toolchain: Vec<PathBuf>,
    /// Allow host loopback services on macOS. Linux stays in a private namespace
    #[arg(long)]
    allow_loopback: bool,
    /// Check the isolated shell and compilers without contacting a model
    #[arg(long, conflicts_with_all=["models","sessions","show_session","resume","latest","print","prompt","mode"])]
    sandbox_check: bool,
    /// Confirm image support if the server omits capability metadata
    #[arg(long)]
    vision: bool,
    /// Attach an image to the initial prompt (repeatable, up to four)
    #[arg(long)]
    image: Vec<PathBuf>,
    /// Ask the model for an editable follow-up after each answer
    #[arg(long)]
    suggest: bool,
    /// Provider reasoning effort. Use default to omit it
    #[arg(long, alias = "reasoning-effort")]
    effort: Option<Effort>,
    /// Show model-provided thinking blocks
    #[arg(long)]
    thinking: bool,
    /// Inspect and plan without writing or executing
    #[arg(long)]
    plan: bool,
    /// Continue until explicitly complete or blocked
    #[arg(long)]
    goal: bool,
    /// Coordinate parallel workers on a message board
    #[arg(long)]
    swarm: bool,
    /// Enable swarm scheduling by file readiness and task completion
    #[arg(long,conflicts_with_all=["plan","goal","reviewed","worker_worktrees","sandbox_check"])]
    workflow: bool,
    /// Keep improving until stopped, limited or blocked. Can combine with --swarm
    #[arg(long, conflicts_with_all = ["plan", "goal", "reviewed", "sandbox_check"])]
    persistent: bool,
    /// Ask a separate reviewer for a decision after each answer
    #[arg(long)]
    reviewed: bool,
    /// Enable Exa search. Prefer EXA_API_KEY or the private prompt
    #[arg(long, value_name="EXA_KEY",num_args=0..=1)]
    web: Option<Option<String>>,
    /// Allow Exa contents retrieval for recent HTTPS search results
    #[arg(long, requires = "web")]
    web_pages: bool,
    /// Enable lead references using a trusted local LSP server's Unix socket
    #[arg(long)]
    lsp_socket: Option<PathBuf>,
    /// Give each worker a separate Git worktree from HEAD for manual integration
    #[arg(long)]
    worker_worktrees: bool,
    /// Maximum active workers (default 8, or up to 31 on Superalloy NemoChonk or Qwen4-35B-A3B)
    #[arg(long)]
    workers: Option<usize>,
    /// Steps per agent (default 48, unlimited for persistent leads)
    #[arg(long)]
    max_steps: Option<usize>,
    /// Limit inference attempts per turn, including workers, reviewers, retries and restarts
    #[arg(long)]
    max_requests: Option<usize>,
    /// Stop a persistent lead after N steps with no new evidence
    #[arg(long, value_parser=clap::value_parser!(u32).range(1..))]
    max_idle_steps: Option<u32>,
    /// Override maximum output tokens per request
    #[arg(long)]
    max_tokens: Option<u32>,
    /// Send non-streaming requests
    #[arg(long)]
    no_stream: bool,
    /// Show tool activity in print mode
    #[arg(short, long)]
    verbose: bool,
}
impl Cli {
    fn mode(&self) -> Mode {
        if self.plan {
            Mode::Plan
        } else if self.goal {
            Mode::Goal
        } else if (self.swarm || self.workflow) && self.persistent {
            Mode::PersistentSwarm
        } else if self.swarm || self.workflow {
            Mode::Swarm
        } else if self.persistent {
            Mode::Persistent
        } else if self.reviewed {
            Mode::Reviewed
        } else {
            Mode::Chat
        }
    }
    fn config(&self) -> Result<Config> {
        let mut c = if !self.endpoint.is_empty() {
            let mut config = Config::default();
            for item in &self.endpoint {
                let Some((name, url)) = item.split_once('=') else {
                    bail!("expected NAME=URL")
                };
                ensure!(
                    !name.is_empty()
                        && name
                            .chars()
                            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'),
                    "invalid endpoint name"
                );
                let api = preset(name).map(|p| p.0).unwrap_or(Api::OpenAi);
                let ep = Endpoint::new(api, url, None)?;
                ensure!(
                    config.providers.insert(name.into(), ep).is_none(),
                    "duplicate endpoint name {name}"
                );
            }
            config
        } else if self.provider.is_none() && self.base_url.is_none() {
            ensure!(
                !self.ask_key && !self.key_stdin,
                "select one --provider or --base-url before supplying a key"
            );
            Config::local()?
        } else {
            let name = self.provider.as_deref().unwrap_or("custom");
            let (api, url) = match &self.base_url {
                Some(url) => (
                    preset(name).map(|p| p.0).unwrap_or(Api::OpenAi),
                    url.as_str(),
                ),
                None => preset(name)?,
            };
            let key = if self.ask_key {
                Some(rpassword::prompt_password("Provider key: ")?)
            } else if self.key_stdin {
                let mut s = String::new();
                io::stdin().read_line(&mut s)?;
                Some(s.trim().to_owned())
            } else {
                None
            };
            ensure!(key.as_ref().is_none_or(|s| !s.is_empty()), "empty API key");
            Config {
                providers: [(
                    name.into(),
                    Endpoint::new(self.api.unwrap_or(api), url, key)?,
                )]
                .into(),
            }
        };
        for ep in c.providers.values_mut() {
            if let Some(api) = self.api {
                ep.set_api(api)
            }
            ep.stream = !self.no_stream;
            ep.effort = self.effort;
            if let Some(n) = self.max_tokens {
                ensure!(n > 0, "max tokens must be positive");
                ep.set_max_tokens(n)
            }
        }
        Ok(c)
    }
}
fn clean(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect()
}
fn turn_answer(result: &Result<String>) -> Option<&str> {
    match result {
        Ok(answer) => Some(answer),
        Err(err) => err
            .downcast_ref::<PartialAnswer>()
            .map(|e| e.answer.as_str()),
    }
}
fn show(list: &Catalog) {
    for (i, m) in list.models.iter().enumerate() {
        let status = if m.loaded { "  (loaded)" } else { "" };
        let context = format!("  {}", m.limits());
        let vision = if m.vision == Some(true) {
            "  vision"
        } else {
            ""
        };
        let effort = m
            .endpoint
            .reasoning_effort()
            .filter(|e| *e != Effort::Default)
            .map(|e| format!("  effort {}", e.label()))
            .unwrap_or_default();
        println!(
            "{:>3}  {}{status}{context}{vision}{effort}",
            i + 1,
            clean(&m.label())
        )
    }
    for e in &list.errors {
        eprintln!("{}", clean(e))
    }
}
type OutcomeLog = Arc<std::sync::Mutex<Outcomes>>;
/// Session and initial request shared by the terminal and one-shot runner.
struct Startup {
    mode: Mode,
    thinking: bool,
    first: String,
    images: Vec<Image>,
    journal: Option<sessions::Journal>,
    saved: Option<sessions::Saved>,
}

#[derive(Clone)]
struct Settings {
    workflow: bool,
    lsp_socket: Option<PathBuf>,
    worker_worktrees: bool,
    workspace: Workspace,
    access: Access,
    workers: Option<usize>,
    max_steps: usize,
    max_requests: Option<usize>,
    max_idle_steps: Option<u32>,
    search: Option<Arc<dyn search::Search>>,
}
impl Settings {
    fn agent(&self, model: Arc<dyn Model>, observer: Arc<dyn Observer>) -> Agent {
        let mut agent = Agent::new(model, self.workspace.clone());
        agent.access = self.access;
        agent.observer = observer;
        if let Some(limit) = self.workers {
            agent.workers = limit;
        }
        agent.worker_worktrees = self.worker_worktrees;
        agent.workflow = self.workflow;
        agent.max_steps = self.max_steps;
        agent.max_requests = self.max_requests;
        agent.max_idle_steps = self.max_idle_steps;
        agent.lsp_socket = self.lsp_socket.clone();
        agent.search = self.search.clone();
        agent
    }
}
#[tokio::main]
async fn main() -> std::process::ExitCode {
    let cli = Cli::parse();
    let json = cli.json;
    let outcomes = OutcomeLog::default();
    let result = run(cli, outcomes.clone()).await;
    let log = outcomes.lock().unwrap();
    let (status, code) = log.status(result.is_err(), json);
    if json {
        println!(
            "{}",
            serde_json::json!({
                "version": 1,
                "type": "final",
                "turn_id": log.turn_id,
                "status": status,
                "completion": log.completion,
                "answer": log.answer,
                "error": result.err().map(|e| format!("{e:#}")),
                "requests": log.requests,
                "file_changes": log.changes,
                "unresolved_tools": log.unresolved(),
                "unresolved_workers": log.unresolved_workers(),
            })
        );
    } else if let Err(e) = result {
        // The terminal may be gone after a hangup.
        let _ = writeln!(std::io::stderr(), "Error: {e:#}");
    }
    std::process::ExitCode::from(code)
}
async fn run(mut cli: Cli, outcomes: OutcomeLog) -> Result<()> {
    ensure!(
        cli.max_steps != Some(0) && cli.workers != Some(0),
        "worker and step limits must be positive"
    );
    ensure!(
        cli.max_requests != Some(0),
        "request limit must be positive"
    );
    if cli.sandbox_check {
        let ws = cli.workspace()?;
        println!(
            "Sandbox · {} · {} · bash {}",
            std::env::consts::OS,
            ws.network_scope(),
            ws.bash_timeout_label()
        );
        // Use a fresh HOME for everything including the compiler probes.
        let script = r#"set -e
cd "$HOME"
echo "bash $BASH_VERSION · scratch writable"
for tool in git cmake c++ python3 node rustc cargo; do
    printf '%-10s' "$tool"
    command -v "$tool" || echo 'unavailable'
done
if command -v git >/dev/null; then
    git --version
    if git config --get user.name >/dev/null && git config --get user.email >/dev/null; then
        echo "Git identity configured"
    fi
fi
if command -v c++ >/dev/null; then
    printf '#include <iostream>\nint main() { std::cout << "C++ compile and run OK" << std::endl; }\n' > check.cpp
    c++ check.cpp -o check
    ./check
fi
if command -v rustc >/dev/null; then
    printf 'fn main() { println!("Rust compile and run OK"); }\n' > check.rs
    rustc check.rs -o rust-check
    ./rust-check
fi"#;
        let output = ws
            .execute("bash", &serde_json::json!({"command":script}))
            .await?;
        print!("{}", clean(&output));
        return Ok(());
    }
    let interactive =
        cli.print.is_none() && io::stdin().is_terminal() && io::stdout().is_terminal();
    let resume = cli.resume.as_deref().or(cli.latest.then_some("latest"));
    let journal = if !cli.no_log
        && !cli.models
        && (interactive
            || cli.log
            || cli.session_dir.is_some()
            || resume.is_some()
            || cli.sessions
            || cli.replay_session.is_some()
            || cli.show_session.is_some())
    {
        let dir = cli
            .session_dir
            .clone()
            .or_else(|| env::home_dir().map(|d| d.join(".rupi/sessions")))
            .context("no home directory · use --session-dir DIR or --no-log")?;
        Some(sessions::Journal::new(
            dir,
            env::current_dir()?.canonicalize()?,
        ))
    } else {
        None
    };
    if let Some(id) = &cli.replay_session {
        return journal
            .as_ref()
            .context("Session logging disabled")?
            .playback(
                id,
                cli.replay_request,
                cli.replay_to.as_deref(),
                cli.replay_system.as_deref(),
            )
            .await;
    }
    if cli.sessions {
        let entries = journal.as_ref().unwrap().list()?;
        if entries.is_empty() {
            println!("No saved sessions in this workspace.");
        }
        for e in entries {
            println!(
                "{}  {:>4}  {}  {}",
                e.id,
                e.age(),
                clean(&e.target.label),
                clean(&e.title)
            );
        }
        return Ok(());
    }
    if let Some(id) = &cli.show_session {
        let saved = journal
            .as_ref()
            .context("session logs disabled")?
            .load(id)?;
        let reasoning = if cli.show_reasoning {
            journal.as_ref().unwrap().reasoning(&saved)?
        } else {
            Default::default()
        };
        for (index, t) in saved.turns.into_iter().enumerate() {
            for message in t.prompts() {
                println!("› {}", clean(message));
            }
            if t.images > 0 {
                println!("[{} image(s) omitted]", t.images);
            }
            if let Some(items) = reasoning.get(&(index + 1)) {
                for item in items {
                    println!("{}", clean(item));
                }
            }
            if t.answer.is_none() || cli.verbose {
                for action in t.details() {
                    println!("  · {}", clean(action));
                }
            }
            println!("{}\n", clean(&t.response()));
        }
        return Ok(());
    }
    let saved = resume
        .map(|id| {
            journal
                .as_ref()
                .context("session logs disabled")?
                .load_for_resume(id)
        })
        .transpose()?;
    let config = cli.config()?;
    if cli.models {
        let list = config.discover().await;
        show(&list);
        ensure!(!list.models.is_empty(), "no models found");
        return Ok(());
    }
    let access = cli.access.unwrap_or(if interactive {
        Access::Ask
    } else {
        Access::Read
    });
    ensure!(
        interactive || access != Access::Ask,
        "ask requires a terminal"
    );
    let search = if let Some(value) = cli.web.take() {
        // Rupi uses this variable only for Exa. Host Bash inherits exported
        // variables as usual. Sandboxed shells start with a clean environment.
        let key = match value.or_else(|| {
            env::var("EXA_API_KEY")
                .ok()
                .filter(|s| !s.trim().is_empty())
        }) {
            Some(key) => key,
            None => rpassword::prompt_password("Exa key: ")?,
        };
        ensure!(
            !key.chars().any(char::is_whitespace),
            "expected one Exa key after --web · use --web -- PROMPT or --web -p PROMPT"
        );
        Some(
            Arc::new(search::Exa::new(key, "https://api.exa.ai")?.with_pages(cli.web_pages))
                as Arc<dyn search::Search>,
        )
    } else {
        None
    };
    let list = config.discover().await;
    let mut selected = if let Some(id) = &cli.model {
        Some(
            list.select(id)
                .inspect_err(|_| {
                    for error in &list.errors {
                        eprintln!("{}", clean(error))
                    }
                })?
                .clone(),
        )
    } else {
        list.models.first().cloned()
    };
    if let Some(saved) = &saved {
        let matching = saved.target.find(&list)?;
        ensure!(
            cli.model.is_none()
                || selected
                    .as_ref()
                    .is_some_and(|m| m.label() == matching.label()),
            "session uses {} · omit --model to resume it",
            clean(&matching.label())
        );
        selected = Some(matching.clone());
    }
    if let Some(c) = &mut selected {
        if interactive || !cli.image.is_empty() || c.provider == "ollama" {
            c.check_vision().await;
        }
        if c.vision.is_none() && cli.vision {
            c.vision = Some(true)
        }
    }
    attachments::validate(selected.as_ref(), cli.image.len())?;
    let images = cli
        .image
        .iter()
        .map(|path| attachments::read_image(path))
        .collect::<Result<Vec<_>>>()?;
    let mut first = cli.print.clone().unwrap_or_else(|| cli.prompt.join(" "));
    if !interactive && first.trim().is_empty() {
        if cli.print.is_none() && (!io::stdin().is_terminal() || images.is_empty()) {
            io::stdin().read_to_string(&mut first)?;
        }
        first = attachments::caption(&first, images.len()).to_owned();
        ensure!(
            !first.trim().is_empty(),
            "{}",
            if cli.print.is_some() {
                "empty prompt"
            } else {
                "missing prompt"
            }
        );
    }
    let settings = Settings {
        lsp_socket: cli.lsp_socket.take(),
        worker_worktrees: cli.worker_worktrees,
        workflow: cli.workflow,
        workspace: cli.workspace()?,
        access,
        workers: cli.workers,
        max_steps: cli.max_steps.unwrap_or(usize::MAX),
        max_requests: cli.max_requests,
        max_idle_steps: cli.max_idle_steps,
        search,
    };
    let startup = Startup {
        mode: cli.mode(),
        thinking: cli.thinking,
        first,
        images,
        journal,
        saved,
    };
    if interactive {
        return ui::run(config, list, selected, settings, startup, cli.suggest).await;
    }
    let Some(choice) = selected else {
        if !cli.json {
            show(&list);
        }
        bail!("no model advertised; start a server or check --base-url")
    };
    let options = print::Options {
        json: cli.json,
        verbose: cli.verbose,
        shell_logs: cli.shell_logs,
    };
    print::run(choice, settings, startup, options, outcomes).await
}

#[cfg(test)]
mod tests;
