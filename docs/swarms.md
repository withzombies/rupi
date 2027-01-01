# Coordinating a swarm

Use **Chat** for independent assignments. The lead can start one or more named workers with `subagent` and immediately continue its own work or launch more workers up to the concurrency limit. Each worker gets its own conversation and the same file and shell permissions as the lead. Plan mode keeps everyone read-only.

Workers report directly to the lead. A completion or failure wakes a waiting lead. Results that arrive during a model request are included once before the next request. The lead can use `wait_for_workers` to wait for the next result without polling. Rupi collects outstanding reports before accepting a final answer. Cancelling the turn also stops its workers.

Use **`/swarm`** when agents need to coordinate on a shared message board. For example, one worker can implement a compiler backend while a second builds a conformance suite against the same public interface. The lead can wire up the build and run integration checks while both workers run.

```text
/swarm Implement the missing backend using the existing interface. Give implementation and conformance tests separate owners. Keep build integration and verification with the lead.
```

In both modes, the lead can put common instructions in the optional `shared` field of a `subagent` call. Each worker receives those instructions followed by its own assignment. For example, the lead can specify a public API constraint once, then give each worker a project-relative filename and the behavior it owns. Each new batch sets its own instructions. Reassigned workers keep their earlier conversation.

## Schedule dependent work

Start with `rupi --workflow` when one worker needs another's changes or findings. This enables a swarm in a shared workspace. It combines with `--persistent`. In the coding library, set `agent.workflow = true` and run in `Mode::Swarm` or `Mode::PersistentSwarm`. Ordinary chat and `--swarm` keep their existing scheduling.

```sh
rupi --workflow --persistent -p "Implement the parser and its API tests. Publish the public interface first. Check the combined result."
```

The lead can submit a single `subagent` call like this one. It chooses the actual assignments, so a workflow may also consist entirely of independent tasks.

```json
{
  "tasks": [
    {"name": "parser", "task": "Implement parse and publish its signature first.", "outputs": ["src/parser.rs"]},
    {"name": "cases", "task": "Add valid and invalid input tests.", "inputs": ["src/parser.rs"], "outputs": ["tests/parser.rs"]},
    {"name": "check", "task": "Check the combined behavior and report gaps.", "after": ["parser", "cases"]}
  ]
}
```

- **Outputs** assign each project-relative file to one writer. Rupi checks file-tool writes and edits against those reservations. Shell commands and external processes can still change files.
- **Inputs** name files declared by other authors in the same call. The worker becomes eligible when each author first changes the named file with a successful `write` or `edit`. Simply reading an existing file, rewriting identical content or running a shell command does not trigger a handoff. Omit existing inputs that are already usable. A file can change again after the handoff.
- **After** waits for the named workers in the same call to return normally and appends a short excerpt of each report. The worker checks both conditions if you supply both fields. Reports can describe unfinished work. The lead must verify integration. Read-only workflows support report dependencies only.

The roster lists waiting workers separately. They take no model stream until ready and start as soon as a slot is available. Each batch and the waiting queue are bounded by the worker limit. Use exact worker names to resume an idle conversation in a dependency batch. Use `reuse_for` in a separate independent batch. If a follow-up declares outputs without any dependencies, Rupi accepts a redundant `reuse_for` only when the named worker is the file’s idle editor. The output owner stays the same.

Rupi rejects cycles, missing producers and duplicate output owners before starting the batch. If a worker fails, is cancelled or returns without making a required change, Rupi reports which dependent tasks it skipped. Unrelated work and consumers already released by a file change continue. The queue lives for this turn. Separate worker worktrees cannot share a file handoff.

See [the comparison harness](workflow-experiment.md) to replay assignments from a recorded session and compare handoff timing with direct launches.

## What happens on a turn

For swarms, persistent swarms and workflows, the assignment prompt asks the lead to check the split once for missed requirements, dependencies and overlapping ownership. Workers cannot see the lead’s conversation, so the lead should pass along exact interfaces and acceptance criteria. This adds no separate review call or approval step.

