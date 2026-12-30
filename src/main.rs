use anyhow::{Context, Result, bail, ensure};
use clap::{Parser, ValueEnum};
use rupi::{
    discovery::{Catalog, Config, preset},
    http::{Api, Effort, Endpoint},
    tools::Workspace,
    *,
};
use std::{
    env,
    io::{self, IsTerminal, Read},
    path::PathBuf,
    sync::Arc,
};
mod sessions;
mod ui;
#[derive(Parser)]
#[command(version,about="A small local-first coding agent",group=clap::ArgGroup::new("mode").args(["plan","goal","swarm","persistent"]))]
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
    /// Set default and maximum bash duration, in seconds (normally 120 and 600)
    #[arg(long, value_name="SECONDS",value_parser=clap::value_parser!(u64).range(1..=86400))]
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
    /// Review and automatically act on useful follow-ups
    #[arg(long)]
    persistent: bool,
    /// Enable Exa search. Prefer EXA_API_KEY or the private prompt
    #[arg(long, value_name="EXA_KEY",num_args=0..=1)]
    web: Option<Option<String>>,
    /// Maximum concurrently active workers
    #[arg(long, default_value_t = 8)]
    workers: usize,
    /// Model work steps per agent, per turn
    #[arg(long, default_value_t = 48)]
    max_steps: usize,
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
        } else if self.swarm {
            Mode::Swarm
        } else if self.persistent {
            Mode::Persistent
        } else {
            Mode::Chat
        }
    }
    fn workspace(&self) -> Result<Workspace> {
        let mut workspace = Workspace::new(env::current_dir()?)?;
        workspace.set_shell_sandbox(self.sandbox || self.sandbox_check);
        workspace.set_bash_timeout(self.bash_timeout)?;
        if self.repo_scope {
            workspace.repository_scope("repo")?;
        }
        workspace.allow_loopback(self.allow_loopback);
        for path in &self.add_dir {
            workspace.grant(path)?
        }
        for path in &self.read_dir {
            workspace.grant_read(path)?
        }
        for path in &self.toolchain {
            workspace.grant_toolchain(path)?
        }
        for file in &self.read_file {
            workspace.grant_read_file(file)?;
        }
        Ok(workspace)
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
#[derive(Default)]
struct Outcomes {
    failed: std::collections::BTreeSet<(String, String)>,
    calls: std::collections::HashMap<(String, String), Call>,
    unresolved: std::collections::BTreeMap<String, (String, Call)>,
    sequence: u64,
    blocked: bool,
    interrupted: bool,
    answer: Option<String>,
}
impl Outcomes {
    fn record(&mut self, who: &str, result: &ToolResult) -> (String, Vec<String>) {
        self.sequence += 1;
        let id = format!("check-{}", self.sequence);
        let mut resolves = vec![];
        if let Some(mut call) = self.calls.remove(&(who.to_owned(), result.id.clone())) {
            if call.name == "bash"
                && let Some(args) = call.args.as_object_mut()
            {
                args.remove("timeout");
            }
            if result.error {
                self.failed.insert((who.into(), id.clone()));
                self.unresolved.insert(id.clone(), (who.into(), call));
            } else {
                self.unresolved.retain(|prior, (owner, old)| {
                    let matched = owner == who && old.name == call.name && old.args == call.args;
                    if matched {
                        self.failed.remove(&(owner.clone(), prior.clone()));
                        resolves.push(prior.clone());
                    }
                    !matched
                });
            }
        }
        if !result.error && result.name == "finish_goal" && who == "lead" {
            self.blocked = result.content.starts_with("blocked:");
        }
        (id, resolves)
    }
    fn status(&self, error: bool, strict: bool) -> (&'static str, u8) {
        if self.interrupted {
            ("interrupted", 130)
        } else if error {
            ("failed", 1)
        } else if self.blocked {
            ("blocked", 2)
        } else if strict && !self.failed.is_empty() {
            ("failed", 1)
        } else {
            ("completed", 0)
        }
    }
}
type OutcomeLog = Arc<std::sync::Mutex<Outcomes>>;
struct Print {
    json: bool,
    outcomes: OutcomeLog,
    recorder: sessions::Recorder,
    root: PathBuf,
    verbose: bool,
    thinking: bool,
}

/// Time only inference, including any queueing at the endpoint. Keep a
/// single future alive so a progress tick can never replay a model request.
struct VerboseModel(Arc<dyn Model>);

#[async_trait::async_trait]
impl Model for VerboseModel {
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

impl Observer for Print {
    fn event(&self, who: &str, event: Event<'_>) {
        if let Event::Tool(call) = &event
            && self.json
        {
            self.outcomes
                .lock()
                .unwrap()
                .calls
                .insert((who.into(), call.id.clone()), (*call).clone());
        }
        if let Event::Result(r) = &event {
            let (check_id, resolves) = self.outcomes.lock().unwrap().record(who, r);
            if self.json {
                println!(
                    "{}",
                    serde_json::json!({"type":"tool_result","agent":who,"result":r,"check_id":check_id,"resolves":resolves})
                );
            }
        }
        if let Err(e) = self.recorder.observe(who, &event) {
            eprintln!("Session write failed: {e:#}")
        }
        match event {
            Event::Thinking(text) if self.thinking => eprint!("{}", clean(text)),
            Event::Usage { .. } if self.thinking => eprintln!(),
            _ if !self.verbose => (),
            Event::Preparing(p)
                if p.added == p.bytes || p.bytes / 8192 > (p.bytes - p.added) / 8192 =>
            {
                eprintln!(
                    "  · {} preparing {} · {} bytes",
                    clean(who),
                    clean(p.name),
                    p.bytes
                )
            }
            Event::Tool(c) => {
                eprintln!("  · {} {}", clean(who), clean(&ui::summary(c, &self.root)))
            }
            Event::Shell(shell) => {
                let who = clean(who);
                tokio::spawn(async move {
                    loop {
                        tokio::select! {
                            _ = shell.finished() => break,
                            _ = tokio::time::sleep(std::time::Duration::from_secs(10)) => {}
                        }
                        if !shell.active() {
                            break;
                        }
                        let recent = shell.recent();
                        let line = recent
                            .rsplit(['\r', '\n'])
                            .find(|s| !s.trim().is_empty())
                            .unwrap_or_default();
                        eprintln!(
                            "  · {who} bash {}s · {}s left  {}",
                            shell.elapsed().as_secs(),
                            shell.remaining().as_millis().div_ceil(1000),
                            clean(line).chars().take(120).collect::<String>()
                        );
                    }
                });
            }
            Event::Post(p) => eprintln!(
                "  · {} → {}  {}",
                clean(who),
                clean(p.to.as_deref().unwrap_or("*")),
                clean(&p.message)
            ),
            Event::Start(_) => eprintln!("  · {} started", clean(who)),
            Event::WorkerFailed(e) => eprintln!("  ! {} failed · {}", clean(who), clean(e)),
            Event::Done => eprintln!("  · {} idle", clean(who)),
            Event::Review => eprintln!("  · reviewing the result"),
            Event::Next(e) => eprintln!("  · {} next  {}", clean(who), clean(e)),
            Event::Error(e) => eprintln!("  · {} {}", clean(who), clean(e)),
            _ => (),
        }
    }
}
#[derive(Clone)]
struct Settings {
    workspace: Workspace,
    access: Access,
    workers: usize,
    max_steps: usize,
    search: Option<Arc<dyn search::Search>>,
}
impl Settings {
    fn agent(&self, model: Arc<dyn Model>, observer: Arc<dyn Observer>) -> Agent {
        let mut agent = Agent::new(model, self.workspace.clone());
        agent.access = self.access;
        agent.observer = observer;
        agent.workers = self.workers;
        agent.max_steps = self.max_steps;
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
            serde_json::json!({"type":"final","status":status,"answer":log.answer,"error":result.err().map(|e|format!("{e:#}")),"unresolved_tools":log.failed})
        );
    } else if let Err(e) = result {
        eprintln!("Error: {e:#}");
    }
    std::process::ExitCode::from(code)
}
async fn run(mut cli: Cli, outcomes: OutcomeLog) -> Result<()> {
    ensure!(
        cli.max_steps > 0 && cli.workers > 0,
        "worker and step limits must be positive"
    );
    if cli.sandbox_check {
        let ws = cli.workspace()?;
        println!(
            "Sandbox · {} · {} · bash {}s default / {}s max",
            std::env::consts::OS,
            ws.network_scope(),
            ws.bash_limits().0,
            ws.bash_limits().1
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
    let mut journal = if !cli.no_log
        && !cli.models
        && (interactive
            || cli.log
            || cli.session_dir.is_some()
            || resume.is_some()
            || cli.sessions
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
        for t in saved.turns {
            println!("› {}", clean(&t.prompt));
            if t.images > 0 {
                println!("[{} image(s) omitted]", t.images);
            }
            if t.answer.is_none() || cli.verbose {
                for action in t.actions {
                    println!("  · {}", clean(&action));
                }
            }
            println!(
                "{}\n",
                clean(t.answer.as_deref().unwrap_or("[interrupted]"))
            );
        }
        return Ok(());
    }
    let saved = resume
        .map(|id| journal.as_ref().context("session logs disabled")?.load(id))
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
        Some(Arc::new(search::Exa::new(key, "https://api.exa.ai")?) as Arc<dyn search::Search>)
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
    let mut images = vec![];
    if let Some(c) = &mut selected {
        if interactive || !cli.image.is_empty() || c.provider == "ollama" {
            c.check_vision().await;
        }
        if c.vision.is_none() && cli.vision {
            c.vision = Some(true)
        }
    }
    if !cli.image.is_empty() {
        ensure!(cli.image.len() <= 4, "at most four images");
        ensure!(
            selected.as_ref().is_some_and(|c| c.vision == Some(true)),
            "select a vision model; use --vision for unknown capabilities"
        );
        for path in &cli.image {
            images.push(ui::clipboard::read_image(path)?)
        }
    }
    let mut first = cli.print.clone().unwrap_or_else(|| cli.prompt.join(" "));
    if !interactive && !images.is_empty() && first.is_empty() && io::stdin().is_terminal() {
        first = "Describe the attached images.".into()
    }
    if !interactive && first.trim().is_empty() {
        ensure!(cli.print.is_none(), "empty prompt");
        io::stdin().read_to_string(&mut first)?;
        ensure!(!first.trim().is_empty(), "missing prompt")
    }
    let settings = Settings {
        workspace: cli.workspace()?,
        access,
        workers: cli.workers,
        max_steps: cli.max_steps,
        search,
    };
    if interactive {
        return ui::run(
            config,
            list,
            selected,
            settings,
            ui::Startup {
                mode: cli.mode(),
                thinking: cli.thinking,
                first,
                images,
                suggest: cli.suggest,
                journal,
                saved,
            },
        )
        .await;
    }
    let Some(choice) = selected else {
        if !cli.json {
            show(&list);
        }
        bail!("no model advertised; start a server or check --base-url")
    };
    let mut session = match saved {
        Some(saved) => journal.as_mut().unwrap().resume(saved),
        None => Session::default(),
    };
    if let Some(log) = &mut journal {
        log.begin(
            &(&choice).into(),
            &first,
            cli.mode(),
            images.len(),
            &session,
        )?;
    }
    session.jobs.retain_logs(cli.shell_logs);
    let mut agent = settings.agent(
        Arc::new(choice.endpoint.model(&choice.id)),
        Arc::new(Print {
            json: cli.json,
            outcomes: outcomes.clone(),
            recorder: journal
                .as_ref()
                .map(|log| log.recorder())
                .unwrap_or_default(),
            root: settings.workspace.root().to_path_buf(),
            verbose: cli.verbose,
            thinking: cli.thinking,
        }),
    );
    if cli.verbose {
        agent.model = Arc::new(VerboseModel(agent.model));
    }
    let result = tokio::select! {
        result=agent.run_with_images(&mut session,&first,images,cli.mode())=>result,
        _ = tokio::signal::ctrl_c()=>{outcomes.lock().unwrap().interrupted=true;bail!("cancelled")}
    };
    if cli.json {
        for (id, status, report) in session.jobs.outcomes() {
            if status != "completed" {
                outcomes
                    .lock()
                    .unwrap()
                    .failed
                    .insert(("background".into(), id.clone()));
            }
            println!(
                "{}",
                serde_json::json!({"type":"background_result","id":id,"status":status,"report":report})
            );
        }
    }
    let running = session.jobs.running();
    if running > 0 {
        eprintln!(
            "Stopping {running} unfinished background shell(s) as this one-shot session ends."
        );
    }
    if let Some(answer) = turn_answer(&result) {
        if let Some(log) = &mut journal {
            log.finish(&session, answer)?;
        }
        if cli.json {
            outcomes.lock().unwrap().answer = Some(answer.into());
        } else {
            println!("{}", clean(answer));
        }
    }
    result.map(|_| ())
}

#[test]
fn web_key_is_never_parsed_as_the_prompt() {
    let cli = Cli::try_parse_from([
        "rupi",
        "--base-url",
        "http://127.0.0.1:8080/v1",
        "--web",
        "test-exa-key",
    ])
    .unwrap();
    assert!(cli.prompt.is_empty());
    let cli = Cli::try_parse_from(["rupi", "--web", "--", "look up this topic"]).unwrap();
    assert_eq!(cli.prompt, ["look up this topic"]);
}

#[tokio::test(start_paused = true)]
async fn verbose_ticks_keep_one_request_and_forward_its_stream() -> Result<()> {
    use std::sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    };
    use tokio::time::{Duration, sleep};
    struct Slow(AtomicBool);
    #[async_trait::async_trait]
    impl Model for Slow {
        async fn complete(&self, r: Request<'_>) -> Result<Reply> {
            assert!(!self.0.swap(true, Ordering::Relaxed), "replayed request");
            (r.thinking)("thinking");
            sleep(Duration::from_secs(35)).await;
            (r.progress)(ToolProgress {
                name: "write",
                bytes: 24,
                added: 24,
            });
            sleep(Duration::from_secs(30)).await;
            (r.delta)("done");
            Ok(Reply {
                text: "done".into(),
                ..Default::default()
            })
        }
    }
    let events = Mutex::new(Vec::new());
    let reply = VerboseModel(Arc::new(Slow(AtomicBool::new(false))))
        .complete(Request {
            agent: "tests",
            system: "",
            messages: &[],
            tools: &[],
            options: Default::default(),
            thinking: &|s| events.lock().unwrap().push(s.to_owned()),
            progress: &|p| {
                events
                    .lock()
                    .unwrap()
                    .push(format!("{} {}", p.name, p.added))
            },
            delta: &|s| events.lock().unwrap().push(s.to_owned()),
        })
        .await?;
    assert_eq!(reply.text, "done");
    assert_eq!(
        events.into_inner().unwrap(),
        ["thinking", "write 24", "done"]
    );
    Ok(())
}

#[test]
fn interruption_wins_over_tool_failures() {
    let log = Outcomes {
        interrupted: true,
        ..Default::default()
    };
    assert_eq!(log.status(true, true), ("interrupted", 130));
}
