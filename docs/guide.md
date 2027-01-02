# Rupi user guide

[Project overview](../README.md) · [Models](#connect-a-model) · [Terminal](#terminal-and-rex) · [Sessions and scripts](#resume-or-script-it) · [Rust library](#embed-rupi) · [Testing](#testing)

## Getting started

Build with stable Rust on macOS or Linux. For the optional Bash sandbox, macOS needs `/usr/bin/sandbox-exec`. Linux needs `/usr/bin/bwrap` and working user namespaces. File tools work independently of the shell launcher.

```sh
cargo install --path . --locked
cd /path/to/project
rupi --models
rupi --provider superalloy
```

Start a tool-capable inference server separately. File tools start in the project directory. **Bash runs on your host by default** with your files, environment and network access. Use `rupi --sandbox` to isolate commands. The interactive default asks before the agent changes files or runs Bash. You can also build locally with `cargo build --locked` and run `target/debug/rupi`.

### Project instructions

Place `AGENTS.md` in the directory where you start Rupi. Use it for project conventions, build commands and checks. At the start of each turn Rupi reads up to 16 KiB of `AGENTS.md` and 2 KiB of `README.md`. The README provides background. The current request and permissions take precedence.

The lead, workers and optional reviewer share that snapshot. Edits take effect next turn. Rupi puts the snapshot at the start of the first user message sent to the model. Later prompts and worker assignments can reuse that prefix. The conversation retains your original messages. When logging is enabled, the separate [request recording](#replaying-model-requests) includes the snapshot. Rupi skips linked instruction files. When a file tool enters a subdirectory, Rupi looks for nearer `AGENTS.md` files within the project. Each assignment can load up to 16 files and 16 KiB total this way. A change under newly discovered guidance waits for the next model step. The agent needs to request the change again.

Use `/skills` to list local `.agents/skills/NAME/SKILL.md` files. `/skill NAME TASK` includes one text skill for one turn, with a 16 KiB limit. These files cannot grant permissions.

For opt-in symbol navigation, `--lsp-socket PATH` connects the lead's `references` tool to a trusted language server listening on a Unix socket. Each lookup opens a fresh LSP session and sends a project document of up to 1 MiB. Locations use one-based lines and UTF-16 columns. Rupi refuses server edit requests, reports up to 200 project locations and stops after ten seconds.

From a subdirectory use `/scope` to preview applicable instruction files and the Git boundary. `/scope repo` opts into ancestor `AGENTS.md` files from the closest repository root down to the launch directory, and gives the model repository-wide Git status and diff. `/scope local` restores local scope. You can also start with `--repo-scope`. Parent directories do not become writable file-tool roots. Host Bash retains its usual OS access.

Use `/context` to see the last turn’s file paths, included byte counts, omitted Markdown headings and a preview of the next turn. `/context full` increases both per-file limits to 256 KiB for this conversation. `/context default` restores the excerpts. The heading scan covers the first 256 KiB of each file. Run Rupi from the directory whose instructions you want to use.

### Try a task

```text
/plan Trace the failing test and suggest a fix.
/goal Fix the failure and prove it with a regression test.
/swarm Implement the event backend and test it against the existing server.
/persistent Improve the CLI. Keep finding usability gaps, add regression tests and verify the fixes.
```

Add a task after a mode for a single turn. Enter a bare mode to select it for future prompts. `/persistent` toggles continuous work and combines with `/swarm`. `/chat` returns to ordinary conversation. Startup flags include `--plan`, `--goal`, `--swarm`, `--persistent` and `--reviewed`.

Use `rupi --workflow` for a swarm that can queue a test writer until an interface changes, or an integration check until its authors return. Add `--persistent` for continued work. The lead chooses dependencies. Workers still have the board. [Scheduling and limits](swarms.md#schedule-dependent-work)

| Mode | What happens |
| --- | --- |
| Chat | The lead can launch independent workers and keep working. Each worker reports directly to the lead as it finishes. |
| Plan | The lead and every worker can inspect files. Execution and edits are disabled. |
| Goal | The lead continues until it reports completion or a blocker with evidence. Check that evidence before relying on it. |
| Persistent | The lead keeps improving the project in one conversation until stopped, limited or blocked. |
| Reviewed | A separate reviewer can suggest one follow-up after each answer. The lead carries it out. Repeated advice ends the loop. |
| Swarm | Named workers and the lead coordinate through a shared message board. The lead integrates and checks the results. |

Use `/plan` or `--plan` to turn a request into ordered tasks. For a broad change, Rupi looks for what already works and what is missing for each requested outcome. It should split large steps into independently testable changes, name the files or symbols each touches, and explain which tasks can run in parallel. Where one task depends on another, the plan should say what passes between them. For a blocked feature, look for the decision needed, the work that can proceed now and how to verify the feature once delivered.

When a step and a model request remain, the lead checks its draft once against your request and the evidence it collected. This extra call has no tools. Only the resulting proposal is offered for approval. If the check fails, you get the draft marked **unreviewed**. At the step or request limit, Rupi returns the available plan without an extra call. The local request log can still contain the draft. `/review` remains a read-only diff review.

When **Plan ready** appears beneath the answer, press **Enter** to implement in **Chat**. To use workers, press **→** once for **Swarm** or twice for **Persistent Swarm**, then press **Enter**. **←** cycles back. The lead gets the complete approved plan. [Persistent Swarm](#keep-improving-a-project) can keep working after implementation. Press **Esc** or use `/stop` to cancel a running swarm.

The selection applies to this implementation only. To change the plan, type feedback and press **Enter**. Rupi revises it in read-only Plan mode and offers the new proposal with Chat selected. **Esc** dismisses the prompt without starting a turn.

Type **`/draft`** to leave the decision open and write something else, and **`/decide`** to return to it. **Ctrl-G** switches either way, including while a draft is open. If you were already typing, your draft keeps focus. A turn you queued with Tab runs first and supersedes the earlier offer. Diff reviews and progress checklists never trigger implementation.

Resume a saved interactive proposal with **`rupi -c`** or **`/resume`**. The composer stays active. **Plan ready · /decide** lets you reopen the decision without starting work. This shortcut requires a proposal saved by a version that records proposal status, so older sessions open as regular conversations.

Implementation keeps your tool permissions. Ask confirms each edit and command, Auto allows edits only, and Yolo allows both. If you chose Read, type `/ask` in the plan prompt, then approve. Print mode stays noninteractive.

At a repository root with a local `.git` directory, even read-only and plan agents can use `git_status` and `git_diff`. The latter compares tracked files against the index, or the index against HEAD with `staged: true`. A worker can pass a literal repository-relative `path` to `git_diff` to inspect its file before the output limit applies. Omitting `path` shows changes across the repository. Both tools use libgit2, skip submodules and cap the returned text at 50 KiB. These readers also work in a Rupi-managed worktree and under explicit repository scope.

Rupi instructs agents to stage or commit only when asked for the current task or under an explicit standing instruction. A one-off request from a completed task does not carry forward. When the index already contains staged work at the start of a turn, Rupi tells the agent how many paths were staged. The agent is instructed to preserve prior edits, commit only the requested changes and report the scope. This is guidance for the model. Bash still runs the Git commands it submits, subject to the selected permissions.

The lead can use `update_plan` in any mode to keep a progress checklist. Open it with **Alt-T** or `/todo`. Updating the checklist leaves the mode and permissions unchanged.

For a goal with several deliverables, Rupi asks the lead to put a short checklist in the same batch as its first useful action. Each requested outcome gets its own item and an observable acceptance check. For example, if you ask for import and export, the checklist should cover both loading a valid file and saving one that another client can open. Blocked items stay visible while independent work continues. Simple goals can go straight to work. This guidance adds no separate planning request or approval step.

Goal and persistent checklists belong to their objective. A same-mode `continue` or `/objective resume` restores its list, even after a separate chat. Starting another objective, revising it or clearing it retires its old list.

In Goal mode, `finish_goal` with `complete` requires a successful check or a file change by the lead or a worker **during this turn**. A read can verify that the requested result already exists. A plan, an unsupported worker report or an identical rewrite alone is insufficient. For questions solved entirely from the conversation, the model can use `answered` without inspecting the project. Rupi labels those answers and records them as completed goals.

A goal with open items gets a chance to verify them and update the list. Goal mode also checks for running background shells, background failures during the goal and failed foreground commands in this turn. A successful retry by the same agent clears a foreground failure. A different successful command leaves it unresolved unless it explicitly identifies the check it replaces. A background failure clears when the same command later succeeds, or when a successful foreground check names it. A background shell you stop yourself does not count as a failure. If the last step still claims completion with any of these checks outstanding, Rupi reports a blocker and exits 2 in print mode. Inspect the actual evidence. Rupi can check that a tool succeeded, but only you can judge whether the check covered everything you requested.

### Keep improving a project

Enter `/persistent`, then send a task with **Enter**. Selecting the mode by itself leaves Rupi idle. To start immediately, use `/persistent TASK` or `/persistent-swarm TASK`. From a persistent session, `/swarm TASK` uses both. For a bounded run from the command line, try the following.

```sh
rupi --persistent --swarm --max-steps 80 "Improve the test diagnostics. Verify each fix."
```

**Persistent leads have no default step limit.** They can keep using your model and incurring costs after the initial task succeeds. Use **Esc** or `/stop` to cancel, or set `--max-steps N` before launching. Use `/goal` for a task that should end when verified. Workers and other leads default to 48 steps each.

After the original task, Rupi asks the lead to propose and carry out one useful improvement at a time. The lead should name it in the checklist before starting, explain why it helps and verify the result. With `--web`, it can research design choices and edge cases. Your scope and permissions still apply. Inspect the work in Activity and steer with **Enter**.

**Checking blockers** means the lead has asked to stop. When the team has found project material or has a checklist, Rupi can return a **Next** suggestion to the lead. For example, if a Linux build needs a different machine, the lead can leave that check pending and add a local regression test for the same behavior.

Rupi tries up to three directions across stop requests, covering missing tests, user workflows and reliability. A fresh file edit or write by the lead or a worker renews the search. Repeating the same recent write or updating the plan alone does not. If the lead still reports that all useful work is blocked, it must explain the evidence and alternatives. A blocked run can end with open checklist items.

For a stopping condition, use a direct instruction such as `stop after verification`, `stop at 3 PM` or a separate `Limit: 1 full build` clause. The model must quote the condition in `finish_persistent`. A limit still applies after `continue` and after you approve a revised plan. If workers are active, Rupi warns the lead once before stopping them. Rupi checks the wording to reject negated instructions, quoted examples and unrelated numbers. This check uses a limited set of phrases and cannot independently verify every natural-language condition. For a hard inference cap use `--max-requests`.

There's no minimum runtime. A run can continue overnight while useful work remains or finish much earlier if the project is missing, the remaining work is blocked or a limit is reached. Rupi leaves room for the final report when a step limit is close.

In **persistent swarm**, a worker can take another assignment on the same board. When everyone is idle, the lead plans the next round after a progress report or four solo work steps. If only the lead can proceed, it gives a reason and rechecks after a few steps. [How the swarm stays active](swarms.md#how-persistent-swarms-stay-active)

For monitoring, specify what to check, how often and when to stop. The lead can rest for up to 12 hours at a time without making model requests. If the model server fails or restarts, persistent agents keep their conversation and retry after 2 seconds, then at growing intervals of up to a minute. Each retry counts toward `--max-requests` and `--max-idle-steps`. Rejected requests, such as a bad key, still end the run. New input, a question response, a worker report, a board post or a background job result can wake it early. The terminal shows the countdown and the planned check. Rupi must stay open.

When offering choices, a model must mark one **recommended**. Persistent mode requires choices for every question. The lead can ask in the background and continue independent work. A question gets **60 seconds** at the front of the queue. Press **Enter** to send a choice or typed answer, **Esc** to dismiss, or **Ctrl-G** to switch between the question and composer. `/draft` and `/decide` do the same. The clock keeps running while you type. On expiry, Rupi uses the original recommendation, marks the decision automatic and leaves unsent answers out of the model conversation. Other modes wait for you and allow open-ended questions. A timer can never grant a tool permission.

An explicit `--max-steps` applies per agent, per turn. Plan, goal, swarm, reviewed and persistent modes reserve a final step for reporting. A persistent lead that keeps hitting the output limit rests for 2 to 60 seconds, then tries again from a shortened context. If the first cutoff was all reasoning and the conversation is over about 64k tokens, the context is shortened right away, without the rest. Your full transcript is kept. These attempts count toward `--max-steps`, `--max-requests` and `--max-idle-steps`. If a model request fails for another reason in persistent mode, Rupi keeps the completed tool history and shows a partial summary with changed paths, the latest Bash result and open tasks when available.

Use `--max-requests N` to cap inference attempts across the lead, workers and reviewer in one turn. Each retry consumes another slot, including after a capacity error, an unsupported request option, context overflow or a manual restart. The budget is checked before starting the next attempt. `--max-idle-steps N` stops a persistent lead after consecutive steps without progress. These controls are optional.

`/objective` shows the last goal or persistent task. `/objective pause` cancels its current turn and leaves completed edits in place. Use `/objective revise TASK` to change the text, `/objective resume` to start another turn in its original mode, or `/objective clear` to forget the objective. Restoring a conversation never starts it automatically. Reattach any images needed for the new turn.

### Ask for a separate review

The previous review loop is available as `/reviewed TASK` or `--reviewed`. A separate reviewer sees the request, answers, tool calls, results and permissions. Reasoning blocks stay with the lead. Rupi retries an incomplete review once without replaying earlier work.

If review still fails, the lead's answer is marked **unreviewed**. The CLI prints the answer and exits with an error. With logging enabled, `-c` can pick up from the finished work. For example, run `rupi --provider superalloy -c --reviewed -p "Review the previous answer and address any remaining gaps."`

If a reviewed turn runs out of room for another action and report, Rupi saves the next recommendation with the answer.

### Inspect and review changes

Use `/restore` for a list of paths changed through file tools, including changes made before cancellation. Preview with `/restore PATH` and confirm with `/restore --apply PATH`. Restoring a newly created file removes it. Rupi checks that current contents match its last output and reports a conflict otherwise. Each invocation restores one saved change. The live history keeps up to 128 changes and 16 MiB of combined file contents. It excludes shell edits and resets on fork, restart or a new session.

An agent replacing an existing file with `write` needs a complete read of the current version or a user-approved replacement preview. A stale observation requires another read. A targeted `edit` can still replace an exact unique match. File tools serialize changes within a workspace. External editors and shell commands can still race a filesystem operation.

While the lead or a worker streams an `edit` or `write`, watch the latest four lines above the prompt. Retrying or stopping the request clears the draft. When the tool call arrives, the terminal keeps a preview of the proposed code in scrollback. Edits show green `+` additions, red `−` deletions and nearby context. Writes show the numbered file content. Long previews keep the first and last 12 lines. Use **Ctrl-O**, then **1** for a longer excerpt or `/changes` after the turn to see what changed on disk.

After an agent's foreground Bash command, Rupi shows up to six changed paths in the terminal and saves the recap with the action, even if the command failed. Use `--verbose` in print mode or with `--show-session` to see these recaps. Rupi compares file metadata before and after the command. Concurrent edits and timestamp-only changes can appear. Ignored files, symlinks, changes outside the workspace and paths missed by a partial scan are excluded. Background jobs and commands you enter with `!` or `!!` have no recap of their own.

Use `/changes` after a completed, non-plan interactive turn. The diff compares workspace text before and after the turn, including untracked files and shell edits. Concurrent changes can be included. A stopped turn has no final snapshot. Results are in memory and capped at 50,000 bytes. Snapshots skip ignored files, symlinks and Git metadata, and cover up to 10,000 files, 1 MiB each and 24 MiB of text overall. The second snapshot reads files with an existing baseline first. Large diffs and shell recaps show counts and prioritize existing edits over bulk additions. Directory counts describe where files appeared. They do not identify the author.

`/review` sends the captured diff to the selected model in read-only plan mode. Add a focus such as `/review check for blocking I/O`. Inspect the diff before sharing it, especially when another program is editing files. The review leaves the captured diff available.

### Drive the swarm

Press **Ctrl-O** for Activity. Choose **1** for Agents, **2** for Jobs or **3** for the Board. Press **Ctrl-O** again to return to your draft. **Alt-A** and **Alt-B** still open Agents and Board directly. Use **Alt-T** for tasks and `/help` for help. Use `/post @tests Cover the empty case` to steer a worker or `/post Keep the public API stable` to reach the team. The lead sees every post. Workers receive broadcasts and messages addressed to them between model steps. An idle worker reads its messages if reassigned during the same turn.

Split work by independent deliverable and give each file one owner. Workers share the lead’s permissions. The default limit is eight workers. On Superalloy, Rupi uses the concurrency advertised for NemoChonk or Qwen4-35B-A3B to set the limit automatically. With 32 streams, the lead can start up to 31 workers. Use `--models` to see the discovered limit or `--workers N` to override it. [How workers, limits and the board interact](swarms.md)

### Set permissions, even mid-run

`/access` shows the current mode, workspace grants and Bash policy. In Ask mode with `--sandbox`, `/allow-check cargo test` approves that exact foreground command for the lead in this live conversation. The project can change what a build or test command executes. A different command, background launch, worker request or explicit timeout still needs approval. Revoke with `/allow-check clear`. Restarting, forking or changing the sandbox clears this grant.

| Command | Permission |
| --- | --- |
| `/read` | Inspect files. Default for one-shot requests. |
| `/ask` | Review a diff or shell command and its deadline. Default in the terminal. |
| `/auto` | Allow file changes automatically. Bash is unavailable. |
| `/yolo` | Also allow Bash without asking for approval. |

These changes reach active workers and pending approvals. For example, switching to `/auto` approves queued edits and denies queued shell commands. It leaves a swarm, goal or persistent run in its current mode. An active plan stays read-only and ignores permission changes. Once idle, choosing a permission takes you out of sticky plan mode.

Use `--access read|ask|auto|yolo` at startup. The footer and command approvals show whether Bash runs on the host or in the sandbox. Use `/sandbox on` or `/sandbox off` between turns. `/sandbox` shows the current grants. [Grant dependencies, run local servers and diagnose compiler issues](sandbox.md)

**Bash has no default timeout.** A long build or test suite can finish without a timer. A stalled command can also wait indefinitely. After 1 minute, any agent's command moves to the [background](#background-shells) with the same deadline, so the agent can read messages, inspect it and continue. The agent can request a deadline for a command. Use `--bash-timeout 600` or `/timeout 600` to set a ten-minute default and ceiling for future commands. `/timeout default` removes that setting.

The footer shows the latest output and any active deadline. `/timeout` lists foreground commands. `/timeout lead 300` gives the lead's current command five minutes from now. `/timeout final-review off` removes a running worker’s deadline. `/kill tests` stops only that worker's command. The agent receives partial output and can continue. `/stop` cancels the whole turn and leaves completed edits on disk.

**Waiting for a reply?** Use `/usage` during or after a turn to see output tokens, context usage, active requests and the last 12 completed requests. **Wait** runs from the start of a request to the first text, thinking or tool argument bytes. It includes local scheduling and network time. **Stream** measures the rest of the request through completion. These timings describe what Rupi observed, and reset at the next turn. A `~` marks an estimate.

The status line and `/usage` show combined output from the lead and workers in tokens per second. **turn** averages over the whole turn, including tool calls and waits. **1m** covers the last 60 seconds or the elapsed time so far on shorter turns. Rupi estimates live output from streamed bytes and uses the provider’s token total when available. If a request spans the cutoff, it estimates the share inside the minute from the bytes received each second. Both rates freeze when the turn ends. On small screens, use `/usage` for the full figures.

**A model stuck thinking?** Use `/retry` for a single outstanding model request or `/retry tests` to restart just that worker's current request. Use `lead` or `review` for the coordinator or optional reviewer. Rupi discards the unfinished reply and uses the latest token and effort settings. Completed tool calls stay in the conversation and other agents continue. The provider may still bill for the discarded response.

## Connect a model

Model IDs and capabilities come from **HTTP responses only**. Rupi doesn't inspect model files, environment variables, hardware, caches or running processes to discover models. With no endpoint flags, it queries the three local ports below concurrently.

| Preset | Default API base | Discovery |
| --- | --- | --- |
| `superalloy` | `http://127.0.0.1:8080/v1` | `/v1/models` |
| `local`, `ds4`, `mtplx` | `http://127.0.0.1:8000/v1` | `/v1/models` |
| `ollama` | `http://127.0.0.1:11434/v1` | `/v1/models` or `/api/tags`, plus `/api/ps` and `/api/show` for metadata. Until Ollama loads a model, its size is marked `max`. Rupi reads the real window after the first reply. |
| `openai`, `anthropic` | Provider HTTPS endpoint | Authenticated model list |

```sh
rupi --base-url http://127.0.0.1:8080/v1
rupi --provider ollama --models
rupi --provider anthropic --ask-key
rupi --api anthropic --base-url http://127.0.0.1:8000
rupi --endpoint superalloy=http://127.0.0.1:8080 --endpoint ds4=http://127.0.0.1:8001
```

Use a root URL or an API base. OpenAI Chat Completions is the default for custom servers. `--api anthropic` selects Messages. Streaming is on by default, with `--no-stream` for JSON-only servers. For one explicit endpoint, use `--ask-key` or pipe the key as the first line with `--key-stdin`. Use HTTPS off your machine.

Models reported as loaded sort first. Select an advertised model with `-m provider/id`, an unambiguous ID or a list number. `/models` refreshes the catalog and `/model` opens the picker. If discovery fails, the current model stays selected. Press **r** in the picker to retry. Switching models keeps the conversation and journal. **The next request shares the existing history with the selected provider.** Use `/new` first for a fresh start. Resume uses the last model you sent a prompt to.

- `/limits` shows the reported context, output cap, request budget and any advertised concurrency limit. Missing values stay unknown.
- `/tokens 16384` or `--max-tokens 16384` sets the requested output ceiling. Rupi caps it at the advertised output limit and half the reported context. Long conversations can still fill the window.
- The usual request budget is 8,192 tokens. Superalloy’s Qwen4-35B-A3B profile uses 32,768 tokens. In automatic mode, Rupi sends `enable_thinking=false` when the swarm lead must call `subagent` to launch workers. Other requests use the server’s reasoning settings. An explicit effort choice overrides this behavior, including `--effort default` for the server setting or `--effort none` to disable thinking.
- Superalloy's NemoChonk profile defaults to 32,768 tokens with low reasoning effort for coding. It requests direct responses (`none`) for plan mode and short, forced calls to a single named tool. A malformed planning call gets a retry with low effort. The profile also tries a direct retry after a reasoning-only response, an output cutoff or an incomplete review. Incomplete calls never run.
- `/effort low` or `/effort none` pins a choice for every request. `/effort default` leaves the choice to the server. `/effort auto` restores Rupi's automatic profile. At startup, use `--effort` to override the profile or omit it for automatic behavior. `/thinking` changes only what you see.

You can use `/limits`, `/tokens` and `/effort` while the team works, including at an approval prompt. Changes apply to new requests from the lead, workers and reviewer. Requests already queued or generating finish with their original settings.

### Managing a long conversation

When available, the meter reports the last lead request's provider input count and uses it to scale the next estimate. Switching models clears the calibration. The estimate includes reasoning on routes that send it. Use `/compact auto` to compact locally after a successful turn at 80% of the known input budget. `/compact off` disables automatic compaction and `/compact undo` restores the full transcript.

The opening inspection in a swarm shares 32 KiB of result text across its calls. Other batches share 96 KiB. The lead can retrieve omitted inspection text once workers launch. Workers need file paths because they cannot open the lead’s private pages. When a result exceeds its share, Rupi keeps the beginning and end with a `result_page` ID. Retrieve 8 KiB at a time by UTF-8 byte offset or literal search. The last 32 excerpted tool pages stay in memory for this assignment, including under `--no-log`. The original per-tool limits still apply. For a targeted file read, supply `path` with a one-based line `offset` and a line `limit`. For exact bytes, supply `path` and a zero-based `byte_offset` at a UTF-8 boundary. Omit both line parameters in that case. Up to four independent consecutive lead reads run together while workers are idle. Results remain in call order and no read runs ahead of another kind of tool.

Rupi estimates text input from the main agent’s messages, instructions and tools at roughly four bytes per token. The footer shows usage against the advertised input budget after reserving output in a shared window. At 80% it suggests `/compact`. The estimate excludes image tokens and can differ from the provider’s tokenizer. Use `/context` for details.

`/usage` shows how much of the history comes from tool results, measured as compact JSON. This is a local estimate of context size. The provider's request format and token count can differ. When tool results take up at least half the history and 64 KiB or more, resume suggests `/compact`. You choose whether to run it.

If a provider rejects an oversized request, Rupi retries with shorter local context. It keeps the task, project instructions and excerpts of recent corrections, decisions, failures, worker reports and results. It can do this again in the same turn after new work fills the window, but never twice for the same request. The full history stays in the session and tools already dispatched do not run again. If the retry still exceeds the window, try shorter instructions or a larger model window.

Between turns, `/compact` replaces the live transcript with local excerpts of requests, answers, worker reports and tool results. It budgets for automatic follow-ups separately so they cannot crowd out user requests. Repeated compactions draw on the full conversation. Until the next completed reply, Rupi keeps the latest interrupted prompt, delivered corrections and action recap intact. Excerpts can omit details and images. It costs no model call and leaves waiting prompts alone. `/compact undo` restores the original history plus later turns. The journal retains the full text, so restarting loads the unabridged conversation.

### Web search

Run `rupi --provider superalloy --web` to advertise `web_search` to the lead and workers, including in plan mode. When enabled, Rupi uses an exported `EXA_API_KEY` if present or prompts privately for a key. Queries go to [Exa](https://exa.ai/docs/reference/search) and may incur charges. Shell network policy is independent.

Add `--web-pages` alongside `--web` to verify an excerpt via [Exa Contents](https://exa.ai/docs/reference/get-contents). `web_page` accepts HTTPS URLs from the last 64 search hits. The server response is capped at 1 MiB and the result at 32 KiB. Retrieved content is untrusted and the extra request may incur charges.

The `web` badge means search is available. The model decides when to use it. Rupi encourages comparing open-source implementations and checking official docs or standards to refine designs and tests. It suggests skipping searches for routine local edits unless you ask. To request research explicitly, try `/plan Use web_search to compare how nginx handles idle connections with the HTTP/1.1 specification. Cite the sources and propose regression tests.`

Use `--web -p 'your question'` or `--web -- 'your question'`. The optional argument immediately following `--web` is treated as a key. Prefer the environment or private prompt to keep secrets out of shell history.

## Terminal and Rex

While Rupi works, type in the main editor and choose when the lead should act.

- **Enter** steers the current turn. The lead gets the text at its next model step. Pending steering skips unstarted lead writes, edits and Bash calls from the old reply, including calls awaiting approval. Running commands and active workers continue. A lead command moves to the background after 1 minute, so the lead can then read your message. Use `/kill` or `/stop` when needed. If the lead is already on its final step, your draft stays editable.
- **Tab** queues a separate turn, including any attached images. Queued turns run in order after the current answer and its workers finish. They normally use the mode selected for regular prompts. After a one-off `/swarm TASK` in chat, for example, a queued follow-up runs in chat.
- **Alt-Up** retracts the newest queued turn into an empty editor. **Esc** in the main editor stops the run and pauses the queue. Failed runs also pause it. **Alt-Down** resumes. Undelivered Enter corrections return to the front of the paused queue with staged commands intact. Corrections to a plan stay read-only. Other corrections become chat turns. Delivery means the correction has entered the next model step. A newer draft stays in the editor.

If you recall a slash command into the main editor during a run, **Tab** queues its full text as a message. The footer shows which mode will run. For example, queuing a recalled `/persistent TASK` in Chat sends those words in Chat. To start a new mode, type `/` in an empty editor to open the live command line. Type the mode and task, then press **Enter** once Rupi is idle. Rupi keeps that draft through queued turns and never starts it automatically.

Use `/queue` to inspect prompts, modes and positions, `/queue pause` to hold them, and `/queue resume` to continue. `/queue edit 2 revised prompt` changes just the second waiting turn’s text. `/queue remove 2` drops that turn and its attachments. By default waiting turns stay in memory. Use `/quit discard` to drop them on exit.

`/queue save on` opts this session into recovery of text-only waiting prompts. They are recorded in the plaintext journal. On resume, inspect them with `/queue`, then explicitly use `/queue resume` or Alt-Down. Restored text never goes through shell or slash-command dispatch. Prompts with staged command results or images are excluded and still require explicit discard to quit. `/queue save off` disables recovery. Earlier journal entries remain on disk.

To send a prompt that starts like a command, type `\!example` or `\/example`. Rupi removes the leading backslash before sending. When you recall a prompt from the queue, a saved session or history, Rupi adds this escape when needed. Commands you ran with `!` still come back as commands.

If you typed `/goal check the build`, Up restores that command even after a restart. Rupi sends only `check the build` to the model. If you selected Goal first and then typed a plain prompt, it stays plain in new history. Older journals saved only the effective mode, so Rupi adds the matching prefix for old non-Chat turns.

In **persistent mode**, Enter wakes a resting lead and adds your correction to the same task. Tab queues ordinary chat. Rupi finishes the current action, gathers worker reports and gives the lead a final reporting step before running the queue. In **reviewed mode**, either input can interrupt the reviewer. A correction goes straight to the lead, while a queued prompt takes priority over more review. Queued chat leaves the default mode for your next manual prompt unchanged.

Type `/draft` to leave a pending question for your message and `/decide` to return. **Ctrl-G** switches without clearing a draft. Nothing needs a function key. Slash commands and panel controls keep their own Tab behavior.

### Run your own commands

Type a command at the start of the main editor and press **Enter**, even while the agent works. It runs immediately in a fresh Bash process in the project directory, without a model call or approval prompt.

| Input | What happens |
| --- | --- |
| `!git diff --stat` | Show the result and include the command, status and output with your next message. That message can be an Enter correction or a Tab follow-up. If the command is still running, the message waits for its result. |
| `!!git status` | Show the result only in your terminal. The command and output stay out of prompt history, the model and saved sessions. The agent can continue without waiting. |

Both use the current host or sandbox setting and Bash deadline. Your commands work even when the agent has read-only access. **Esc** stops your running command first. Use `/kill you` or `/timeout you 300` to target it by name. A stopped shared command includes partial output. Private commands can still change files that the agent may later read.

Prefix a literal `!` prompt with a space. In a shell draft, Tab completes paths. Only Enter in the interactive editor runs a command. Startup prompts and `-p` treat the prefix as text.

### Background shells

Use `/background` during a lead command to move that process into `/jobs`. Its elapsed time, deadline and retained log ID stay the same. A successful handoff acknowledges that the job is running. Inspect the job result to verify its exit.

Ask Rupi to “run the tests in the background while you review the diff” or type `/bg cargo test --locked` yourself. You can keep typing while the command runs. The footer shows the running count.

| Command | Effect |
| --- | --- |
| `/jobs` | Open Jobs to see foreground shells and retained background jobs. Press x and confirm with y to stop the selected command. |
| `/jobs #1` | Check elapsed time, time left and recent output, or inspect the final result. |
| `/timeout #1 300` | Give that job five minutes from now. Use `/timeout #1 off` to remove its deadline. |
| `/kill #1` | Stop that job and retain partial output. |

The lead and workers can start `bash` with `background: true` under the usual approval rules. They can call `shell_status` to list jobs, check an ID, wait up to 120 seconds per call or stop a job. The lead can stop its own and workers' jobs, and a worker only its own. Neither can stop jobs you started. Agents can also call `sleep`, which ends early on a result, a message or a report. Each worker gets its own results, and its jobs stop when its assignment ends.

A foreground command still running after 1 minute moves here by itself. If its agent answers before the command finishes, Rupi waits for the result and asks the agent to check on it every 10 minutes. `/stop` stops these commands too. Jobs started explicitly by you or the lead keep running. Rupi shows completion in the terminal and shares the result with the agent at its next step. If idle, Rupi waits for your next prompt before calling the model. **Output from /bg is shared.** Use `!!` for private commands.

Jobs use the current host or sandbox settings and any configured Bash deadline. The 120-second limit on a status request only controls how long that request waits. The job keeps running. Run the command directly, without a trailing `&`. Jobs survive Esc and follow-up turns. If a model request fails or you stop a turn, its completion notices remain available to the next turn. Each notice appears only once in the terminal. Clearing or replacing the conversation, exiting Rupi or finishing a one-shot `-p` session stops unfinished jobs. They cannot be resumed from disk. Each conversation supports 16 simultaneous jobs and retains up to 64 entries with bounded output.

### Search retained shell output

`/logs on` captures the first 4 MiB of each of the next agent Bash and `/bg` commands. The eight most recent captures stay in memory until evicted, cleared with `/logs off` or the conversation ends. Direct `!` and `!!` commands are excluded. Use `--shell-logs` with `-p` to enable this in a script.

`/logs` lists IDs. `/logs #1 error` searches for literal text, and `/logs #1 offset 60000` reads from byte 60000. The model can use `shell_log` with the same ID, optional query and zero-based byte offset. Each read returns at most 8 KiB of source bytes. Retrieved snippets can enter the model transcript and journal.

### Keyboard shortcuts

| Keys or command | Action |
| --- | --- |
| `/`, Tab, arrows, Enter | Find and complete a command, including near matches like `/persistnt`. When idle, Tab also completes paths. |
| Ctrl-A / Ctrl-E | Go to the beginning / end of the current logical line, even when wrapped. |
| Up / Down, Ctrl-R | Recall prompts, return to your draft or search backwards. Enter restores a match for editing. One-shot commands keep their prefix, including `/goal`. |
| Ctrl-J or Alt-Enter | Insert a newline. |
| Ctrl-T, Shift-Tab | Toggle thinking or cycle permissions. Shift-Tab moves backward in questions and approvals. While idle the cycle includes plan mode. |
| `/suggest on` | Request a follow-up after each answer. Tab in an empty prompt loads it for editing. This costs an extra model call. |
| Ctrl-O, `/activity` | Toggle Activity. Open a tab directly with `/agents`, `/jobs` or `/board`. |
| 1 / 2 / 3, Tab, ← / → | Switch Activity tabs. ↑ / ↓ or j / k selects a row. Enter expands it. Esc goes back and q closes Activity. |
| PgUp, End, f | Scroll up to pause following. End catches up and f toggles following. |
| m, r, x | Message a swarm member, retry an active model request in Agents or stop a shell in Jobs. Retry and stop require confirmation. |
| `/help`, `/quit` | See all shortcuts or exit. |

Use **Alt-R** or `/answer` to read the last completed answer from the beginning, even after resuming a session. The answer stays in place while other work continues. Use **↑/↓** to scroll, **PgUp/PgDn** to page through wrapped text, **Home/End** to jump, **c** to copy the whole answer and **Esc** to return to your draft or previous view.

Output uses normal terminal selection. **Ctrl-C** copies an editor selection. With nothing selected it cancels a run or clears a draft. **Ctrl-V** pastes from the local clipboard. Cmd-C and Cmd-V work through the terminal or when forwarded to rupi. Large pastes fold into a marker and expand at submission.

Worker messages, assigned tasks and worker failures appear in full in a shaded box with Markdown formatting. Scroll the terminal to read them. `/board` keeps the swarm's messages in one list.

On a phone, use `/select` for a stable copy view. Press **v** to mark, move with arrows or h/j/k/l, then **c** or Enter to copy. **a** selects all. `/copy`, `/copy code`, `/copy error` and `/copy prompt` skip selection. Ctrl-X copies the highlighted item in a picker. Over SSH, use the terminal's paste action. Remote copy needs terminal support for OSC 52.

For a vision model, paste an image locally, use Rex's composer, `/attach PATH` or `--image PATH`. Review file imports before sending. `/detach` removes the last image. Up to four images fit in one prompt. If metadata is missing, confirm support with `/vision on` or `--vision`. Switching to a text-only model keeps earlier captions and omits their images from requests. A queued image waits for a compatible model. Switch back and use `/queue resume` to send it.

## Resume or script it

```sh
rupi --provider superalloy -c
rupi --sessions
rupi --show-session latest
rupi --provider superalloy --resume ID
rupi --provider superalloy -p 'Summarize the request path'
rupi --provider superalloy --swarm --workers 3 --access yolo --sandbox --allow-loopback \
  --bash-timeout 45 --log -v -p 'Implement and test the missing event backend'
```

### Script outcomes

Run `rupi --json -p "Check the project"` for JSON Lines on stdout. Records include `version` 1. Match a tool or worker to its SQLite events by `turn_id` and `operation_id`. Provider `call_id` values can repeat. The same worker can start another `assignment_id` in the same turn. Without a journal, turn IDs are local to the process.

- `tool_result` includes the agent, tool, result and error flag. Its `effect` distinguishes `file_changed`, `unchanged` and `backgrounded`. Check the live state after an interruption. An unknown effect can include a completed edit.
- `worker_result` identifies the assignment, status, error and any earlier failures cleared by an identical successful reassignment. A canceled worker has status `interrupted`.
- `background_result` reports job status at shutdown. `resolved` means a slow check failed and the same command later passed. `stopped` means an agent ended a job it had started in the background on purpose. Neither fails a strict run. A successful launch can still lead to a failed job. Failed IDs survive eviction of job details.

A valid `finish_goal` or `finish_persistent` call reports a `decision` of `"continue"` or a stop such as `{"stop":"blocked"}`. The `final` record includes `turn_id`, `status`, `completion` (the accepted decision or `null`), `answer`, `error`, `requests`, `file_changes`, `unresolved_tools` and `unresolved_workers`. File changes count effective file-tool operations. Shell edits are outside that count.

| Status | Exit | Meaning |
| --- | --- | --- |
| completed | 0 | The run returned an answer without outstanding failures in JSON mode. |
| failed | 1 | A runtime error occurred, or JSON mode detected unresolved tool failures, worker failures or unfinished jobs. |
| blocked | 2 | A goal, persistent lead or reviewer reported a blocker. This also applies in plain print mode. |
| interrupted | 130 | Ctrl-C, SIGTERM or SIGHUP interrupted the running agent. Its commands are stopped. Under `nohup`, SIGHUP is ignored. |

Each JSON tool result has a run-local `check_id`. A successful retry by the same agent with the same tool and arguments lists cleared failure IDs in `resolves`. Bash timeout changes are ignored when matching retries. If a different command replaces a failed check, the agent can set the Bash argument `supersedes` to the earlier command's exact text. Only a successful foreground result by the same agent clears that failure. Rupi does not infer equivalence from command syntax. A background launch does not count as a successful exit. An unrelated `pwd` leaves a failed build unresolved. Final `unresolved_tools` lists agent and check ID pairs, or background job IDs. Different commands count as separate checks. In plain print mode, ordinary chat reports the answer. Goal mode still checks its checklist and shell results.

In `--json` mode a failed `edit` can also be retried with corrected context. For example, the agent can reread the file, correct the indentation in `oldText` and `newText`, and include `"supersedes":"call_3"` in the new edit. This value is the failed edit's `call_id`. The retry must succeed, and the ID must identify exactly one outstanding edit by that agent on the same path. The original failure stays in the log. The successful result lists the resolved `check_id`. All normal permission and exact text checks still apply.

### Fork a conversation

`/fork` continues from the current transcript in a separate journal while sharing the checkout. Finish or remove queued work and stop active shells first. With `--no-log`, the fork only exists in memory.

`/fork --worktree trial` also creates a new local branch and checkout from HEAD at `.agents/worktrees/trial`. Uncommitted changes stay in the original checkout. Rupi switches its workspace to the new checkout, drops extra file grants and keeps the Bash sandbox setting. Host Bash can still access the original checkout. To reopen the child later, launch Rupi in the new directory with `-c`. Git branches and worktrees remain on disk after exit.

### Saved conversations

Interactive sessions are saved by default. `/sessions` browses logs, `/restart` reloads the current or latest conversation, and `/new` starts fresh while keeping old logs. Resume from the same directory with the same provider label, model and server origin. For example, if you used `--base-url http://127.0.0.1:8080/v1`, repeat that flag with `-c`.

Use `--show-session ID --verbose` to inspect a run from another terminal. The current turn shows `[in progress]` while its writer holds the journal lock. If the writer exits without saving an answer, it shows `[interrupted]`. Wait for the active turn to end before resuming the session.

An unfinished turn can show a timestamp for a model request, response activity, a shell start or a wait for input or workers. While output arrives, each agent records response activity at most once every 15 seconds. These timestamps show the last event Rupi observed. A quiet interval alone cannot tell you why a request is taking time. The viewer also shows up to 16 recent worker starts, finishes, failures and report receipts per turn. These notices contain no prompt or response text and stay out of recovery context.

New journal actions include a UTC timestamp. For agent-run foreground Bash, Rupi also records numeric counts from the last recognizable CTest, GoogleTest or Rust test summary in the captured output. These are observations from the command's output. A shell can exit successfully after a failed check, and missing or truncated output can leave the counts unknown. Confirm the current files and rerun any uncertain checks before relying on the result.

Completed turns show the messages you sent during the run, both on resume and in `--show-session`. Older journals did not distinguish your messages from generated notices, so Rupi filters known notice formats when displaying those turns.

An interrupted turn shows its previous mode. Resuming keeps your current default mode and permissions. After a Goal with recorded actions, send `/goal continue` to keep the verification and finish requirements for one turn. Plain `continue` uses the current mode. With no actions or corrections, the unfinished request is only in your draft. Submit the full draft and keep or add `/goal` to run it as a Goal.

After Esc or a failed request, Rupi keeps delivered corrections in the conversation. On resume, the latest delivered correction becomes the editable draft, or the original prompt if there were no corrections. If an interrupted text follow-up in an existing conversation had no recorded actions, typing `continue` in the same mode includes it once. An unrelated prompt leaves that draft out. Resubmit an interrupted first request in full and reattach omitted images. A recovered planning draft retains its read-only mode. When actions were logged, the next model request includes the interrupted prompt and a recap of its last 16 recorded changes, commands or errors. Use `--show-session latest` to see the full action list. Resume never replays old tool calls. Check the files before retrying a task with side effects.

Saved conversations share one **unencrypted SQLite database** at `~/.rupi/sessions/sessions.sqlite3` or `DIR/sessions.sqlite3` with `--session-dir DIR`. Rupi creates the database with owner-only permissions. The directory also holds session lock files and SQLite may maintain write-ahead log and shared memory files. Use the SQLite backup command to copy a live database. `--no-log` disables reading and writing conversation logs.

Saved data can include source, tool results, web queries and **provider-returned reasoning**. Inspect reasoning locally with `rupi --show-session ID --show-reasoning`. For each validated model reply Rupi records the agent, reasoning text and reported input, output and reasoning token counts. Missing counts are SQL `NULL`. Reasoning stays out of ordinary session display, resumed model input and `/search TEXT`, which searches saved prompts, corrections and answers for this workspace. Image bytes are omitted.

The `turns` view exposes prompts and answers. `inferences` holds per-request usage and reasoning. `events` contains ordered recovery records. For example, the following query sums reported reasoning tokens across agents for each conversation.

```sql
SELECT session_id, sum(reasoning_tokens) AS reported_reasoning_tokens
FROM inferences GROUP BY session_id
```

To see worker assignments and calls in order, bind `:id` to the session ID. A `started` record without a terminal record can mean the writer is still running or exited abruptly.

```sql
SELECT turn, json_extract(data,'$.turn_id') AS turn_id,
       json_extract(data,'$.operation_id') AS operation_id,
       json_extract(data,'$.assignment_id') AS assignment_id,
       json_extract(data,'$.agent') AS agent, json_extract(data,'$.tool') AS tool,
       json_extract(data,'$.status') AS status, json_extract(data,'$.effect') AS effect
FROM events WHERE session_id = :id AND kind = 'operation' ORDER BY seq
```

Old JSONL sessions remain readable. The first append or fork imports complete records into SQLite under the existing ID. Rupi leaves the original file in place. Use one version of Rupi to write a conversation after import.

`-p` and piped prompts run once. The final answer goes to stdout and `-v` sends activity to stderr, including separate progress updates for [slow model requests and commands](evaluation.md#reading-a-slow-run). Add `--log` to save a one-shot run. No interactive questions or approvals are available in print mode.

### Replaying model requests

Use replay to answer a specific question about a run, such as whether a different system prompt would have changed a worker's next tool call. Record the run, inspect the sequence, then select a request by its one-based `seq`. Run these commands in the original workspace. For concurrent experiments, use the ID from `rupi --sessions` in place of `latest` and repeat any `--session-dir` setting.

```sh
rupi --base-url http://127.0.0.1:8080/v1 --log -p "Inspect the failing test"
rupi --show-session latest --show-reasoning
rupi --replay-session latest > trace.jsonl
rupi --replay-session latest --replay-request 2 > request.json
```

These inspection commands work offline. Each line of `trace.jsonl` describes one inference attempt in dispatch order, including retries, workers and reviews. The `request` object contains the actual model ID, system prompt, tool schemas, message history, tool results and generation settings sent on that step. It reflects any context reduction and any prior reasoning sent to the model. The `response` string contains the captured JSON or server-sent events. Selecting just one request exports its JSON body.

On newer captures, `metrics` includes local slot wait (`queue_us`), time to the first streamed output (`first_output_us`), provider-reported `cached_tokens` and output tokens per second over the HTTP attempt. Unavailable measurements are null. The optional SQLite table `request_metrics` joins `requests` on `(session_id, seq)`. Older builds can continue writing the same database. [Profile a saved run](prompt-eval.md#profile-a-session-offline) to inspect cache misses and concurrent throughput without sending any requests.

To test a change, save the **entire replacement system prompt** in `candidate.txt`. This example holds every other input fixed and sends only request 2 to a local inference server.

```sh
rupi --replay-session latest --replay-request 2 \
  --replay-system candidate.txt --replay-to http://127.0.0.1:8080/v1 > comparison.json
```

The comparison includes the request as sent, the original response and a `candidate` object with the new status, elapsed microseconds and response. Omit `--replay-to` to inspect the modified request offline. Omit both `--replay-request` and `--replay-system` to compare an entire recording against the selected server.

**Replay never executes tool calls or changes the saved conversation.** Each request uses its original context, even if the candidate returned a different answer on the previous step. Replay sends requests sequentially. It does not recreate the checkout, scheduling, server state or randomness. Use a separate disposable workspace for a fresh end-to-end trial.

Rupi accepts a numeric loopback HTTP base URL for `--replay-to` and disables proxies and redirects. It uses the recorded Chat Completions or Messages route. It does not store or forward authentication headers. Recordings and exports can still contain private prompts, source code, tool output and reasoning. Treat them as sensitive.

For large runs, query the database first to find a useful request.

```sql
SELECT r.seq, r.turn, r.agent, r.status, r.state, r.elapsed_us,
       i.input_tokens, i.output_tokens, i.reasoning_tokens,
       r.images_omitted, r.truncated
FROM requests AS r
LEFT JOIN inferences AS i
  ON i.session_id = r.session_id AND i.request_seq = r.seq
WHERE r.session_id = 'YOUR_SESSION_ID' ORDER BY r.seq
```

Rupi stores repeated messages, system prompts and tool definitions once in `fragments`. The replay command expands these references and decompresses responses. Each attempt starts as `incomplete` and can become `completed`, `failed` or `retry`. The `usage` field links reported token counts to the corresponding attempt, even if workers finish out of order.

Capture retains up to 16 MiB of response data per attempt and flags truncation. Capacity retries may have only a status, and abrupt exits can leave an incomplete row without a response. The offline timeline marks omitted images. Exact export and server replay reject requests that need those images. Older sessions have no request captures for turns recorded before this feature.

## Embed rupi

```toml
[dependencies]
rupi = { path = "../rupi", default-features = false }
```

[The research example](../examples/research.rs) owns its loop, registers one async search tool, runs independent lookups concurrently and feeds results back in order. The library injects no filesystem tools or coding prompt. Custom handlers run with your application's authority.

```sh
cargo run --locked --no-default-features --example research -- 'What needs replication?'
```

Use `sdk::Driver::step` for one inference, `step_with` for a per-call budget or tool request, and `restore` to load a transcript. Inspect calls before dispatching through `ToolSet`. Enable `features = ["coding"]` for [the coding agent](../examples/plan.rs), sandboxed workspace and swarm loop without terminal dependencies.

If you implement `Model::complete`, call `(request.retry)()?` before each additional inference attempt and propagate a refusal. The driver reserves the first attempt. Code that constructs a `Request` directly must now provide `retry`, for example `retry: &|| Ok(())` for unlimited attempts. Code that lists every `StepOptions` field must add `direct_retry` or use `..Default::default()`. Observers matching all events should handle `Event::WorkerCancelled` separately from `WorkerFailed` and, with coding enabled, `Event::FinishDecision` before the tool result. Coding sessions use `paused_todos` for an objective's suspended checklist. Use `Session::default()` for a new session.

For research with [Exa](https://exa.ai/docs/reference/search), `search::Exa::search_hits` returns ranked sources with URLs, titles, publication dates and full highlights. The `Search` trait returns a compact model-facing excerpt with space reserved for each source.

The coding tools use Pi-style `read`, `bash`, `edit`, `write`, `grep`, `find` and `ls` parameters. `edit` accepts `{path, edits: [{oldText, newText}]}` and the older single-replacement form. Matches must be unique and non-overlapping. Coordination tools appear by mode.

## Testing

For a focused red–green cycle, see the [test-driven development guide](testing.md). It maps behaviors to test commands and shows how to drive a real agent turn with an in-memory model.

Run `scripts/check` to check formatting, run Clippy with warnings as errors, and test the CLI, the SDK without default features, and the SDK with only the coding feature.

With `cargo-llvm-cov` and the Rust `llvm-tools-preview` component installed, `scripts/check --coverage` also reports uncovered production lines for the default build.

Tests use local HTTP fixtures, scripted models, temporary workspaces and real sandboxed commands. No provider credentials are required.

For an optional live evaluation, start Superalloy on port 8080 with a tool-capable model, check that `rupi --sandbox-check` can compile C++, then run

```sh
cargo test --locked --test live -- --ignored --nocapture --test-threads 1
```

The live tests use the first model in the Superalloy catalog and disposable projects. The model gets file tools. The test harness runs the compilers and generated programs inside the sandbox.

- **Swarm** runs separate projects with four, eight and 31 workers. Each worker writes a C++ function and reports back. The lead writes the entry point. Three builds check the individual functions, the combined result and the same entry point linked with different function values. The tests report peak active workers and overlapping output streams. When usage is available, they also report aggregate output tokens per second from launch through integration. The 31-worker case targets a 32-stream server. To omit it, append `--skip superalloy_31_writers` to the command above.
- **Board handoff** sends a fresh code to one worker during the run. That worker must post it directly to a peer before the peer writes the code to a file.
- **[Fix and review](prompting.md#check-both-outcomes)** gives two persistent swarms the same bug and permissions. One must fix it and keep a regression test. The other must identify the boundary without changing files.
- **[Blocked task](prompting.md#check-a-blocked-task)** starts a persistent lead at a blocked external check. The model has to find a local improvement and respect a one-fix limit.
- **Plan → reviewed with auto** checks that planning leaves the files intact even with yolo permissions. In the same conversation the lead diagnoses a boundary bug, follows a reviewer's recommendation to edit two files, then stops after review. The new test must fail on the original code and pass on the fix. An independent program checks values just below, at and just above the boundary.

For a separate end-to-end check across three CLI launches, run the following. **This test grants the final goal agent sandboxed Bash access** in a disposable project.

```sh
cargo test --locked --test live_cli -- --ignored --nocapture
```

It verifies that planning leaves the project unchanged, two workers and the lead implement the plan under auto permissions, and a goal in the same saved conversation runs a real check. Independent cases exercise the program before and after the goal.

Model behavior and timing can vary. [Evaluate a larger project and compare modes](evaluation.md)