1. **Find the interface.** In an existing project the lead gets a bounded list of visible filenames and one opportunity to inspect relevant files. Rupi asks it to identify the requested outcomes, constraints and acceptance checks against the code and nearby tests. Empty projects go straight to delegation.
2. **Assign work.** The lead chooses a team size from one worker up to the configured limit and calls `subagent` with named tasks. For changes, Rupi asks the lead to start independent implementation and regression tests while other workers investigate blockers. Each author inspects their own files. You can specify the split or request a review without edits. The call returns immediately. Workers share the project and keep separate transcripts. Each worker gets its own assignment and a snapshot of active and idle names. The board shows current tasks and progress. Only the lead can start workers.
3. **Work together.** The lead regains its ordinary tools, including `read`, `write`, `edit`, `bash` and `web_search` when enabled. It can publish decisions, inspect progress, work on its own files, and assign additional tasks when slots open. When the team has spare capacity, launch results and board updates remind the lead to reuse idle owners or delegate remaining work. The lead can still wait immediately for a dependency. Workers can contact peers directly.
4. **Collect reports.** Each worker saves its last step for a report, including any unfinished work. A failed assignment shows `!` in the roster and sends a failure report to the lead. Reusing an idle name for a follow-up restores that worker's successful context within this turn. Failed requests with incomplete tool exchanges are discarded.
5. **Integrate.** An early final answer cannot finish a swarm while a worker is active or a post is unread. Near the step limit the lead stops launching jobs and waits for active workers to finish within their own budgets. It reserves the last eighth of its steps, between one and six, for integration and reporting.

Inspection and assignment use different tools. Some local models answer the inspection request with text saying they cannot start workers. Rupi discards that reply and switches to the assignment tool. When the budget permits, the lead can retry once if it returns only text or unavailable tools. It also gets one chance to correct a rejected assignment batch, such as two workers with the same name. A second failure of either kind ends the run with a launch error.

The `subagent` tool takes a `tasks` array of `{name, task}` objects and optional `shared` instructions. Some models send a single task directly. Rupi accepts that form with the same fields, worker limits and permissions.

Use unique worker names of up to 48 ASCII letters, digits, hyphens or underscores. Rupi reserves `lead`, `review`, `you` and `all`. If a swarm call uses the literal name `review`, Rupi can rename it to `batch-review` and update its `after` references in that call. Spaces in a new label such as `response review` become hyphens. Use the name in the launch result for posts and follow-ups. If a correction would collide with another name in the batch or an existing worker, Rupi rejects the batch before starting any of its tasks.

For swarm follow-ups, the lead's roster shows up to six recent project files alongside the idle workers who edited or read them. The lead can reuse the name directly or add `reuse_for` to a task. For example, this assignment goes to the available editor of `src/http.rs`, then an available reader if there is no idle editor. If neither is available, Rupi uses `http-fix`. When the names differ, the launch result shows the requested name followed by the running worker, such as `http-fix → transport`. Send posts to `transport`.

```json
{"tasks":[{"name":"http-fix","reuse_for":"src/http.rs","task":"Fix the empty header case and run the focused test."}]}
```

The roster is a short preview. Routing tracks up to six edited files and six reads per worker, with a team-wide limit of six of each per configured slot. If the latest reader is busy, another idle reader can take the follow-up. Workers that have used their full step budget for the turn leave the idle list. Naming one explicitly still returns a step-limit error.

For an independent check, the lead can use a fresh name and omit `reuse_for`. File matches come from successful `read`, `edit` and `write` calls within this turn. They never grant write access or bypass file ownership. If two assignments would start the same worker, Rupi asks the lead to group the tasks before any start.

A swarm ends with its turn. The board is shared in memory. Saved sessions retain the transcript and completed board. Processes end when the turn stops. Restarting a session never spins up old jobs.

During a run, the status line shows active workers out of all named workers this turn. On a phone, `1/3w !1` means one of three workers is active and one failed its latest assignment. Press **Ctrl-O** then **1** to see who needs help. Reassigning a failed worker clears its failure marker.

