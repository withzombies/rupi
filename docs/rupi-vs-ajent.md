# Rupi vs ajent

**Start with the [usability review and prioritized fixes](rupi-usability.md).** This document contains the supporting feature matrix.

30 December 2026 · Local source review · 80 features · 54 scripted scenarios

**Since the review** Rupi gained [background shells](guide.md#background-shells) with completion notices, live status and cancellation. Bash now [runs without a default deadline](sandbox.md#commands-and-deadlines), including for lead and worker commands. The matrix below describes the build tested during the review.

**For the staged async server project, I’d use Rupi to implement and test changes. Its workers can write code in parallel, and the lead waits for their reports before finishing. I’d choose ajent for long investigations, switching models without losing history, or driving a session from another program.**

The first capability I’d bring to Rupi is context accounting and recovery. A long implementation can outgrow the model’s window even when the output cap looks reasonable.

## What the Rupi footer means

In ordinary chat, Rupi calls the primary agent lead even when it works alone. In a footer such as yolo host web, those labels describe authorization, Bash execution and search. The `web` badge means [search is available](guide.md#web-search). Look for a `web_search` tool call to see when the agent uses it. The 0/2 tasks counter is a checklist. Only a coordinated run shows swarm. Chat can launch background workers and receive each result directly.

The lead can use `update_plan` to track work in any mode. **Alt-T** or `/todo` opens the checklist. The separate `/plan` mode disables agent file changes and Bash calls. A plain launch defaults to chat. A bare `/swarm` makes that mode stick, `/swarm TASK` runs it once, and `/chat` returns to chat.

## Sending messages during a run

| Key | Example prompt | When it runs |
|---|---|---|
| **Enter** | Commit as you go. | The lead sees this after the current request and its tools finish. It can change the work still in progress. |
| **Tab** | Review the completed patch for blocking I/O. | A separate turn starts once the current answer and worker integration finish. During persistence this takes priority over automatic review. |
| **Tab** | Write a short migration note. | Runs after the review’s answer. A draft you are still typing stays in the editor. No extra suggestion request runs between queued turns. |

In Rupi’s main editor, `Alt-Up` retrieves the newest waiting turn into an empty draft. Esc stops your own shell first. Stopping the agent pauses the queue. `Alt-Down` resumes it. `/draft` or Ctrl-G switches away from a pending question. Tab keeps its normal meaning inside panels and command pickers.

In persistent mode, Tab wakes a resting lead and asks it to wrap up. In reviewed mode, Rupi skips the next automatic review or cancels a review already in progress. The queued messages run as separate chat turns. Starting with `--persistent` or a bare `/persistent` keeps persistence selected for the next manual prompt. Recalling the last waiting item before the answer restores normal review.

Use `/queue` to check the mode of each waiting turn. After a one-off `/swarm TASK` from Chat, a queued prompt runs in Chat. If you recall `/persistent TASK` with Up and press Tab, the whole line goes to the model as text. To start Persistent mode, type the command in the live command line and press Enter once Rupi is idle. See [waiting prompts and recovery](guide.md#terminal-and-rex) for editing, pausing and saving the queue.

Run `!git status` to share the result with your next message. Use `!!git status` to keep it in the terminal. Both run immediately without a model request. Your current host or sandbox choice still applies.

## Choosing by task

- **Steer a working agent** — Rupi makes the timing explicit. ajent gives you a visible, recallable queue and holds the next step while you type.

- **Split implementation** — Rupi can give the server and its regression tests to different writers. ajent’s children investigate and report to the parent.

- **Stay in a long session** — ajent tracks context, compacts old exchanges, keeps history when switching models and supports rewind.

- **Run a script** — Rupi defaults to read-only and plain final text. ajent offers JSON events and usage, and its default one-shot can write files.

## Findings from local runs

| Scenario | Observed result |
|---|---|
| Steering during Bash | Rupi received the Enter correction with the completed Bash result, then one new request per Tab after the previous answer. An unsent draft survived both. ajent joined two Enters into one user message. |
| Worker still running | In a one-worker Rupi swarm, Enter woke a lead waiting on the board. The worker received no copy. The queued chat turn included the worker report and integrated answer. Separate cases covered stop and resume, an open approval and the final step. |
| Persistent priority | With `--persistent`, two Tab prompts and a later manual prompt produced the journal sequence persistent → chat → chat → persistent. A stalled reviewer did not delay chat. Tests also covered a running automatic action, recall, a one-off run, simultaneous steering and a main answer failure. |
| User shell commands | Both clients ran `!cmd` and `!!cmd` without a model call. Only the shared result reached the next request. In Rupi a slow private command left the agent free to work. One approval covered a model’s heredoc and tee. |
| Checklist outside /plan | Ordinary Rupi chat accepted `update_plan` and wrote a disposable `AGENTS.md` on the next step. A separate `--plan --access yolo` run offered none of the three mutating or shell tools. |
| Default file write | We issued the same write request to both clients and checked disk contents. Rupi `-p` refused it and saved no session. ajent `-p` created the file and recorded a session. ajent `--read-only` refused the write. |
| Edit with whitespace drift | Exact replacements succeeded in both clients. When the match omitted three trailing spaces, Rupi preserved the original file and asked for an exact match. ajent changed only the intended line, preserved the spaces and warned. |
| Project guidance | Both picked up the launch-directory instructions and skipped the parent. Rupi included `README.md`. ajent included global instructions and expanded `@reference.txt` even when `--no-tools` removed model functions. |
| A real long file | In a copy of ajent’s 17,557-byte `AGENTS.md`, the Testing heading begins at byte offset 16,530. Rupi’s 16,384-byte excerpt stopped before it and included a read-more notice. ajent sent that section. |
| Git and a local server | With authorized host Bash, both saw a temporary Git identity and listened on `127.0.0.1`. Rupi `--sandbox` blocked both. Adding `--read-file` for the fixture’s Git config and `--allow-loopback` restored them on macOS while the test environment variable stayed absent. |
| Model listing unavailable | The completion endpoint remained healthy while the catalogue returned HTTP 503. Rupi with explicit `-m` failed before inference. ajent with a predeclared model and discovery off completed the request. |
| Automation semantics | Both exited 0 after rejected tools when the scripted model subsequently answered. Rupi also exited 0 for an explicitly blocked goal. ajent `-o json --stats` produced a parseable event sequence and a final result. In both, explicit `-p` superseded piped input. |

## Feature comparison

Each section includes source references relative to its own checkout. **Headless**, **Terminal** and **Workflow** mark a row with a directly exercised behavior. The remaining details are source observations. The assessment covers the modified Rupi working tree, including the Tab queue and user shell commands.

1. [Steering a live run](#steering-a-live-run)
2. [Plans, goals and review](#plans-goals-and-review)
3. [Subagents and swarms](#subagents-and-swarms)
4. [Permissions, Git and isolation](#permissions-git-and-isolation)
5. [Files, commands and edits](#files-commands-and-edits)
6. [Project context and the editor](#project-context-and-the-editor)
7. [Terminal and session history](#terminal-and-session-history)
8. [Context, cost and reliability](#context-cost-and-reliability)
9. [Models and provider access](#models-and-provider-access)
10. [Automation and extension APIs](#automation-and-extension-apis)

[Recommendations](#where-to-invest-in-rupi) · [Verification](#scope-and-verification)

### Steering a live run

Use Enter to change what the lead does next. Use Tab for a separate turn after the current answer. During persistence, queued chat takes priority over the next automatic follow-up. This distinction is now explicit in Rupi’s editor.

| Feature | Rupi | ajent | Evidence |
|---|---|---|---|
| **Enter during work** | Text goes to the lead before its next model call. Running requests and tool batches finish first. A waiting swarm lead wakes. | Submits to a pending queue. The active loop takes input between steps, or a subsequent turn picks it up when the loop settles. | Terminal |
| **Tab during work** | Each queued prompt starts a distinct turn in order. The new turn sees the previous answer. It can include images. | Tab completes input in the standard editor. The Go agent exposes separate `Steer` and `FollowUp` calls, but the editor has no equivalent two-key split. | Terminal |
| **Several messages** | Accepted Enter messages remain separate user messages. Two Tab prompts produced two separate answers and journal entries. | Adjacent messages from the same source can merge. Two Enters during one Bash call arrived in one user message, separated by a blank line. | Terminal |
| **Queue visibility** | Shows count, oldest queued prompt and pause state. `Alt-Up` retrieves the newest queued turn into an empty editor. | Shows pending rows, with `Alt-Up` to recall the newest submission, including image placeholders. | Terminal |
| **While typing** | The loop continues. An incoming approval keeps focus in an existing draft. Ctrl-G, `/draft` and `/decide` switch between the editor and the question. | A typing gate holds step boundaries and dialogs while the draft changes. Ten seconds idle releases it. | Terminal |
| **Last-step race** | The lead inbox closes before its last allowed step and holds up to 16 waiting messages. A refused Enter keeps the draft for Tab or later submission. | Input can drain after the current turn. A queued submission can remain visible across a failed provider request. | Terminal |
| **Stop and recover** | Esc stops your Bash process first. `/stop` cancels the agent. Tab turns stay in memory and pause on stop or error. `Alt-Down` resumes. | Esc clears a draft first. Interrupting a turn returns locally queued input to the editor. Background research can continue. | Terminal |
| **Targeted control** | `/kill NAME` stops a shell. `/timeout` changes its timer. `/retry NAME` discards and restarts one model request. `/post` addresses the board. | `/agents stop ID` or all stops research jobs. The ordinary interrupt targets the active turn and staged shell work. | Source |

<details>
<summary>Source references for steering a live run</summary>

| Feature | Rupi | ajent |
|---|---|---|
| Enter during work | `src/ui/mod.rs:1207` · `src/agent.rs:508` | `pkg/app/queue.go:320` · `pkg/agent/agent.go:158` |
| Tab during work | `src/ui/queue.rs:37` · `src/ui/mod.rs:553` | `docs/features/tui.md:187` · `pkg/agent/agent.go:158` |
| Several messages | `src/agent/swarm.rs:235` · `tests/agent.rs:2555` | `pkg/app/queue.go:186` |
| Queue visibility | `src/ui/view.rs:239` · `src/ui/queue.rs:69` | `pkg/app/queue.go:53` · `pkg/app/queue.go:418` · `pkg/app/queue.go:480` |
| While typing | `src/ui/mod.rs:505` · `src/ui/mod.rs:1020` | `pkg/app/typing.go:10` · `pkg/app/typing.go:71` |
| Last-step race | `src/agent/swarm.rs:135` · `src/agent/swarm.rs:235` | `pkg/app/queue.go:346` |
| Stop and recover | `src/ui/mod.rs:563` · `src/ui/queue.rs:94` | `pkg/app/driver.go:1057` · `pkg/app/queue.go:504` · `docs/features/agents.md:63` |
| Targeted control | `src/ui/commands.rs:91` · `src/ui/commands.rs:271` · `src/ui/commands.rs:375` | `pkg/command/agents.go:31` · `pkg/app/driver.go:1057` |

</details>

### Plans, goals and review

Rupi separates the task checklist, operating mode and permissions. ajent’s `/plan` orchestrates a longer process with an editable handoff and a review stage.

| Feature | Rupi | ajent | Evidence |
|---|---|---|---|
| **Progress checklist** | `update_plan` replaces up to 100 items with at most one in progress. The lead can use it in any mode. `Alt-T` or `/todo` shows the list. | The standard built-ins have no matching task-list tool. `/plan-status` shows the current workflow phase, models and round. | Workflow |
| **Plan boundaries** | `/plan` or `--plan` allows inspection and delegation. It excludes the agent’s Bash, write and edit tools even under yolo. | The planner and reviewer receive readers, Git tools and permission-gated Bash. Direct write and edit are withheld in those phases. | Headless |
| **Handoff to coding** | The user sends a new prompt in a coding mode. A one-off `/plan TASK` returns to the regular mode for the next prompt. | The plan lands in the editor. Edit and submit it to start an implementation branch with fresh context and the approved plan. | Source |
| **Model roles** | One selected model serves the lead, workers and optional reviewer. Separate calls carry role-specific instructions. | The plan picker can assign planner and implementer models. The planner returns for review, with implementation notes and Git context. | Source |
| **Explicit finish** | `/goal` requires `finish_goal` with complete or blocked, a summary and evidence. The checks validate the fields. A blocked response exited 0. | The plan workflow has completion and revision controls. Ordinary prompts have no equivalent mandatory evidence-bearing goal finish. | Headless |
| **Review loop** | `/reviewed` asks a decision-only reviewer to recommend another action or stop. A waiting Tab prompt skips or ends review after the current answer, then runs as chat. Later manual prompts retain their mode. | The planner assesses the implemented round, can request revisions or finish, and can ask the user when review ends without a verdict. | Terminal |
| **Limits and recovery** | A failed review keeps the completed work and a partial answer. The step budget bounds follow-ups. A session retains the conversation and tasks. | Up to four rounds and three implementation retries on eligible failures. Phase state and the plan draft can survive resume. An aborted turn stops the workflow. | Source |
| **Suggested next step** | `/suggest on` requests an editable suggestion after the last successful answer. Idle Tab accepts it. Queued turns take priority. | The editable plan is specific to `/plan`. No general model-generated next-prompt command was found. | Source |

<details>
<summary>Source references for plans, goals and review</summary>

| Feature | Rupi | ajent |
|---|---|---|
| Progress checklist | `src/agent.rs:219` · `src/agent.rs:950` · `src/ui/view.rs:176` | `pkg/tools/builtins.go:57` · `pkg/plan/plan.go:163` |
| Plan boundaries | `src/agent.rs:194` · `src/agent.rs:511` | `pkg/plan/scope.go:9` |
| Handoff to coding | `src/ui/mod.rs:894` · `src/ui/queue.rs:48` | `pkg/plan/advance.go:166` · `pkg/plan/advance.go:185` |
| Model roles | `src/main.rs:406` · `src/agent/review.rs:96` | `pkg/plan/plan.go:176` · `pkg/plan/advance.go:226` · `pkg/plan/advance.go:254` |
| Explicit finish | `src/agent.rs:706` · `src/agent.rs:1129` · `src/main.rs:673` | `pkg/plan/scope.go:23` · `pkg/app/oneshot.go:371` |
| Review loop | `src/agent/review.rs:39` · `src/agent.rs:742` · `src/ui/queue.rs:48` · `tests/agent.rs:244` | `pkg/plan/advance.go:143` · `pkg/plan/advance.go:207` |
| Limits and recovery | `src/agent.rs:742` · `src/agent.rs:395` | `pkg/plan/plan.go:18` · `pkg/plan/advance.go:112` · `pkg/plan/resume.go:69` |
| Suggested next step | `src/ui/commands.rs:167` · `src/ui/mod.rs:553` | `docs/features/commands.md:120` · `pkg/plan/advance.go:166` |

</details>

### Subagents and swarms

Rupi can split implementation across multiple writers and join their work. ajent’s subagents investigate in the background while the parent keeps responsibility for changes.

| Feature | Rupi | ajent | Evidence |
|---|---|---|---|
| **Ordinary delegation** | A `subagent` call returns immediately. Worker reports arrive automatically between model calls. `wait_for_workers` yields until a result or other input arrives. | `agent_start` returns a job ID. `agent_poll`, `agent_list` and asynchronous result delivery let the parent keep working. | Source |
| **Coding authority** | Workers inherit live access. They can edit and run checks when allowed. Plan restrictions still apply. | Research children receive read-only tools, including eligible `MCP` and in-repo Git readers. No Bash, writers, `ask_user` or nested agents. | Source |
| **Dedicated swarm** | `/swarm` can inspect an existing project first, then requires assignment. The lead chooses one or more workers, sees spare capacity after launch and can also code. | Background researchers are optional. There is no mandatory team launch, coding swarm mode or lead integration phase. | Terminal |
| **Communication** | A shared board carries broadcasts, directed posts and reports. The lead sees every post. An Enter correction goes only to the lead. | Jobs report to the parent through polls or injected results. Children have no peer message board. | Terminal |
| **Lifetime** | The lead waits for active workers before finishing. A queued turn begins after integration. Cancelling the run drops its worker pool. | Research can outlive an interactive parent turn. Unclaimed results can arrive later. The manager closes outstanding jobs on teardown. | Terminal |
| **Context reuse** | Workers have their own history and private scratch. Reassigning an idle name within the swarm reuses its context. | Each job starts a separate research agent. The parent can poll by ID. The child model can be configured independently. | Source |
| **Conflicting changes** | Reservations cover swarm file-tool writes and edits. A lead can reread a finished worker’s file for handoff. Shell commands and external processes are outside this mechanism. | Read-only children keep implementation in the parent. There is no corresponding multi-writer handoff. | Source |
| **Capacity** | The model profile or `--workers` sets the limit, with a fallback of eight. Over-capacity submissions fail. Each agent gets 48 steps per regular swarm turn by default, with room reserved for integration. | Eight active jobs by default. Excess work waits. Defaults include a 10-minute poll and 200 child steps. The parent step cap defaults to unlimited. | Source |

<details>
<summary>Source references for subagents and swarms</summary>

| Feature | Rupi | ajent |
|---|---|---|
| Ordinary delegation | `src/agent.rs:1057` · `src/agent.rs:1087` | `pkg/subagent/manager.go:139` · `pkg/subagent/manager.go:298` · `pkg/subagent/manager.go:516` |
| Coding authority | `src/agent.rs:194` · `src/agent.rs:291` | `pkg/subagent/toolset.go:19` · `pkg/subagent/toolset.go:41` |
| Dedicated swarm | `src/agent.rs:434` · `src/agent.rs:549` | `pkg/app/driver.go:346` · `pkg/subagent/manager.go:139` |
| Communication | `src/agent.rs:89` · `src/agent/swarm.rs:135` · `src/agent/swarm.rs:166` | `pkg/subagent/manager.go:516` · `pkg/subagent/toolset.go:41` |
| Lifetime | `src/agent.rs:116` · `src/agent.rs:713` · `src/agent/swarm.rs:1` | `pkg/app/driver.go:346` · `pkg/subagent/manager.go:470` |
| Context reuse | `src/agent/swarm.rs:482` · `src/tools.rs:400` | `pkg/subagent/run.go:56` · `pkg/config/settings.go:84` |
| Conflicting changes | `src/agent/ownership.rs:13` · `src/agent.rs:375` | `pkg/subagent/toolset.go:41` |
| Capacity | `src/main.rs:126` · `src/agent/swarm.rs:429` · `src/agent.rs:459` | `pkg/config/settings.go:30` · `pkg/config/settings.go:184` · `pkg/subagent/manager.go:253` |

</details>

### Permissions, Git and isolation

Choose whether Bash can run, then decide where it runs. Rupi’s default CLI uses host Bash once authorized. ajent’s permission modes primarily decide which calls can run.

| Feature | Rupi | ajent | Evidence |
|---|---|---|---|
| **Interactive default** | Ask prompts before agent edits and Bash calls. Readers run within their grants. The status line shows host or sandbox when Bash is available. | `allow-read` automatically runs recognized readers and shell commands classified as read-only. Unresolved actions can prompt. | Terminal |
| **One-shot default** | `-p` uses read access and normally skips recording. The requested write was rejected. `--access ask` without a terminal failed before inference. | `-p` defaults to `auto+write` and session recording. The fixture wrote a file. `--read-only` prevented that write. | Headless |
| **What auto means** | `--access auto` gives the agent file writes and edits, with no Bash. yolo also grants Bash. `/read` removes mutation tools. | `--allow-auto` can model-classify shell requests and omits core writers in one-shot mode. `--allow-autowrite` adds scoped writes. `--allow-all` is broader. | Headless |
| **Approval detail** | Shows shell location, command and timeout or a change preview. Deny and allow once are explicit. Approved file previews are rechecked before applying. | Supports approvals with notes, denial reasons, session grants and configured safe or denied commands. There is also a `block-all` mode. | Source |
| **Live policy changes** | `Shift-Tab` or slash commands propagate to workers and pending prompts. An active plan stays read-only. | Changes re-evaluate open prompts and reset earned session grants. Configuration can specify a separate classifier model. | Source |
| **File-tool scope** | Uses workspace directory handles with explicit additional writable roots, read-only roots and individual read-only files. This applies even in host mode. | Path resolution supports absolute and home-relative paths. The permission layer decides whether the action can run. Auto+write scopes automatic mutations. | Source |
| **Shell and network** | CLI Bash inherits the host environment and network. `--sandbox` opts into a temporary home and OS restrictions via macOS Seatbelt or Linux Bubblewrap. The library workspace starts isolated. | Host Bash runs under the permission policy. No comparable opt-in OS sandbox was found. In the test, an authorized command inherited the test variable and bound localhost. | Workflow |
| **Git identity and tests** | Host Git read the sample identity. On macOS, the isolated test used `--read-file` to grant that config and `--allow-loopback` to open a listener. Linux retains its private network. | With `--allow-all`, host Git found the same disposable identity and the local listener worked. Native Git readers inspect history without shell access. | Workflow |

<details>
<summary>Source references for permissions, git and isolation</summary>

| Feature | Rupi | ajent |
|---|---|---|
| Interactive default | `src/main.rs:534` · `src/agent.rs:291` · `src/ui/view.rs:80` | `pkg/permit/mode.go:9` · `docs/features/permissions.md:14` |
| One-shot default | `src/main.rs:465` · `src/main.rs:534` | `pkg/app/oneshot.go:75` · `pkg/app/oneshot.go:240` |
| What auto means | `src/agent.rs:194` · `src/agent.rs:291` | `pkg/app/oneshot.go:388` · `pkg/permit/mode.go:9` · `docs/features/permissions.md:74` |
| Approval detail | `src/ui/bridge.rs:97` · `src/tools.rs:511` | `docs/features/permissions.md:116` · `pkg/permit/barrier.go:142` |
| Live policy changes | `src/ui/commands.rs:200` · `src/agent.rs:291` | `pkg/permit/barrier.go:163` · `pkg/permit/barrier.go:90` |
| File-tool scope | `src/tools.rs:146` · `src/tools.rs:383` · `src/tools.rs:491` | `pkg/tools/path.go:14` · `docs/features/permissions.md:74` |
| Shell and network | `src/main.rs:156` · `src/tools/shell.rs:139` · `src/sandbox.rs:50` · `src/tools.rs:146` | `pkg/tools/bash.go:157` · `pkg/permit/barrier.go:105` |
| Git identity and tests | `src/sandbox.rs:38` · `src/sandbox.rs:89` · `tests/cli.rs:61` | `pkg/tools/bash.go:157` · `pkg/tools/git.go:50` |

</details>

### Files, commands and edits

Rupi’s exact matcher makes ambiguous edits visible. ajent can repair small mismatches and issue a warning. Both support multi-edit operations on a single file.

| Feature | Rupi | ajent | Evidence |
|---|---|---|---|
| **First interactive tool set** | The fixture saw 10 tools including find, grep, ls, `ask_user`, `subagent` and `update_plan` alongside read, write, edit and bash. | The fixture saw read, write, edit, bash and three agent tools. Search and Git readers can be enabled separately or used by research jobs. | Terminal |
| **Reading files** | One-based offsets, 2,000 lines by default, roughly 50 KiB of output. Text loading is bounded at 32 MiB. Ordinary read output is unnumbered. | Numbered streaming windows, configurable limits and image-aware reads. Tracks observed files and directories for reuse. | Source |
| **Search and Git** | Built-in regex or literal grep, glob find and directory listings. For Git status, log, show or diff use an authorized shell. | Offers file search plus `git_status`, `git_log`, `git_show` and `git_diff` via Go Git readers. All four appeared in read-only one-shot mode. | Headless |
| **Editing precision** | Unique, non-overlapping matches against the original. The exact replacement succeeded. A missing trailing-space match failed and left the file intact. | Ordered replacements and `replace_all`. Tries exact, normalized, indentation and constrained fuzzy matches. The whitespace case preserved existing spaces and warned. | Headless |
| **Write feedback** | Builds the new file once, retains existing permissions and atomically replaces it. Results can show the changed regions. | Atomic writes preserve the prevailing line ending on overwrite. Diff feedback can depend on validation and edit matching. | Source |
| **Foreground Bash** | 120 seconds by default, normally capped at 600. `--bash-timeout` changes both. A live handle can extend a timer or stop the process group. | Model-issued commands also default to 120 seconds and cap at 600. The tool accepts a per-command working directory. | Source |
| **Servers and long logs** | A shell call owns its process group. Helpers are stopped when it exits. The UI shows recent output and retains a bounded head and tail. | Detached Bash can return a PID and log paths, running until exit or session teardown. Long foreground output can spill to disk. | Source |
| **Batch execution** | Calls run serially within a reply. Workers run in parallel. The prompt favors write and edit. Authorized Bash runs without syntax filtering. | Eligible tool batches can run in parallel when model capabilities and tool policies permit. Other batches remain serial. The barrier also checks shell conventions. | Terminal |

<details>
<summary>Source references for files, commands and edits</summary>

| Feature | Rupi | ajent |
|---|---|---|
| First interactive tool set | `src/tools.rs:18` · `src/agent.rs:194` · `src/agent.rs:517` | `pkg/app/driver.go:204` · `pkg/tools/builtins.go:57` · `pkg/config/settings.go:167` |
| Reading files | `src/tools.rs:517` · `src/tools.rs:607` | `pkg/tools/read.go:63` · `pkg/tools/track.go:126` |
| Search and Git | `src/tools.rs:56` · `src/tools.rs:703` | `pkg/tools/builtins.go:80` · `pkg/tools/git.go:50` |
| Editing precision | `src/tools.rs:616` | `pkg/tools/edit.go:19` · `pkg/tools/editmatch.go:121` |
| Write feedback | `src/tools.rs:559` · `src/tools.rs:678` | `pkg/tools/write.go:90` · `pkg/tools/edit.go:58` · `pkg/tools/diffecho.go:1` |
| Foreground Bash | `src/tools/shell.rs:13` · `src/tools/shell.rs:72` | `pkg/tools/bash.go:22` · `pkg/tools/bash.go:147` |
| Servers and long logs | `src/tools/shell.rs:209` · `src/tools/shell.rs:281` | `pkg/tools/bash.go:143` · `pkg/tools/bash.go:167` · `pkg/tools/bashbg.go:13` |
| Batch execution | `src/agent.rs:812` · `src/agent/prompt.rs:106` · `tests/agent.rs:1425` | `pkg/agent/loop.go:237` · `llm/loop/step.go:154` · `docs/features/permissions.md:68` |

</details>

### Project context and the editor

Keep essential build and test rules near the top of `AGENTS.md` in Rupi. On ajent’s 17,557-byte file, the Testing heading fell beyond Rupi’s first excerpt.

| Feature | Rupi | ajent | Evidence |
|---|---|---|---|
| **Instruction sources** | Loads launch-directory `AGENTS.md` as instructions and `README.md` as background. No user-global or parent file appeared in the fixture. | Loads global and working-directory `AGENTS.md` in order. No parent file or automatic README text appeared in the fixture. | Headless |
| **Role and refresh** | Fresh snapshot per turn, shared with workers and reviewer. Prepended to the current user task and stripped before saving history. Skips links and non-text. | Adds full instructions to the system block at startup or `/reload`, with source paths. `/init` surveys the project and can write instructions. | Headless |
| **Long guidance** | First 16 KiB of `AGENTS.md` and 2 KiB of `README.md`. A notice points to the remainder. In the real-file check, 1,173 bytes of guidance fell outside the excerpt. | The same file reached the first request with its Testing section intact. This uses more prompt space for large guides. | Workflow |
| **Explicit references** | Idle Tab completes workspace paths. The fixture’s `@reference.txt` stayed literal until a tool could read it. | `@path` supports files, directories and globs, with bounded expansion and deduplication. The file entered as a tool result even with `--no-tools`. | Headless |
| **Shell input** | `!cmd` shares the result with your next message. `!!cmd` stays local. Both use the selected sandbox policy and run immediately, even in plan mode. | `!cmd` shares command output with the next prompt. `!!cmd` displays it privately. User commands bypass agent approvals and have no default deadline. | Terminal |
| **Pasting and keys** | Folds large pastes, preserving full text for the model. Includes fuzzy slash completion, `Ctrl-J` for a new line and prompt history. | Folded pastes, command and path completion, configurable submit and newline bindings and separate shell history. | Source |
| **Images** | Up to four images via `--image`, `/attach` or clipboard. Checks vision support. Enter steering is text-only. Tab carries images. Raw images are omitted on resume. | Clipboard slots and `@image` references, refiled on queued recall. Image data can persist in session messages. A setting can block image delivery to providers. | Source |
| **Copy and selection** | `/copy` can target the current answer, code, draft, last prompt or error. `/select` freezes transcript or worker output. | `/copy` uses the last settled response with tool details. `Ctrl-X` copies the highlighted picker item. | Source |

<details>
<summary>Source references for project context and the editor</summary>

| Feature | Rupi | ajent |
|---|---|---|
| Instruction sources | `src/agent/prompt.rs:4` · `src/tools.rs:297` | `pkg/agent/system.go:43` · `pkg/app/driver.go:225` |
| Role and refresh | `src/agent.rs:360` · `src/agent.rs:403` · `tests/agent.rs:2677` | `pkg/agent/system.go:56` · `pkg/app/reload.go:147` · `pkg/projinit/init.go:73` |
| Long guidance | `src/agent/prompt.rs:4` · `src/tools.rs:297` | `pkg/agent/system.go:56` |
| Explicit references | `src/ui/mod.rs:1276` · `src/agent.rs:403` | `pkg/refs/expand.go:115` · `pkg/config/settings.go:175` |
| Shell input | `src/ui/shell.rs:67` · `src/agent.rs:347` · `src/agent/swarm.rs:143` | `pkg/command/shell.go:228` · `docs/features/commands.md:50` |
| Pasting and keys | `src/ui/paste.rs:7` · `src/ui/commands.rs:57` · `src/ui/mod.rs:950` | `pkg/tui/keymap.go:53` · `docs/features/commands.md:107` · `pkg/app/driver.go:711` |
| Images | `src/ui/compose.rs:45` · `src/ui/queue.rs:37` · `src/sessions.rs:365` | `pkg/app/images.go:45` · `pkg/app/queue.go:480` · `llm/types.go:123` · `pkg/config/settings.go:117` |
| Copy and selection | `src/ui/compose.rs:186` · `src/ui/selection.rs:58` | `pkg/command/copy.go:11` · `docs/features/tui.md:193` |

</details>

### Terminal and session history

The word lead identifies Rupi’s primary agent even in a solo chat. A swarm has its own mode indicator and board. For longer-lived work, ajent offers richer history and control from another terminal.

| Feature | Rupi | ajent | Evidence |
|---|---|---|---|
| **Reading the status** | A normal launch selects chat. The primary agent is always called lead internally. Only swarm mode drives the background pool. Task counts track the checklist, separately from worker counts. | The status area tracks model, context use and active permissions. `/agents` shows distinct research jobs. `/plan-status` reports the workflow. | Terminal |
| **Rendering** | Commits lines to terminal scrollback, with a live footer of up to six rows. Opens panels on the alternate screen. Supports streamed text and patch previews. | Auto, inline, alternate and plain rendering with multiplexer detection. Themes, Markdown, highlighted code and word-level diffs. | Source |
| **Finding sessions** | Workspace-scoped JSONL. Continue the latest, resume a full ID, or use `--sessions` and `--show-session` offline. A different model label starts fresh. | Named sessions, a picker, ID prefixes, cross-workspace ID lookup and deletion by target or age. Model changes can keep the conversation. | Source |
| **Interrupted work** | Restores an unfinished prompt as a draft and can carry up to 16 recorded actions into context. Does not replay edits. Unstarted Tab prompts are not journaled. | Restores session state from the recorded branch. A local interrupt can recover waiting messages immediately into the editor. Saved plans can restore an approval draft. | Source |
| **Rewind and concurrency** | Linear history. `/restart` reloads the saved state. A changed file length blocks a stale writer. An incomplete final line can be repaired on append. | Rewind and branch from an earlier point. Writers can create concurrent heads. The reader warns about invalid records. Rewinding leaves changed files on disk. | Source |
| **Prompt recall** | Up and Down recall prompts. `Ctrl-R` searches workspace history while idle. Loads up to 500 older saved prompts. | Reverse search spans workspace, session and shell history. Session prompts can come from multiple branches. | Source |
| **External control** | In-process observers and control handles. `/attach` imports images. No comparable session server was found. | `--serve` and `--attach` expose local Unix-socket control with multiple observers and one controller. An opt-in recorded one-shot supports limited control. | Source |
| **Settings and setup** | Flags and live commands cover modes, access, limits, reasoning, images and the sandbox. No profile wizard or built-in updater was found. | Layered user and project configuration, environment, flags and session overrides. Setup, `/settings`, `/reload`, tool picker and update commands. | Source |

<details>
<summary>Source references for terminal and session history</summary>

| Feature | Rupi | ajent |
|---|---|---|
| Reading the status | `src/main.rs:143` · `src/agent.rs:374` · `src/ui/view.rs:80` | `pkg/command/agents.go:31` · `pkg/plan/plan.go:163` · `docs/features/tui.md:79` |
| Rendering | `src/ui/inline.rs:1` · `src/ui/view.rs:36` · `src/ui/bridge.rs:111` | `pkg/tui/renderer.go:147` · `pkg/tui/markdown.go:114` · `pkg/tui/diff.go:141` |
| Finding sessions | `src/main.rs:486` · `src/sessions.rs:231` · `src/ui/mod.rs:683` | `pkg/app/session.go:217` · `pkg/app/session.go:639` · `docs/features/sessions.md:121` |
| Interrupted work | `src/ui/resume.rs:51` · `src/sessions.rs:92` · `src/ui/queue.rs:94` | `pkg/app/session.go:639` · `pkg/app/queue.go:504` · `pkg/plan/resume.go:69` |
| Rewind and concurrency | `src/sessions.rs:336` · `src/sessions.rs:403` | `pkg/app/session.go:744` · `pkg/session/reader.go:36` · `docs/features/sessions.md:145` |
| Prompt recall | `src/ui/input.rs:48` · `src/ui/mod.rs:1098` · `src/sessions.rs:286` | `pkg/app/driver.go:711` · `pkg/app/driver.go:907` · `docs/features/sessions.md:187` |
| External control | `src/lib.rs:179` · `src/ui/compose.rs:52` | `pkg/app/control_api.go:89` · `pkg/app/attach.go:72` · `pkg/app/control_oneshot.go:38` |
| Settings and setup | `src/main.rs:46` · `src/ui/commands.rs:11` | `pkg/config/load.go:17` · `pkg/command/setup.go:92` · `docs/features/commands.md:120` |

</details>

### Context, cost and reliability

The largest gap for long coding sessions is knowing how much context remains and recovering when it fills. Output rate is useful, but it cannot answer either question.

| Feature | Rupi | ajent | Evidence |
|---|---|---|---|
| **Usage display** | Shows combined output tokens per second, estimating missing or pending tokens from byte counts. `/limits` lists known capacities. | Shows context fill and reserves. `/usage` breaks down tokens by model and research work, including cache usage. `--stats` summarizes a one-shot. | Headless |
| **Output budget** | Caps the requested output by the provider’s limit and half a known context window. The cap does not subtract the conversation so far. | Calculates the output allowance from model metadata and the estimated or measured context already in use. | Source |
| **Shrinking history** | Can shorten read results in a temporary final-report copy after substantial swarm work. Follow-ups retain original history. No general `/compact` command. | `/compact` accepts a focus. Auto-compaction defaults to 80% of the context window. It saves a summary and keeps recent steps verbatim. Recording is required. | Source |
| **Overflow recovery** | Output cutoff can trigger one smaller-step retry. This handles an incomplete generation. No general input-context compaction and retry was found. | On a classified context overflow, the loop can compact and retry once if reduction succeeds. Recent complete exchanges are retained. | Source |
| **Network retries** | Up to two retries for HTTP 429, 503 or 529, honoring numeric `Retry-After` values up to 10 seconds. Incomplete streams fail without dispatching partial calls. | Four loop retries by default for recoverable failures, including interrupted bodies, truncated streams and idle timeouts. Transport retries are a distinct layer. | Source |
| **Tool-call recovery** | Normalizes selected inspection and assignment arguments. Can request a corrected response after an empty or malformed generation. Checks advertised tools before executing. | Repairs duplicate call IDs and supplies missing result records after cancellation or a step limit. Tool schemas are snapshotted for the step. | Headless |
| **Parallel capacity** | A shared inference semaphore honors advertised maximum concurrency for the chosen model and holds the slot through the response body. | Bounds active research jobs and tool dispatch separately. A child-job cap is different from a server-advertised stream limit. | Source |
| **Reasoning retention** | Thinking is hidden by default. Chat reasoning can be replayed in memory. Serialized replies omit it, and the persistent reviewer gets a stripped copy. | Thinking is visible by default. Configurable reasoning budget and retention policies, with per-model level adjustment. | Source |

<details>
<summary>Source references for context, cost and reliability</summary>

| Feature | Rupi | ajent |
|---|---|---|
| Usage display | `src/ui/view.rs:158` · `src/discovery.rs:48` | `pkg/command/usage.go:30` · `pkg/app/stats.go:103` |
| Output budget | `src/discovery.rs:38` · `src/http.rs:714` | `pkg/agent/loop.go:365` |
| Shrinking history | `src/agent/swarm.rs:15` · `src/agent.rs:594` | `pkg/app/compact.go:93` · `pkg/config/settings.go:183` · `pkg/compact/compact.go:62` |
| Overflow recovery | `src/agent.rs:642` · `src/http.rs:705` | `llm/loop/step.go:121` · `docs/features/sessions.md:161` |
| Network retries | `src/http.rs:352` · `src/http.rs:756` | `pkg/agent/loop.go:523` · `llm/errors.go:151` |
| Tool-call recovery | `src/agent.rs:610` · `src/agent.rs:655` · `src/agent.rs:812` | `llm/loop/step.go:154` · `llm/loop/step.go:324` · `pkg/agent/loop.go:244` |
| Parallel capacity | `src/discovery.rs:133` · `src/http.rs:718` | `pkg/subagent/manager.go:253` · `pkg/agent/loop.go:237` |
| Reasoning retention | `src/main.rs:105` · `src/http.rs:405` · `src/lib.rs:22` · `src/agent/review.rs:73` | `pkg/config/settings.go:22` · `pkg/agent/loop.go:367` · `llm/retention.go:8` |

</details>

### Models and provider access

Rupi is quick to point at a live local server. ajent is better suited to a saved catalogue with different providers, role models and per-model compatibility settings.

| Feature | Rupi | ajent | Evidence |
|---|---|---|---|
| **Wire protocols** | OpenAI-compatible Chat Completions and Anthropic Messages. A custom URL can use either supported API. | Also implements OpenAI Responses and Mistral Conversations, alongside Chat Completions and Anthropic Messages. | Source |
| **Built-in profiles** | Seven preset names. local, mtplx and ds4 point to the same port 8000 default. The other presets are Ollama, Superalloy, OpenAI and Anthropic. | 34 provider profiles in the compiled catalogue including generic and regional variants. Several profiles share an API. | Source |
| **Local startup** | Probes three default endpoints concurrently and prioritizes loaded models. `--endpoint` adds named servers. The catalogue lives in memory. | Starts from configured providers. Uses declarations, overrides, discovery, cached metadata and refresh. Includes local llama.cpp and LM Studio handling. | Source |
| **Unavailable listing** | When `/models` returned 503, an explicit `-m` still exited 1 before inference. The Rust API can bind a known model ID directly. | A model declared in `models.json` with discovery disabled completed the same prompt. Headless startup needs a resolvable model before interactive discovery. | Workflow |
| **Metadata and vision** | Understands Ollama tags, loaded models and show metadata, Superalloy hints and Anthropic pagination. `/vision on` confirms missing capability information. | Registry profiles, discovery and per-model configuration feed supported features, limits, compatibility and image handling. | Source |
| **Streaming** | Accepts event streams and JSON. `--no-stream` requests a non-streaming response for servers that need it. | All four adapters request streams. The blocking Complete helper consumes a stream to produce a final response. | Source |
| **Compatibility** | Can drop a rejected tool-choice hint or relax automatic direct-response effort after an explicit server rejection. Explicit user effort is preserved. | Endpoint-specific adapters and routing options. The compatibility adapter remembers a rejected `stream_options` field for later requests. | Source |
| **Switching models** | Effort and output caps can change live for future calls. Changing model labels clears the conversation and pending turns. Resume verifies model and origin. | A model switch can retain history, adjusting messages for the target’s capabilities. Saved roles can choose different models. | Source |

<details>
<summary>Source references for models and provider access</summary>

| Feature | Rupi | ajent |
|---|---|---|
| Wire protocols | `src/http.rs:31` · `src/http.rs:705` | `llm/internal/wire/newprovider.go:53` |
| Built-in profiles | `src/discovery.rs:96` | `llm/registry/defaults.go:169` |
| Local startup | `src/discovery.rs:107` · `src/main.rs:175` | `llm/registry/registry.go:387` · `llm/registry/discover.go:123` |
| Unavailable listing | `src/main.rs:562` · `src/http.rs:330` | `pkg/app/run.go:129` · `pkg/app/run.go:279` · `pkg/app/oneshot.go:44` |
| Metadata and vision | `src/http.rs:218` · `src/discovery.rs:24` · `src/ui/mod.rs:765` | `llm/registry/defaults.go:612` · `llm/registry/discover.go:18` |
| Streaming | `src/http.rs:705` · `src/main.rs:135` | `llm/complete.go:31` · `llm/internal/wire/openaicompat.go:196` · `llm/internal/wire/anthropic.go:225` · `llm/internal/wire/openai.go:78` · `llm/internal/wire/mistral.go:79` |
| Compatibility | `src/http.rs:724` | `llm/internal/wire/newprovider.go:72` · `llm/internal/wire/openaicompat.go:68` |
| Switching models | `src/ui/commands.rs:310` · `src/ui/mod.rs:683` · `src/sessions.rs:23` | `pkg/app/console.go:425` · `llm/prepare.go:76` · `pkg/command/settings.go:268` |

</details>

### Automation and extension APIs

For scripts, inspect the resulting files or tests as well as the exit status. Both clients accepted a scripted final answer after a tool error. ajent also offers an event stream for machine consumers.

| Feature | Rupi | ajent | Evidence |
|---|---|---|---|
| **Invoking the CLI** | A terminal pair opens the editor. `-p` or `--print` forces a one-shot. A pipe alone supplied the prompt, while an explicit prompt won over piped bytes. | The same routing with `-p` or `--prompt`. Supplying both a pipe and `-p` sent only the explicit text in the test. | Workflow |
| **Headless tool scope** | Default exposed read, grep, ls, find, `subagent` and `update_plan`. `--access auto` added write and edit. `--plan` overrode yolo for mutation and execution. | Default offered 14 built-ins including four Git readers and three research tools. `--no-tools`, `--read-only`, `--allow-tools` and `--deny-tools` give finer selection. | Headless |
| **Output contract** | Final text on stdout, optional `--verbose` activity on stderr. `--log` records a one-shot. No built-in JSON event output was found. | Normal text included a resume hint. `-o json --stats` emitted newline-delimited events with tool calls, results, usage summary and a final result object. | Headless |
| **Failure semantics** | A rejected write followed by a final answer and a goal marked blocked both exited 0. A run error can print a partial answer and still fail. | Success, setup failure and turn failure map to 0, 1 and 2. An individual rejected tool followed by a successful answer still exited 0. | Headless |
| **Web search** | Opt-in `--web` makes Exa search available to the lead and workers, including in plan mode. Rust callers can supply a Search implementation. | No dedicated search provider in the standard built-ins. Configured `MCP` tools can supply search capabilities. | Source |
| **External tools** | Applications can register Rust handlers in `ToolSet`. No CLI `MCP` client or live server manager was found. | Tools-only `MCP` client with stdio, HTTP and SSE, filtering, logs, connect, disconnect and reload. The tool picker widens only after the initial prompt. | Source |
| **Provider configuration** | Can privately prompt for a key or read it from stdin for one endpoint. Named endpoints use presets unless given a shared API override. | Layered `models.json` and registry configuration with per-provider keys, endpoints, timeouts, capabilities and compatibility controls. | Source |
| **Embedding** | Rust Driver offers step, restore and explicit tool dispatch. `ToolSet` supports bounded parallel execution with ordered results. Coding can be built without the CLI. | Separate Go llm module with Step and Run, hooks and three dispatch policies. The application layer also exposes a local control client. | Source |

<details>
<summary>Source references for automation and extension apis</summary>

| Feature | Rupi | ajent |
|---|---|---|
| Invoking the CLI | `src/main.rs:17` · `src/main.rs:462` · `src/main.rs:607` | `pkg/app/run.go:238` |
| Headless tool scope | `src/agent.rs:194` · `src/agent.rs:511` | `pkg/app/oneshot.go:388` |
| Output contract | `src/main.rs:335` · `src/main.rs:673` | `pkg/app/oneshot.go:336` · `pkg/app/oneshot_sink.go:244` |
| Failure semantics | `src/main.rs:249` · `src/main.rs:673` · `src/agent.rs:1129` | `pkg/app/api.go:16` · `pkg/app/oneshot.go:371` |
| Web search | `src/main.rs:543` · `src/search.rs:43` · `src/agent.rs:525` | `pkg/tools/builtins.go:57` · `pkg/mcp/config.go:16` |
| External tools | `src/sdk.rs:10` · `src/ui/commands.rs:11` | `pkg/mcp/client.go:92` · `pkg/command/mcp.go:29` · `docs/features/commands.md:145` |
| Provider configuration | `src/main.rs:46` · `src/main.rs:175` | `pkg/config/load.go:17` · `llm/registry/factory.go:136` |
| Embedding | `src/sdk.rs:10` · `src/sdk.rs:130` · `Cargo.toml:7` | `llm/loop/step.go:34` · `llm/loop/options.go:31` · `pkg/client/client.go:1` |

</details>

## Where to invest in Rupi

### 1. Budget and recover long sessions

Rupi tracks output rate, yet the user cannot see whether another repository read or worker summary will exhaust input space. Show used context, reserved output and the basis of each estimate. Save a summary of older exchanges, keep recent tool pairs intact, and retry a recognized overflow once. Test resume with a small window and active workers.

### 2. Make automation outcomes explicit

A successful process exit can mask a blocked goal or a failed tool. Scripts currently need to interpret prose or inspect the repository. Add opt-in JSON Lines with tool results, usage and a terminal status for complete, blocked, interrupted and failed runs. Keep current text output stable. Verify each status against an actual filesystem check.

### 3. Bring Git inspection into read-only work

The server example used Bash for Git history and status. Read-only and plan agents still depend on the user to run such commands with `!cmd`. Offer focused status, diff, log and show readers. Add bounded, opt-in `@file` references with a preview of what will be sent. Exercise both with Bash disabled.

### 4. Keep a session usable across model changes

Rupi can require a healthy catalogue even with a known ID, and changing a model label clears the conversation. Allow an explicitly configured model when discovery is unavailable. Offer a deliberate handoff that preserves a compatible history and warns about omitted images or unsupported tool records.

### 5. Make handoff a separate choice

The current `/plan` is a dependable inspection mode. Some larger changes benefit from a human-approved transition to implementation and review. Keep `/plan` read-only. Offer a separate action to edit and approve a plan, select the implementing mode and resume from that handoff. Require fresh consent for broader tool access.

Keep the two message timings, the optional OS sandbox, exact edits by default, local model discovery and writable swarms. Treat `MCP`, remote control and theme parity as lower priorities unless a workflow already depends on them.

## Scope and verification

**Snapshot** — Local Rupi working tree based on `dc1d6b8` and ajent `fbedba4`, reviewed on 30 December 2026 on macOS arm64. The Rupi build includes the host Bash default, project context, steering, queued turns and direct shell commands. ajent was left unchanged.

**Review method** — Three subagents examined execution and permissions, providers and context, and terminal and session behavior. I checked the defaults in source and with compiled clients. File references are relative to each checkout. A missing feature means I found no comparable built-in in this snapshot.

**Runtime method** — 54 local scenarios across two CLIs used disposable workspaces and homes with a scripted loopback Chat Completions server. The 18 headless, 23 terminal and 13 workflow cases include repeated configurations. Each runtime tag identifies a directly exercised aspect of the row. Other details come from source.

**Rupi checks** — `cargo test --locked` passed 164 tests and skipped 5 opt-in live checks. Formatting and Clippy with warnings denied passed. The release build and tests without default features, both with and without coding, passed.

**ajent checks** — The CLI built. With a short temporary path, 23 root-module packages passed. `pkg/app` tests referenced Linux-only PTY constants on macOS. `pkg/clipboard` expected Linux xclip guidance and got the macOS pbcopy message. The llm and demo module checks passed separately.

**Test caveats** — Longer temporary paths also caused a tool-output length assertion to fail. It passed with `TMPDIR=/private/tmp`. For plan interruption the implementation and test stop on abort, despite the retry wording in `docs/features/agents.md`. The explicit-prompt pipe result also differs from a CLI example.

**Limits** — The fixtures test delivery, approvals, files, protocol shapes and process results. No live model quality, cost or latency ranking was attempted. Git tests used synthetic identity data and a local listener. They did not exercise remote authentication or push anything.

The ajent plan-abort behavior is in `pkg/plan/advance.go:112` and `pkg/plan/advance_test.go:427`. Compare `docs/features/agents.md:132`. For prompt routing see `pkg/app/run.go:238` and `docs/features/cli.md:286`. The macOS test failures were at `pkg/app/attach_test.go:1000` and `pkg/clipboard/clipboard_test.go:176`. The path-sensitive assertion was at `pkg/tools/registry_test.go:736`.
