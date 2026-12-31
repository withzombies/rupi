# Compare worker scheduling on a fixed plan

This experiment asks whether starting dependent work on completion helps coding tasks. A dispatcher uses ordinary Rupi workers, the local Superalloy provider and a recorded plan. It takes the model's planning time and the lead's decisions out of each comparison. The model still chooses every worker action. The normal CLI and interactive modes are unchanged.

| Trial | Worker tools | When the next assignment starts |
|---|---|---|
| `board` | Swarm tools including posts and the board | As soon as a slot is available |
| `direct` | Ordinary background workers | As soon as a slot is available |
| `workflow` | Ordinary background workers | When all declared prerequisites have finished successfully and a slot is available |
| `hybrid` | Swarm workers with the board | Same prerequisites and slot rules as workflow |

Compare `direct` to `workflow` or `board` to `hybrid` to isolate dependency scheduling. Comparing the board with ordinary workers also changes their prompts and tool lists. In all four trials, the dispatcher listens for completion events. It does not ask the model to poll. A regular swarm with a model directing work can revise the plan, integrate changes or create additional tasks. Measure that separately.

## Test whether the lead can plan the work

Use `scripts/workflow-probe` from the recorded project's directory. Choose a post-inspection launch that offered the lead only `subagent`. Pass the same request number, session and seed to each variant. The tool keeps the inspection, user request, permissions and limits. It expands the recorded request offline by default. With `--live` it sends one planning request to local Superalloy and reports the proposed jobs without executing them.

```sh
RUPI="$HOME/src/rupi"
SESSION=your_recording_id
REQUEST=2
"$RUPI/scripts/workflow-probe" --session "$SESSION" --request "$REQUEST" --variant deps
for variant in control deps owners interfaces; do
  "$RUPI/scripts/workflow-probe" --session "$SESSION" --request "$REQUEST" \
    --variant "$variant" --seed 941 --live
done
```

| Variant | Launch request |
|---|---|
| `control` | Recorded prompt and schema |
| `scheduled` | Add workflow fields to the original launch, including older post-inspection prompts. Keep the original tool responses and user messages. |
| `deps` | Workflow directions with optional `after` |
| `owners` | Required arrays for prerequisites and owned paths |
| `interfaces` | Same as owners, plus shared interface ownership and a final integration check |

To isolate Superalloy launch time on Qwen, keep the same recorded assignment request, variant, and seed. Compare the default `--launch-format recorded` with `direct` (disable thinking), `arguments` (also ask for bare JSON arguments to the named tool), and `schema` (also constrain generation to the advertised function parameters). The last two use a buffered response so Superalloy can convert a complete object into a tool call. Compare elapsed time to a valid batch and its ready job count. Buffered requests have no stream-based time to first token. These options only affect the probe.

Use `--out FILE` with a live run to retain the proposed tool arguments and measurements in a new private file. The proposal can contain private project details. It is separate from the execution plan. Check it manually for scope, task quality, overlapping responsibilities and user limits. Select the original assignment request even if the model attempted an obsolete tool.

The score counts named jobs, independent roots, declared dependency edges, malformed assignments and repeated output paths. An author here means the proposed output list is nonempty. Variants without output declarations show null for author and file counts. The checker cannot establish that two paths refer to different files, that an API is compatible, or that a worker will make an edit. Use the worker trials to measure actual delivery.

## Export the plan

From the project where Rupi ran, find lead requests that assigned independent work. Select the same user goal throughout. Choose a fresh name for each task. An idle worker's earlier context is unavailable here, so the exporter rejects `reuse_for` and duplicate names. A recorded tool call is a proposal. Check it against the original launch result.

```sh
RUPI="$HOME/src/rupi"
SESSION=your_recording_id
mkdir -p "$RUPI/target"
TRIAL=$(mktemp -d "$RUPI/target/workflow.XXXXXXXX")
"$RUPI/scripts/prompt-eval" --session "$SESSION" --agent lead --tool subagent --details
"$RUPI/scripts/workflow-plan" --session "$SESSION" --out "$TRIAL/plan.json" \
  2 37 --after parser-tests=parser --after docs=parser,parser-tests
```

Use the request numbers and names from your own recording. Both commands support `--session-dir DIR`. Export reads SQLite offline, retains the complete task and shared instructions, and creates a private file. It never runs a recorded command. Check for scope changes, obsolete instructions, absolute paths and references to coordination tools. Apply any edits to the same file for all four trials. Keep the file outside the projects being tested.

Each task can name prerequisites in `after`. A task can appear before its prerequisites in the file. A failed or cancelled assignment skips its descendants. Unrelated work continues. A successor receives the first 1,600 bytes of each prerequisite's final answer as evidence. Completion means that the worker returned a report. It does not certify that a file exists or a test passed.