The harness enforces delegation, file ownership for edits and writes, and waiting for worker reports. The model chooses what to build and how to test it. Describe important behavior to preserve in the request and check it independently. For example, [a slow dependency can reveal a regression](evaluation.md#test-responsiveness-under-load) even when all existing tests pass.

The first successful `write` or `edit` to a project file in each assignment wakes the lead with a **[Progress]** post. The lead can check integration while the worker continues. Private scratch files don't trigger a post. If an assignment fails, the report includes up to six changed paths from file tools and the last Bash command's result when available. The lead still needs to verify the files and run any missing checks.

For workers with file access but no shell, Rupi immediately reopens a file after a successful `write` and compares every byte with the submitted contents. The result tells the worker whether they matched at that moment. If the file differs or the comparison fails, the worker is asked to inspect it. Explicit reads still run. This check says nothing about whether the code works or tests pass.

At the step limit, Rupi asks the lead to cover the whole turn. It includes up to six paths from successful team writes and edits. A later edit can change or undo the work, so the lead still needs to check the final diff. The instruction applies only to the reporting step. A reassigned worker starts with its usual tools.

Once all workers have finished and the lead enters integration, Rupi can omit earlier activity and capacity lines from its own board updates for this turn. It does this when those lines total at least 4 KiB. All posts, task assignments, checks, errors and user messages remain visible. The saved conversation retains the original updates.

After project edits, a worker or lead may have read hundreds of kilobytes by its last step. For that report alone, Rupi can drop previous reasoning and preview the beginning and end of long file inspection results when doing so saves at least 64 KiB. The report keeps every tool call, shell result, error and message from the team. Follow-up assignments still use the full conversation.

If the lead's final reporting request at the step limit fails, comes back empty or tries to run more tools, rupi marks the swarm **incomplete**. It lists up to six changed paths, the last Bash result and up to six open tasks from the run. The CLI exits with an error. The saved conversation includes completed work and the board, so you can resume with `-c` to check the result.

## Send a message

Type and press Enter to send a user message directly to the lead. This wakes a lead waiting on the board. Workers do not receive a copy. Press Tab instead to queue a separate turn after the lead finishes integrating the team’s work. Use `/post` for the board.

```text
/post Use the existing Config type and leave the public CLI unchanged.
/post @tests Add an empty-input regression.
/post @lead Check the release build before reporting.
```

Rupi asks agents to keep updates under 4 KiB. Longer model updates are delivered in full, in chunks of up to 32 KiB, using the same paging as worker reports. Each part keeps the original recipient.

The lead sees every message, including direct messages. Each worker sees broadcasts and messages addressed to it. Posts are delivered between model steps. An in-flight generation or build can take time to finish before the recipient reacts. To stop a build immediately, use `/kill NAME`.

You can still message a worker after it finishes. The lead sees your message at its next step. The worker reads it if the lead reassigns it during the same turn. Posting alone leaves the worker idle. To request another pass, ask `@lead` to reassign it. Rupi rejects unknown names so a typo cannot turn a direct message into a broadcast.

When an agent is waiting for posts, Activity shows the time remaining. The lead can wait up to 120 seconds per check and a worker can wait up to 30 seconds. The journal records the wait separately from model activity. A message wakes its recipient early.

A worker checking the board also gets a short recap of its last four direct messages when space permits. The first check after automatic delivery returns immediately. Further waits block for new messages. This lets a worker find an earlier decision even after a newer instruction arrives.

If an update arrives while a worker uses its last step to report, the lead gets the worker's report and a warning about the unhandled update. When the lead reaches its own last step, the board delivers queued messages and closes to new posts. Send any remaining requests as a new turn.

## Inspect activity

Open **Ctrl-O** or `/activity` to see a list beside a reader. Below 80 columns, press **Enter** on an item to read it. **Ctrl-O** returns you to the draft and reopens the last tab next time.

| Key | Action |
| --- | --- |
| 1 / 2 / 3 | Agents, Jobs or Board |
| Tab / Shift-Tab or ← / → | Switch tabs |
| ↑ / ↓ or j / k | Select an item or scroll the expanded reader |
| Enter or z | Expand or collapse the reader |
| PgUp / PgDn, Home / End | Scroll, jump to the start or follow the latest output |
| f | Pause or resume following |
| m | Message a swarm member from Agents or reply to a Board post |
| p, [ / ] | Cycle participant filters on the Board or jump between posts |
| o | Open the selected post's author in Agents |
| c | Select transcript text in Agents or copy a Board message |
| r / x | Retry the selected model request in Agents or stop the selected shell in Jobs. Confirm with y. |
| Esc / q | Back one level or close Activity |

**Board** distinguishes a voluntary **Update**, the automatic **First edit** notice and the final **Report**. Workers are prompted to share blockers, decisions, failed approaches and handoffs when they affect someone else's next step. A read-only inspection may produce just a report. Pausing the reader leaves message delivery running. Restored posts are labeled **Saved** because the journal doesn't distinguish their origin.

**Jobs** shows foreground commands alongside running and retained background jobs. Private `!!` output stays local. Viewing a job leaves its completion notification available. Use `/jobs #1` for an inline result.

**Agents** follows the latest lines by default. Scroll up to pause and press **End** to catch up. If an inference stalls, `/retry NAME` drops that pending response and resends the same conversation and tool definitions. The automatic NemoChonk profile requests a direct answer for that attempt. A partial file write cannot run. New posts still arrive between steps. Use `/kill NAME` for a running Bash command.

Agent transcripts show tool summaries and diagnostics for the current turn. While a model is generating a large tool call, **preparing write** shows the argument size so far. The selected agent's latest edit or write lines appear as it streams. A file changes only after the provider finishes the call, the arguments validate and the current policy permits it.

The board keeps the last swarm's posts when you switch to another task. If the author's transcript is unavailable, **o** expands the selected post. A new swarm starts with a fresh board.

## How persistent swarms stay active

Use `/persistent-swarm TASK` or `rupi --persistent --swarm "TASK"` for ongoing teamwork. The lead can give available workers new assignments as reports arrive. Reusing a name keeps the worker's earlier conversation. The board and permissions stay in effect across rounds.

To pick up a finished run, open `rupi --resume ID` and send `/persistent-swarm continue`. You can also start in one command with `rupi --resume ID --persistent --swarm "Continue from the last report"`. The lead sees the saved conversation. The new turn starts with a fresh board and workers. Opening a saved conversation alone leaves the team idle.

If assignments keep finishing without a successful file edit, **Checking progress** shows the count. The [progress check](prompting.md#how-the-prompts-work) asks the lead to turn existing findings into a fix and a regression test when you've requested changes. After an edit, it gives the team time to verify the change and checks again if new reviews keep piling up. Shell commands can also change files, so the lead still needs to check the project. Read-only access disables this check.

An idle roster gives the lead time to integrate the last round. After a progress report or four lead-only work steps, Rupi shows **Planning the next swarm assignments**. The lead first checks whether the verified results meet an explicit stopping condition you gave it. Otherwise it can assign independent work or call `continue_solo` for a serial task. The footer says **lead assigning** during this decision. The reason for continuing alone appears in the transcript and session journal. This leaves room for another four work steps before Rupi checks again.

When the lead asks to stop on a blocker, [persistent mode](guide.md#keep-improving-a-project) checks for independent work. **Next** shows the direction in chat and the lead's activity. The lead can reuse idle workers on the same board. A worker's new file change renews the search even when the lead only coordinates. An explicit user limit takes priority.

While assigning, the lead can post verified results to the board, update the plan, ask a question, wait for an external event or stop at an explicit user limit. Posting and updating the plan leave the next assignment decision open. Corrections, queued chat and the last steps reserved for integration and reporting take priority over a fresh assignment.

The assignment step temporarily hides the lead's file and shell tools. To verify a blocker, the lead can use `continue_solo` to get its usual tools back. If it tries to declare a blocker during assignment, Rupi returns it to those tools to reassess within the same permissions. A regular `/swarm` turn can end once the task is verified.

## How much parallelism?

Use `/cancel NAME` to stop one active swarm assignment. Other workers keep running. Completed edits remain visible and the lead gets a failure report.

For parallel experiments, `--worker-worktrees` creates a branch and checkout under `.agents/worktrees` for each worker name. Worktrees start from HEAD, exclude uncommitted parent edits and reuse the same checkout for follow-ups within a turn. Workers receive the checkout’s own instructions and no extra directory grants. Host Bash retains OS access. Use `--sandbox` for command isolation.

Workers report their checkout paths. Inspect each with `git -C PATH status --short` and `git -C PATH diff`. Review untracked files separately. To integrate selected work, commit it in that checkout and cherry-pick the commit in the primary checkout when authorized. Rupi leaves these branches and worktrees in place for review. A passing test in a worker checkout covers only that checkout.

Rupi defaults to eight active workers. For NemoChonk and Qwen4-35B-A3B on Superalloy’s OpenAI-compatible API, Rupi uses the advertised stream count minus one for the lead, with a minimum of one worker and a maximum of 31. A single stream serves the worker and lead in turn. Without capacity information, the default stays at eight. Check `rupi --provider superalloy --models` for the detected limit.

The lead sees the effective worker limit during the first inspection, at launch, on a retry and when a persistent swarm regroups. With 32 NemoChonk streams it sees “You have 31 workers.” Pass `--workers 12` and it sees “You have 12 workers.” For broad work, the lead should identify independently testable outcomes and use as many workers as can contribute in parallel. It can start the smallest complete behavior now and keep other outcomes on the checklist for later batches. Each file and check should have one owner.

For implementation requests, the lead is prompted to put most workers on code and runnable tests. Reviewers can investigate separate risks at the same time. The lead handles repository-wide checks by default. Workers can inspect individual patches with `git_diff` and a project-relative `path` when the project is the repository root. Review-only requests still ask workers for findings without edits.

When a launch leaves capacity, the result tells the lead how many more workers it can start. For example, starting five of 31 leaves room for 26. The lead can assign other independent tasks before waiting. It can also leave slots free for narrow work, dependent steps or a smaller team requested by the user.

`--workers` overrides the active worker limit. The lead is separate. The `subagent` schema shows the configured limit throughout the work phase. Launch results, board updates and direct reports tell the lead how many slots are free. Rupi checks the entire batch against actual capacity before starting anyone. If the batch is too large, the lead can reduce it or wait for a worker to finish.

An advertised `max_concurrency` limits simultaneous HTTP streams for the selected model, shared across the lead and workers. A slot stays occupied through the response body. If an engine advertises two slots and you start eight workers, the other requests queue. Rupi retries explicit 429, 503 and 529 rejections at most twice. Interrupted streams never dispatch partial calls.

On streaming Superalloy, one worker can start first so the server can [cache the shared input](prompting.md#keeping-a-reusable-request-prefix). The lead keeps working. Other workers start on the first worker’s first output, failure or cancellation, or when the time limit expires.

| Profile | Shared input | Minimum workers and streams | Maximum head start |
|---|---|---:|---:|
| Qwen4-35B-A3B | Project reference or common batch instructions | 2 | 2 seconds |
| NemoChonk | Project reference | 4 | 4 seconds |
| NemoChonk | Common batch instructions alone | 8 | 2 seconds |

On NemoChonk with a project reference, each batch of newly ready workers can get this head start, including workers released together by a workflow dependency. New assignments may have different shared instructions and a different roster. Workers resuming an existing conversation start immediately and do not count toward the minimum. Each batch has its own deadline, so one batch can start while another is still waiting.

For Qwen and for NemoChonk with only common batch instructions, the head start applies to the opening batch only. Separate worktrees and batches without shared input skip this wait. Rupi uses a real assignment to start the cache and sends no extra model request.

The coding agent checks the complete batch for JSON object arguments, nonempty tool names and unique call IDs before dispatch. If the reply is malformed, it discards the batch and requests a correction once when a step is available. Individual tools still check their own parameters and permissions. A tool error doesn't undo earlier work.

A regular swarm defaults to 48 steps per agent. With `--persistent --swarm` or `/persistent-swarm TASK`, the lead continues after its first report. Each persistent worker gets a fresh default allowance of 48 steps per assignment. An explicit `--max-steps` applies across all assignments for a given name during a turn, including follow-ups. The lead has its own limit. `--max-requests` adds a shared turn budget. A swarm needs at least two lead steps to launch and collect reports. The preliminary inspection needs a third step. Leave room for integration and retries on real projects.

The lead requests at most 1,024 output tokens for inspection. For assignments it requests up to 2,048 tokens, or 4,096 when the worker limit exceeds 16. If a response hits its limit, one retry can double that request within your configured ceiling. If inspection still runs out of room, the lead moves on with the file list and conversation. On an assignment cutoff, the retry asks for a short batch of independent work. The lead can add dependencies in subsequent batches. If scope is unclear, it can delegate a check of the project constraints. No partial calls run. Implementation uses the normal output budget.

The lead's `board` tool can wait up to 120 seconds and wakes on posts. Workers can wait up to 30 seconds for a dependency. When the lead starts waiting for final reports, each active worker gets one notice in its conversation. Its system prompt, tools and remaining steps stay the same until its own reporting step. After repeated empty polls the lead pauses between requests, with an immediate wake-up on a message. This preserves inference time for actual work. A long worker assignment can still take many minutes. Open `/agents` to see which tool it last used.

The footer sums output tokens across the team and divides by elapsed turn time, including tool waits. A tilde marks estimates at roughly one token per four bytes. Use wall-clock time and passing checks to compare runs. A high aggregate rate can coexist with slow completion of one large file.

### What is shared?

| Shared | Private |
| --- | --- |
| Active project, explicit file grants, live approvals and shell defaults | Each worker's conversation and shell scratch space |
| Team board and task list | Fresh home directory per shell with `--sandbox` |
| Model endpoint, inference slots and enabled web search | A worker's individual tool results until it reports or posts |

Workers still perform every permitted inspection against the current workspace. For results of at least 512 bytes, the model can receive a short confirmation when a fresh line read matches a visible write, read or project reference, or when the same `ls`, `find` or `grep` returns identical output. If the first read matches an entire visible project excerpt, the model gets the remaining text starting at the first line that was cut or omitted. The full result stays in the worker's history and observer events. Explicit paging, errors and partial results stay visible. Use `read` with `byte_offset: 0` for exact bytes, including line endings.

The first successful `write` or `edit` reserves a file for its author until the team is idle. A worker that read an older version cannot blindly replace a sibling's work.

The lead can integrate a finished worker's changes while others are still busy. Once the author is idle, the lead can `read` the file again and make a targeted `edit`. A successful edit transfers the reservation to the lead. A full `write` stays blocked during the handoff. A new assignment invalidates earlier reads for this purpose.

Keep sources and tests in the active project so teammates can read and run them. File tools reject a worker's private shell scratch directory. Shell commands and independent rupi processes have no shared reservation system. Assign separate source files and use distinct build directories. For Rust workspaces, [give each worker its own Cargo target directory](sandbox.md#parallel-cargo-tests).

## Why this design

[Letta's architecture comparison](https://www.letta.com/blog/studying-swarm-architectures/) found strong results for message boards and dynamic workflows on its tested tasks. Rupi keeps one lead for user interaction while letting workers exchange decisions directly. [Letta's swarm harness experiments](https://www.letta.com/blog/swarm-harness/) also show why workload and budget matter when comparing a swarm with one agent.

[Anthropic's multi-agent research system](https://www.anthropic.com/engineering/multi-agent-research-system) emphasizes clear assignments and division of effort. The [ParallACT shared-codebase study](https://arxiv.org/abs/2611.00314) shows that messaging alone leaves integration problems. Rupi combines a short assignment, file ownership, and a final check by the lead. [Research on scaling coding teams](https://arxiv.org/abs/2610.17471) is another reason to start with a small team and measure the result.

For programmatic control, see [the single-step research example](../examples/research.rs). For executable examples of concurrency and recovery, see [agent tests](../tests/agent/main.rs) and [HTTP tests](../tests/http/main.rs).
