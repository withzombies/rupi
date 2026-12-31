# Rupi, Codex CLI and DeepSeek Harness

**Implementation update** · All eight roadmap changes now have implementations and regression coverage. See the [usage guide](../README.md) for the opt-in controls and limits. The tests and comparison below describe the earlier build.

**Fix the interval between accepting a correction and acting on it.** Rupi already offers useful controls over when a message runs. The next improvement is to let a correction stop a pending action before it changes the project.

This historical review predates the [31 December 2026 harness review](harness-roadmap.md) and covers an earlier Rupi release build, including the nine [usability fixes](usability-plan.md). I exercised Rupi with a scripted local model in disposable macOS projects. I compared it with OpenAI’s CLI documentation and source, and DeepSeek’s official open-source `dsh` preview. The upstream comparisons describe capabilities I found in those sources. I did not run competing models or benchmark answer quality.

## Four gaps reproduced in Rupi

### 1. A correction can arrive after the edit it was meant to prevent

**Test.** One reply requested a blocking Bash command followed by a write. In yolo mode I pressed Enter on “Do not write later.txt” while Bash waited. The file was absent at submission. I released Bash. The next model request contained “Wrote 13 bytes” followed by the correction.

**Impact.** A prompt like “hold off on committing” can arrive after the commit. Rupi implements its documented next-step timing, but the acknowledgment gives no indication of outstanding changes. See [batch dispatch](../src/agent.rs) and [message delivery](../src/agent/swarm.rs).

**Change.** Before starting each remaining mutation, check for steering. When a correction is pending, return explicit skipped results for unstarted calls and let the lead reconsider. Keep Tab’s after-answer behavior. Leave already running commands under explicit user control.

### 2. An unrelated command can turn failure into success

**Test.** A scripted model ran `exit 7`, then `pwd`, then answered “done.” The JSON tool records showed failure then success. The final outcome was `completed`, the unresolved list was empty and the process exited zero.

**Impact.** A script can accept a failed build after a successful diagnostic. [Outcome tracking](../src/main.rs) clears failures by agent and tool name, so any successful Bash call can clear an earlier Bash failure.

**Change.** Give failed checks stable IDs. Clear a failure on a verified retry or explicit resolution referencing the failed ID and supporting evidence. Keep the original result in the event stream.

### 3. Launching from a subdirectory changes the agent’s understanding

**Test.** In a fresh Git repository I put a unique marker in root `AGENTS.md`. At the root the model saw the marker and Git status. From `src/` it saw neither. `/context full` only increases the size limit.

**Change.** Offer a repository-root scope with a visible preview of inherited instructions and Git scope. Keep the current directory as the write boundary unless the user changes it. See [project loading](../src/tools.rs) and [Git discovery](../src/tools/git.rs).

### 4. The first useful error can disappear from a long build

**Test.** Bash emitted 60,000 bytes, a unique diagnostic and another 60,000 bytes. Rupi returned 51,055 bytes with a truncation notice. The diagnostic was absent. The [output buffer](../src/tools/shell.rs) retains the beginning and end.

**Change.** Let users opt into a size-limited temporary log with search and range reads. Include a handle in the result. Keep private commands out of model access and delete retained logs on expiry.

## Feature comparison

The table pairs the current Rupi behavior with the closest documented reference. A dash means I did not establish an equivalent. DeepSeek features can depend on the installed plugin set. Links point to the relevant commands or source.

