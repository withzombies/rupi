# Rupi harness roadmap

This is the implementation checklist for the 31 December review of Rupi `179c078`, [Qwen Code](https://github.com/QwenLM/qwen-code/tree/2ff815125eca317d3bb9305708af497772c08e43/packages/harness) and [DeepSeek Harness](https://github.com/deepseek-ai/deepseek-harness/tree/c66d0951286d8351e85186dc50d660ae2703ba4c). Keep the small SDK, local inference support, reversible compaction and live worker controls. MCP is deferred.

Work in order. Reproduce each behavior with a failing test, make it pass, then refactor and run the feature matrix. A checked item has regression coverage or a recorded local measurement. The original findings are numbered for traceability.

## 1. Correctness and recovery

- [x] B01 Reject provider error finishes before any call runs, including a complete write followed by a stream error.
- [x] B02 Honor steering before accepting even the initial swarm assignment. Let active workers finish.
- [x] B03 Detect a stale read before overwriting a newer file. Distinguish creates, partial reads and intentional replacements.
- [x] B04 Carry an explicit step budget across assignments for the same worker within a turn. Keep the default 48 steps per assignment for persistent workers.
- [x] B05 Count real content changes. Repeated identical writes across 17 paths must not renew a blocked search.
- [x] B06 Keep failed background IDs after the 64-job detail limit and fail strict automation.
- [x] B07 Report worker failures and terminal assignment IDs in JSON. Make recovery explicit.
- [x] B08 Preserve the request behind “continue” on overflow, without reviving prior authorizations.
- [x] B09 Retain completed work on failed chat turns in memory, including with logging off. Never replay effects.
- [x] B10 Checkpoint delivered corrections before the next inference and deduplicate on resume.
- [x] B11 Include reasoning in context estimates for routes that send it. Keep reasoning out of resumed input. Store provider-supplied reasoning and usage separately in SQLite at the user’s request.
- [x] B12 Preserve pagination through byte clipping, handle long UTF-8 lines and flag incomplete searches.

## 2. Code quality

- [x] Q01 Split the [turn loop](../src/agent/turn.rs) into budget and input checks, inference preparation, reply acceptance, answer handling and tool dispatch. Test transitions independently.
- [x] Q02 Share [operation IDs and outcomes](../src/operations.rs) across the UI, JSON and SQLite. Distinguish an accepted stop, a continuation, an interrupted worker and a background launch. Keep provider IDs separate.
- [x] Q03 Align tool schemas with integer parsing, bounds and validation.
- [x] Q04 Measure history copies, idle workers, UI backlog, snapshots and journal latency. Batch adjacent text and yield to the keyboard during a sustained stream.
- [x] Q05 Keep historical comparisons dated, document new contracts and run installer, CLI, SDK and coding checks.

## 3. Features and experiments

- [x] S01 Save conversations, per-agent reasoning and reported usage in one SQLite database. Preserve offline inspection, queue recovery, concurrent writers, forks and legacy JSONL import. See the [schema](../src/sessions/schema.sql) and [storage guide](guide.md#saved-conversations).
- [x] S02 [Capture and replay inference attempts](guide.md#replaying-model-requests) in send order. Preserve the formatted input, response, retries, timing and agent identity. Compare a replacement system prompt on a local server without running tools.

- [x] F01 Preview and selectively restore file-tool changes with a current-version check. Include canceled work and report conflicts. Avoid attributing shell and editor changes to an agent.
- [x] F02 Track worker assignments, request counts, actual changes and job failures in versioned run outcomes. Cancel an individual assignment without losing completed work.
- [x] F03 Add total request and no-progress allowances, with visible reasons for stopping. Count the lead, workers, reviewers, context retries, compatibility fallbacks, capacity retries and manual restarts.
- [x] F04 Support paused, revised and explicitly resumed objectives. Scope checklists by objective and checkpoint plan changes. Block a completion claim with open goal steps.
- [x] F05 Reduce context proactively. Budget tool batches, make large results retrievable by offset or search and preserve manual undo. Respect no-log sessions.
- [x] F06 Calibrate estimates with provider prompt usage. Exercise compatible transports for normal, failed and incomplete replies.
- [x] F07 Benchmark bounded parallel read batches. Keep ordered results and exclusive barriers around side effects.
- [x] F08 Warn forks about inherited paths, stale reads and HEAD-only state. Offer isolated worker worktrees with explicit integration.
- [x] F09 Discover nested project instructions on access with visible sources and byte limits.
- [x] F10 Load opt-in project skills on demand.
- [x] F11 Offer read-only language-server navigation for large repositories.
- [x] F12 Move a foreground build to the background on request while preserving deadlines.
- [x] F13 Show effective permission scope and support narrow session approvals for repeated checks.
- [x] F14 Add bounded, opt-in page retrieval to verify search excerpts.
- [x] F15 Search across saved sessions without sending journal contents to a model.
- [x] F16a Run [paired local trials](harness-evaluation.md) with all three CLIs on the same server, files, permitted file tools and request limits. Measure final state, repeat actions, false successes, request volume, elapsed time, sampled memory and reported cache reuse.
- [ ] F16b Measure native swarm cancellation, native build-job retention and true cold-server versus warm-server runs across all three products. The shared endpoint stayed online. The runners use process signals and file tools.

Existing features include saved text queues, conversation and worktree forks, turn diffs, repository scope, shell logs, worker affinity and reactive overflow recovery. See the [guide](guide.md) for current behavior.

## What the comparison changed

| Area | Reference ideas | Rupi decision |
| --- | --- | --- |
| Agents and recovery | Qwen task IDs, active goal state and file recovery. DeepSeek worker stops and per-actor file observations. | Treat each turn, assignment and tool result separately. Preserve the named worker's history and require fresh evidence for replacements. |
| Context | Qwen pressure thresholds and aggregate tool limits. DeepSeek retrieval of large outputs and directory guidance. | Keep local undo, bound the next request and load additional evidence only when requested. |
| Tool execution | Parallel inspection slots, exclusive mutations, scoped grants, project skills and symbol navigation. | Batch consecutive independent reads. Additional tools stay out of the default prompt unless enabled or needed. |
| Sessions | Durable input admission, explicit outcomes and searchable history. | Checkpoint corrections before inference. Omit reasoning from ordinary resume. Preserve the actual input for explicit replay. Keep shell logs and file undo history live only. |

### Local evidence

The [agent tests](../tests/agent/reliability.rs), [HTTP and automation tests](../tests/http/reliability.rs), [terminal tests](../src/ui/reliability.rs) and [session tests](../src/sessions/tests.rs) exercise the above decisions. Run the installer and feature matrix with the following commands.

~~~sh
scripts/test-install
scripts/check
cargo test --locked --bin rupi --lib --test agent -- profile_idle_workers profile_local_turn_costs profile_batch_reads profile_sustained_turns --ignored --nocapture --test-threads 1
~~~

On macOS with an unoptimized test build and a scripted model, the median of 40 warm turns reading four independent 1.1 MB files was 10.55 ms with serial dispatch. The first parallel version took 9.65 ms. Moving file hashing outside the shared lock brought the median to 2.86 ms. A later run with cancellation tracking measured 5.31 ms. Timing varies with machine load. The tests assert ordering, permissions and result content without a timing threshold.

A separate fixture with 256 files totaling 10 MiB took 45.6 ms for a snapshot pair. Two hundred SQLite activity checkpoints took 59.9 ms on that run. Twenty copies of a 9.4 MiB transcript took 8.2 ms. The agent now appends in place with cancellation rollback. The UI retains a copy for recovery. Draining 10,000 queued text fragments took 5.2 ms, and 20 renders at 100 × 30 took 43.9 ms. Eight simulated idle workers with 48 replies of 48 KiB each held 18 MiB of text payload, excluding allocator and message overhead. Producing 200 roster summaries took 0.62 ms. These measurements describe the fixtures alone.

The [request replay tests](../tests/http/replay.rs) compare exported bodies with requests seen by a loopback provider, including worker failures, stream truncation and tool calls. In a storage fixture, 100 requests containing the same 40 KiB message and a fork of the recording take less than 64 KiB for shared fragments and request bodies combined. This excludes responses, indexes and SQLite overhead.

### Sustained use

An unoptimized macOS test ran 128 turns with two scripted inferences each. Values are median and 95th percentile in microseconds. The two runs had different starting memory usage.

| Measurement | Before batching | After batching |
| --- | ---: | ---: |
| Submission to first inference | 6,191 / 10,169 | 6,224 / 10,025 |
| Terminal frame | 1,066 / 1,161 | 1,058 / 1,142 |
| SQLite checkpoint | 109 / 183 | 136 / 223 |
| Resident memory at start and end in KiB | 18,992 → 30,528 | 21,520 → 33,008 |

A separate burst of 100,000 adjacent text fragments added 35,168 KiB of resident memory before batching and 2,960 KiB afterward. One UI tick took 22,957 µs and 489 µs respectively. The [channel](../src/ui/bridge/channel.rs) batches at most 2,048 adjacent fragments or 8 KiB per stream, retains arrival timestamps and separates visible output from reasoning. A tick processes at most 256 updates before polling for input. The underlying queue still has no hard memory limit. Interleaved agents and ordinary history growth can have different memory costs.

### Findings from the live trials

The [paired comparison](harness-evaluation.md) exposed an additional recovery bug. An interrupted text follow-up with no recorded tool result stayed in SQLite but disappeared from the model input on a bare `continue`. The [restart regression](../tests/http/sessions.rs) checks the correction reaches the model exactly once. An independent session review exposed completion with an open checklist and stale tasks carried into a new objective. The [agent regressions](../tests/agent/reliability.rs) cover both paths. The [goal checks](../src/agent/goal.rs) also compare reported success against running and failed shell checks. JSON and Goal mode recognize an exact retry or an explicit `supersedes` reference to the failed command. Both require a successful foreground result from the same agent. A [persistent limit](../src/agent/persistent/limit.rs) must match an affirmative instruction. The tests include “Do not stop after one test”, quoted examples, numeric project names and direct steering. These findings are additional to B01–B12.