Recorded `--workflow` calls export their existing dependencies. The exporter includes owned files in the task, matches each input to its producer in that call and refuses ambiguous or missing producers. For a task waiting on two files from one worker, the exported handoff can look like `"after_write": {"parser": {"files": ["types.rs", "parser.rs"], "report": false}}`. Both files must change. If the recorded assignment also named that producer in `after`, the exporter sets `report` to true so the task waits for its return as well. Use `--after` for assignments that have no recorded prerequisites.

### Test an earlier handoff

For a separate workflow trial, add `after_write` to a task whose input is a new file. The example below lets an API author keep working on the implementation while another worker starts tests against the header.

```json
{
  "name": "tests",
  "task": "Write tests against the public parser interface.",
  "after": ["parser"],
  "after_write": {"parser": "src/parser.hpp"}
}
```

Each entry names a prerequisite in `after` and one exact project-relative path. The dispatcher observes the first successful change by that author. A read, an unchanged write, a different author's change or a report alone cannot release the task. A missing change on return skips the waiting task. Other prerequisites still require completion. The author can still change the file or fail later. Work already in progress continues. Use a final integration task that waits for both complete reports and validate the result independently.

The board and direct controls ignore both kinds of dependency. Use a copy of the same plan without `after_write` for the completion-only workflow.

### Measure repeated reads

Add an optional top-level array such as `"observe_reads": ["src/parser.hpp", "tests/parser.cpp"]` to the plan. This records successful read calls, tool result bytes and distinct reader names by array index. It does not load those files or change worker instructions. `read_bytes` includes all successful read results. The counters omit the paths and file contents. A missing index means no successful read matched that path.

To test shared context, compare the same plan with and without a launch-time copy of a common input in the shared instructions. Mark it as reference material and have authors check the actual files before editing. Compare total server prefill, time to a verified change and the number of workers that still needed to read the file. Tool result bytes alone exclude the cost of the larger starting prompt.

### Compare worker startup settings

For a matched pair, leave the assignments and project snapshot unchanged. Set one of these optional top-level fields on a copy of the plan.

- `"workers": 8` limits the number of concurrent workers without dropping tasks. The trial caps this value at the discovered worker limit and records the effective count.
- `"prefill_ms": 0` releases the first shared batch immediately. A positive value bounds how long peers wait for the first worker to start streaming before they send their requests. Omit this field to use the provider default.
- `"prefer_direct": true` asks the automatic model profile for a direct response on worker calls. Model adapters may ignore this hint. Explicit reasoning settings take priority.

The runner records both options and the elapsed time from each worker's start to its first visible text, reasoning or tool preparation event in `counts.startup`. A worker without such an event has no entry. Report missing observations alongside latency percentiles. Use server counters to include the prefill cost, and compare effective edits and test results before adopting a setting.

## Run one trial

Use a fresh disposable copy of the same starting tree for each run. Workers have permission to edit its files. They cannot run shell commands. Use separate source and test copies when checking results. The example below assumes a source snapshot at `$TRIAL/start`.

```sh
cd "$RUPI"
MODE=workflow
cp -R "$TRIAL/start" "$TRIAL/$MODE"
RUPI_DISPOSABLE_PROJECT="$TRIAL/$MODE" \
RUPI_WORKFLOW_MODE="$MODE" \
RUPI_WORKFLOW_PLAN="$TRIAL/plan.json" \
RUPI_WORKFLOW_SECONDS=1500 \
  cargo test --locked --release --test live workflow::superalloy_workflow_trial \
  -- --exact --ignored --nocapture --test-threads=1
```

The runner uses the model's worker limit, 24 steps per agent and a wall limit of 540 seconds unless overridden. Run one trial at a time. Keep other traffic off the server when comparing rates.

## Measure aggregate throughput

Use `scripts/swarm-rate --record samples.json -- COMMAND` around a local run. Only this trial should use the server during sampling. Pass the resulting JSON back to `scripts/swarm-rate samples.json` to score it offline. The default target is 400 output tokens/s.

- `whole` includes launch, prefill and drain. `best_60s` uses a full minute or longer. `rolling_minutes` samples minute windows on a ten-second grid and counts those meeting the target. `busy_minutes` includes only windows averaging at least 24 active requests.
- `by_active_requests` groups sample intervals by the active request count at both ends. Intervals with different counts go into `transition`. Read the elapsed seconds alongside each rate. Counters cannot show changes in occupancy between samples.
- `tps` includes stalls and prompt processing. `decode_only_tps` counts only intervals with output and no prefill. The latter helps estimate how much prefill costs for a given team size.

## Score results

The `WORKFLOW` JSON line includes launch and finish times, the first effective edit, edits by worker, failed reads, repeated inspections, skipped assignments, unfinished tasks and token usage. Duplicates count calls with the same tool and arguments from a different worker than the first caller. A test run that reaches its wall limit still returns partial measurements. Inspect `timed_out`, `complete`, `active` and `skipped` before drawing conclusions.

Compare time to a usable change. Check compilation and behavior against the same frozen tests for each copy. Score generated tests separately. An early edit, a full queue or a high token rate alone cannot establish correctness.