| Workflow | Rupi today | Codex CLI | DeepSeek Harness |
|---|---|---|---|
| Change direction | Enter before the next inference. Tab after the answer. | [Steer active work](https://developers.openai.com/codex/cli/features/) and [queue by session ID](https://developers.openai.com/codex/cli/reference/). | [Loop](https://github.com/deepseek-ai/deepseek-harness/blob/c66d0951286d8351e85186dc50d660ae2703ba4c/packages/core/agent-loop/README.md) records steering in session history. |
| Recover pending work | Pause, edit, remove and resume. Queue lives in memory. | [Queue with resume](https://developers.openai.com/codex/cli/reference/) can target an unloaded session via a server. | [Session log](https://github.com/deepseek-ai/deepseek-harness/blob/c66d0951286d8351e85186dc50d660ae2703ba4c/docs/subsystems/session.md) records accepted messages. Pending draft durability unverified. |
| Explore an alternative | Resume the same journal. No native fork. | [Fork and side conversations](https://github.com/openai/codex/blob/cfbdbdcc4a6308425c91e70d30fca332f1bdd530/codex-rs/tui/src/slash_command.rs). | [Fork from session boundaries](https://github.com/deepseek-ai/deepseek-harness/blob/c66d0951286d8351e85186dc50d660ae2703ba4c/docs/subsystems/session.md). |
| Isolate risky edits | Workers share the workspace. File ownership checks cover cooperating edit tools. | [Managed Git worktrees](https://developers.openai.com/codex/cli/reference/) for new runs or forks. | [Experimental worktree pool](https://github.com/deepseek-ai/deepseek-harness/blob/c66d0951286d8351e85186dc50d660ae2703ba4c/docs/subsystems/worktrees.md) with entry and exit. |
| Review changes | Model can inspect staged and unstaged changes. No turn-specific comparison. | [Diff including untracked files](https://github.com/openai/codex/blob/cfbdbdcc4a6308425c91e70d30fca332f1bdd530/codex-rs/tui/src/slash_command.rs) and [read-only review presets](https://developers.openai.com/codex/cli/features/). | [Turn-start and turn-end comparisons](https://github.com/deepseek-ai/deepseek-harness/blob/c66d0951286d8351e85186dc50d660ae2703ba4c/packages/deliverables/workspace-changes/README.md) with file and line counts. |
| Project rules | Root of launch directory. Included bytes and omitted headings visible. | [Global, project and nested rules](https://developers.openai.com/codex/guides/agents-md/) with overrides. | [Global and project chains](https://github.com/deepseek-ai/deepseek-harness/blob/c66d0951286d8351e85186dc50d660ae2703ba4c/packages/context/agent-instructions/README.md), local overlays and directory refresh. |
| Long sessions | Rough text estimate, warning at 80%, local excerpts with undo between turns. | [Configurable automatic compaction](https://developers.openai.com/codex/config-reference/). | [Pressure and overflow triggers](https://github.com/deepseek-ai/deepseek-harness/blob/c66d0951286d8351e85186dc50d660ae2703ba4c/docs/subsystems/compaction.md), [request meter](https://github.com/deepseek-ai/deepseek-harness/blob/c66d0951286d8351e85186dc50d660ae2703ba4c/docs/subsystems/token-meter.md). |
| Long-running commands | Explicit background launch, live status, deadlines, cancellation and completion notices. | [Resumable execution and stdin](https://developers.openai.com/codex/config-reference/), [terminal list and stop](https://github.com/openai/codex/blob/cfbdbdcc4a6308425c91e70d30fca332f1bdd530/codex-rs/tui/src/slash_command.rs). | [Job-backed Bash](https://github.com/deepseek-ai/deepseek-harness/blob/c66d0951286d8351e85186dc50d660ae2703ba4c/packages/shell/tool-bash/README.md) can return a job ID after a foreground wait expires. |
| Interactive shell state | Fresh Bash per command. No input to a running process. | [Send input to a live process](https://developers.openai.com/codex/config-reference/). | [Optional per-agent shell](https://github.com/deepseek-ai/deepseek-harness/blob/c66d0951286d8351e85186dc50d660ae2703ba4c/packages/shell/tool-bash-persistent/README.md) retains cwd, exports and functions. |
| Oversized output | Bounded beginning and end. No automatic retrieval handle. | — | [Optional spill storage](https://github.com/deepseek-ai/deepseek-harness/blob/c66d0951286d8351e85186dc50d660ae2703ba4c/docs/subsystems/spill.md) returns a locator and retrieval guidance. |
| Worker control | Writable teams, posts, targeted shell kill and inference retry. | [Spawn, message, resume, wait and close](https://developers.openai.com/codex/config-reference/). | [Discover, message, interrupt descendants and wait](https://github.com/deepseek-ai/deepseek-harness/blob/c66d0951286d8351e85186dc50d660ae2703ba4c/packages/subagent/tool-subagent-control/README.md). |
| Find old evidence | Prompt recall, session list and transcript display. | [Search saved chats](https://developers.openai.com/codex/cli/features/). | [Full-text session search](https://github.com/deepseek-ai/deepseek-harness/blob/c66d0951286d8351e85186dc50d660ae2703ba4c/docs/subsystems/session-search.md) can include tool calls and results. |
| Automation | JSON Lines, tool records, outcome and exit codes. Rust SDK. | [Lifecycle events and output schema](https://developers.openai.com/codex/noninteractive/), [app server](https://developers.openai.com/codex/app-server/). | [Typed sessions](https://github.com/deepseek-ai/deepseek-harness/blob/c66d0951286d8351e85186dc50d660ae2703ba4c/docs/subsystems/session.md), [job settlement events](https://github.com/deepseek-ai/deepseek-harness/blob/c66d0951286d8351e85186dc50d660ae2703ba4c/docs/subsystems/jobs.md) and [experimental schedules](https://www.deepseek.com/en/harness/). |
| Extensions | Embedded Rust tools and optional Exa search. | [Skills and plugins](https://developers.openai.com/codex/cli/features/) plus [hooks](https://developers.openai.com/codex/config-reference/). | [Plugin framework](https://github.com/deepseek-ai/deepseek-harness), [MCP](https://github.com/deepseek-ai/deepseek-harness/blob/c66d0951286d8351e85186dc50d660ae2703ba4c/docs/subsystems/mcp.md) and [skills](https://github.com/deepseek-ai/deepseek-harness/blob/c66d0951286d8351e85186dc50d660ae2703ba4c/docs/subsystems/skills.md). |

## What I would build next

**Keep Rupi’s existing defaults.** Enter and Tab serve distinct purposes. Background checks remain visible, user commands can stay private, and users can stop a persistent review by queuing another request. Preserve these behaviors while adding the following controls.

### First release · Make mistakes visible and recoverable

| Priority | Deliverable | Acceptance check |
|---|---|---|
| 1 | Check for corrections before unstarted mutations. | In the two-call fixture, Enter leaves the file absent until the lead reevaluates. Tab lets the original batch finish. Every call ID gets one result. |
| 2 | Link failures to evidence of recovery. | A failed test followed by `pwd` stays failed. Fixing the code and rerunning that test successfully clears the failure. |
| 3 | Add `/changes` for the last turn and a read-only `/review`. | Begin with a dirty file. Show the turn’s additional hunks separately, including new files and shell edits. Flag possible concurrent changes. Review leaves files untouched. |
| 4 | Preview repository scope before inheriting parent rules. | Start under `src/`. Show root and local instructions in order, Git scope and the unchanged write boundary. Never walk above the repository. |

### Next release · Keep long work moving

| Priority | Deliverable | Acceptance check |
|---|---|---|
| 5 | Search large build logs by job ID. | Find the missing middle diagnostic without rerunning the build. Verify retention limits and private-command exclusion. |
| 6 | Recover from input overflow during a run. | With a tiny context window, preserve the task, latest correction, failing check and worker report. Retry inference once without repeating a completed tool. |
| 7 | Add session forks and optional Git worktrees. | Fork a server redesign from the same transcript. Two branches can edit the same path independently. The original dirty checkout stays unchanged. |
| 8 | Add opt-in recovery of queued prompts. | Quit with two waiting prompts. After restart show a paused queue, require explicit resume and never execute an old shell command automatically. |

### How this applies to the async server project

Suppose the working tree already contains a kqueue implementation. You ask Rupi to add console logging while tests run. You then type “don’t commit yet.” The most valuable experience would be to see the commit held, inspect only the logging changes, retrieve a failed HTTP assertion from the middle of the build log and retry that exact check. This workflow exercises priorities 1, 2, 3 and 5 together.

I would defer a plugin marketplace, scheduler and full desktop client. They expand how Rupi can be used, but none would have prevented the four reproduced failures. For extension demand, start with a narrow integration such as a read-only MCP tool and measure whether it replaces repeated manual work.

### Evidence and limits

The tests used Rupi’s release binary, a loopback HTTP fixture, disposable directories and no external model. The steering case used a real terminal and host Bash. These probes demonstrate harness behavior under controlled replies. They establish neither incident frequency nor an advantage in model quality. I did not run the same adverse cases on Codex or DeepSeek, so their entries are design references, not claims that they pass these tests.

Source snapshots include [OpenAI’s CLI command definitions](https://github.com/openai/codex/blob/cfbdbdcc4a6308425c91e70d30fca332f1bdd530/codex-rs/tui/src/slash_command.rs), [DeepSeek Harness source](https://github.com/deepseek-ai/deepseek-harness/tree/c66d0951286d8351e85186dc50d660ae2703ba4c) and [Rupi’s usage guide](../README.md). The [earlier ajent comparison](rupi-vs-ajent.md) predates the nine fixes.
