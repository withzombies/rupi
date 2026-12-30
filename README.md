# rupi

A single-binary Rust coding agent for local, concurrent inference. The main conversation stays in terminal scrollback. A six-line Ratatui prompt shows the active model, permissions, worker activity, task progress and aggregate output rate. Panels open temporarily over the conversation.

## Start

Build on macOS or Linux with current stable Rust. Shell commands require macOS Seatbelt via `/usr/bin/sandbox-exec` or Linux Bubblewrap at `/usr/bin/bwrap` with usable user namespaces. File tools work without a shell launcher.

```sh
cargo build --release --locked
./target/release/rupi --models
./target/release/rupi
# Optional installation
cargo install --path . --locked
```

Run in the project directory you want to grant. Start a tool-capable model server separately. No daemon, downloaded model, configuration file or account is needed by rupi itself.

```sh
rupi --provider ollama
rupi --provider superalloy --api anthropic
rupi --provider ds4 --base-url http://127.0.0.1:8001
rupi --provider mtplx --ask-key
rupi --provider openai --ask-key --models
rupi --provider anthropic --ask-key
```

### HTTP-only model discovery

Without arguments rupi concurrently requests `GET /v1/models` from loopback ports 8000 and 11434. Superalloy, MTPLX and DS4 share the 8000 preset, so the default label there is `local`. Ollama uses 11434, falls back to `/api/tags` and checks [running models](https://docs.ollama.com/api/ps) via `/api/ps`. Anthropic model lists support pagination.

The HTTP catalog is the sole source of model IDs. Discovery doesn't inspect model files, environment variables, processes, caches, project files or hardware. Loaded models sort first, then provider name and server order. The first model is selected unless you choose one with `-m provider/id`, an unambiguous ID or a displayed number. A model must be advertised even when named explicitly. Use a dedicated inference endpoint or explicitly choose a coding model if a server advertises embeddings too.

```sh
rupi --endpoint superalloy=http://127.0.0.1:8000 \
     --endpoint ds4=http://127.0.0.1:8001 \
     --endpoint ollama=http://127.0.0.1:11434 --models
```

Repeat those endpoint flags to use the same catalog in a session. Arbitrary names default to OpenAI Chat Completions. `--api anthropic` selects Messages. `--base-url` accepts a server root (adds `/v1`) or a versioned base URL. `--ask-key` prompts privately for one endpoint. For automation, `--key-stdin` reads the first line of stdin for one explicit endpoint. Keys are not saved. Use HTTPS on remote networks.

Streaming is on by default. Use `--no-stream` for servers without SSE support. Output defaults to 8192 tokens, capped by advertised output limits and half the reported context window. `--max-tokens` changes the requested ceiling. Very long sessions may reach the server context limit. Use `/clear` to start fresh.

## Terminal

| Key | Action |
| --- | --- |
| F1 or `/help` | Show commands and shortcuts |
| Up / Down | Recall earlier prompts and restore your draft |
| Ctrl-R | Search history as you type. Repeat to cycle, Enter restores for editing |
| Tab / Alt-Enter | Complete a path or command / insert a newline |
| Shift-Tab | Cycle ask → auto → yolo → plan |
| Ctrl-T | Show or hide provider-supplied thinking blocks |
| Alt-A / Alt-B / Alt-T | Browse agents, the swarm board or tasks |
| Alt-M | Select a model from the current catalog |
| Esc / Ctrl-C | Close a panel / cancel active inference and shells |
| Ctrl-D on an empty prompt | Exit |

Inside panels use arrows, Tab, Home, End and Page Up/Down. Slash equivalents include `/agents`, `/board`, `/todo`, `/history`, `/thinking on`, `/models` (refresh), `/model 2`, `/clear` and `/quit`. Switching models clears the conversation. Prompt history, task state and conversations live in memory for this process. Terminal scrollback remains under terminal control.

The rate sums output tokens across the lead, reviewers and workers over elapsed turn time, including waits. A tilde marks an estimate of one token per four bytes while streaming or when usage is missing. Thinking controls display only. It cannot enable reasoning in a model or erase already printed lines.

### Work modes

A bare slash mode persists for subsequent prompts. With a task it applies once. Return with `/chat`.

```text
/plan Trace how a request gets retried and propose a change.
/goal Fix the retry bug and verify the regression test.
/swarm Split the parser, tests and docs among three workers. Coordinate interfaces.
/persistent Improve the error messages and keep checking for concrete gaps.
```

- **Plan** removes Bash, write and edit from the lead and workers. Runtime checks reject unexpected calls too.
- **Goal** continues until the model calls `finish_goal` with a summary, evidence and `complete` or `blocked`. Evidence is model-reported.
- **Persistent** adds a separate review after each ordinary answer. That review can recommend one next action or stop. The lead automatically acts within the original scope and permissions. Repeated identical advice stops the loop. A malformed review fails closed. Reviews are additional model calls.
- **Swarm** asks the lead to delegate a batch to named workers. Each has a separate transcript, shares the workspace, and can broadcast or address a peer. New posts arrive between steps. `board` can wait up to 30 seconds. The lead sees all posts and resumes after the batch joins. The board is per run. The browser shows the latest turn's agent activity. No nested worker spawning.
- **Tasks** use `update_plan` with ordered steps and at most one in progress. **Questions** use `ask_user` with optional choices or a typed answer. Multiple questions queue. Questions and approvals are separate.

The lead can also delegate in ordinary chat. `--workers` defaults to 8 per batch. `--max-steps` defaults to 48 model steps per agent per turn. Workers and reviews share the selected endpoint. Cancelling leaves completed edits on disk.

### Permissions and sandbox

| Command | Behavior |
| --- | --- |
| `/read` | File inspection only. Default for print mode |
| `/ask` | Ask before each file change or shell command. Interactive default |
| `/auto` | Automatically allow file edits. Bash unavailable |
| `/yolo` | Also automatically allow sandboxed Bash |

Use `--access read|ask|auto|yolo` at startup. `write` and `all` are also accepted for auto and yolo. Plan overrides write access. Workers inherit the same policy. An interactive approval shows the arguments and defaults to deny.

The current directory is the initial grant. `/sandbox` shows grants, `/sandbox add PATH` grants another directory, and `/sandbox reset` revokes the extra grants for subsequent commands. Startup accepts repeated `--add-dir PATH`. Address extra roots by absolute path. Only the user can change grants. YOLO keeps the sandbox active.

- File tools use directory handles from `cap-std`, reject parent traversal and perform atomic replacement with `cap-tempfile`. The first worker attempting to edit a path reserves it within that batch. Shell commands do not participate in this reservation.
- Bash runs with a cleared environment, fixed PATH, private temporary HOME and TMPDIR, no shell startup files, and a default 120-second timeout. The launcher denies network access and allows writes within grants and scratch space. System runtimes and utilities are readable. On macOS, metadata is visible outside the grants. The [macOS launcher](https://manp.gs/mac/1/sandbox-exec) is deprecated. On Linux the launcher uses [Bubblewrap](https://github.com/containers/bubblewrap). Launcher errors never fall back to an unrestricted shell.
- The sandbox limits filesystem access and shell execution. It is not a VM. A grant includes sensitive files and repository metadata inside it. Commands can delete or change granted data. Tools needing personal caches, credentials, compilers outside the system paths or network downloads may fail. Use a dedicated project directory.
- Model HTTP traffic and optional web searches run in the host application. Only use trusted endpoints. `--web` prompts for an [Exa Search](https://exa.ai/docs/reference/search) key and exposes `web_search` to the lead and workers, including in plan mode. Queries go to Exa and may incur charges. Search is off by default.

### One-shot use

```sh
rupi -p 'Summarize this repository'
rupi --plan -p 'Find missing coverage'
rupi --goal --access auto -p 'Update the README and verify the examples by inspection'
rupi --swarm --workers 4 --access yolo -v -p 'Implement and test the new parser'
rupi --persistent --access auto -p 'Review and improve the migration guide'
```

`-p` prints the final answer on stdout. Piped input also runs once. `-v` reports tool activity on stderr. `--thinking` enables provider thinking display on startup. No interactive question tool is advertised in print mode.

## Embed the library

For a non-coding agent, opt out of the CLI and filesystem harness.

```toml
[dependencies]
rupi = { path = "../rupi", default-features = false }
```

[examples/research.rs](examples/research.rs) registers one async search tool against an in-memory corpus, owns its stopping condition and dispatches independent lookups concurrently. No implicit tools, workspace or coding instructions are injected.

```sh
cargo run --no-default-features --example research -- 'What needs replication?'
```

- `sdk::Driver` holds the transcript. Call `user`, then `step` for one inference. Inspect the returned calls before execution. Dispatch through `ToolSet`, provide application-specific denials or run custom handlers. Pass results to `results` in call order. Custom tools run with the authority of your application.
- `Model`, `Request`, `Reply`, `Message`, `Tool` and `Observer` are usable directly. `http::Endpoint` supports streaming and JSON responses for both dialects. `discovery::Config` is an in-memory map of endpoints.
- Enable `features = ["coding"]` to use `Agent`, `Workspace`, subagents and the opinionated loops without terminal dependencies. See [examples/plan.rs](examples/plan.rs). The default `cli` feature adds the terminal.

The coding harness uses Pi-style `read`, `bash`, `edit`, `write`, `grep`, `find` and `ls` parameters. It advertises `edit({path, edits: [{oldText, newText}]})` and accepts the older single replacement form too. Replacements must be unique and disjoint in the original file. Tool outputs are text, capped at 50 KiB. Input files are limited to 32 MiB. This is a text-only tool surface, with additional coordination tools enabled by mode.

## Verify

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked --all-targets
cargo test --locked --no-default-features --all-targets
cargo test --locked --no-default-features --features coding --all-targets
```

Tests use scripted models, local HTTP fixtures and temporary workspaces. No provider credentials are required.
