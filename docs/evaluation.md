# Evaluating a local model

Start with the [live tests](guide.md#testing). They check file ownership, concurrency, direct messages, review decisions and program behavior on disposable projects. The regular test suite uses deterministic models to exercise cancellation, permissions, worker errors and late board messages.

If a model keeps reviewing instead of implementing, [compare a fix with a review of the same bug](prompting.md#check-both-outcomes). This measures first-edit latency and checks whether the resulting regression test catches the original defect.

## Check persistent work

`cargo test --locked --test agent persistent::` checks that a progress report leads to more work in the same turn, a persistent swarm still delivers worker reports and a resting lead wakes for new input. The timing tests use a simulated clock. Run `cargo test --locked --bin rupi persistent_swarm` to check how the lead reassigns idle workers and displays the next round.

For a local model, use a disposable checkout and `rupi --persistent --swarm --max-steps 16`. Send a concrete task and check for a second useful assignment after the first progress report, or a specific reason to continue alone. Without an explicit limit the lead can keep running.

## Check the modes in one conversation

For a quick check without a model, run `cargo test --locked --test http both_dialects_resume`. It drives four CLI launches through both OpenAI and Anthropic fixtures. A planning worker tries to write a file, a swarm worker writes a draft under auto, a reviewer requests a revision and a resumed goal reads it back. The test checks each permission change on the wire and the actual files on disk.

The normal HTTP suite also restarts the CLI with three reproducible seeds, varying project rules, worker limits and access. For a longer check, run `cargo test --locked --test http sustained_restarts -- --ignored`. It compares the actual provider requests across 256 launches on one journal.

In a disposable checkout with a known bug, start `rupi --provider superalloy` and try the following turns. Substitute your own task and test command.

```text
/plan Shipping should be free at 5000 cents. Ask a worker to inspect the tests and plan the smallest fix.
/auto
/reviewed Diagnose the boundary error in one sentence. End the first answer there. On the automatic follow-up, fix it and add a regression. I'll run the tests.
/ask
/goal Run the regression and the full suite. Fix any failures and show the evidence.
```

1. Check the working tree after planning. It should be unchanged. If the lead delegated, the worker also had read-only tools.
2. In reviewed mode, look for **reviewing** and then the next action. Check that the implementation and test changed. Auto grants file writes, so the agent should leave execution to you.
3. Review the proposed Bash command and its deadline. A completed goal includes the model's evidence. Check the actual results, including whether the new test detects the original bug.

For a normal task, omit the request to pause after diagnosis. If the lead finishes on the first pass, the reviewer can stop immediately.

## Measure sustained swarm throughput

On an idle Superalloy server, wrap a real task or the [live writer test](guide.md#testing) with `scripts/swarm-rate`. It reads counters from loopback `/metrics` about once a second. Use `--port` for a local port other than 8080. The recording contains timestamps, token counters and active and queued request counts. Child output goes to its usual destination. The recorder prints its summary to standard error and returns the command's exit status.

```sh
run=$(mktemp -d)
scripts/swarm-rate --record "$run/metrics.json" -- rupi --provider superalloy --access read --swarm -p "Review the independent modules and report issues with evidence."
scripts/swarm-rate --target 400 "$run/metrics.json"
```

The second command works offline. It also accepts a JSON object containing the samples under `metrics` and optional provider totals under `summary.out` (completion tokens) and `summary.sec` (wall seconds). Compare the decoder delta with the lead and workers' provider totals. Server counters include other clients, so discard contaminated runs.

- `whole` includes startup, integration and waits. For `best_10s` and `best_60s`, each sample is a candidate start. The end is the first sample at least that many seconds later. Rates use the actual token difference and elapsed time. A run shorter than the window returns null.
- `sample_seconds_at_target` sums separate sample intervals averaging at least the target. These may be scattered bursts. Check the minute window and the largest sampling gap before reporting sustained rates.
- `mean_active` time-weights the average of adjacent slot readings. An active request can be processing input. `seconds_by_activity` separates intervals showing prefill only, decode only or both. When neither counter moves, any active or queued request at either end counts as waiting. The intervals give approximate device timings.

Report passing checks and time to finish alongside throughput.

## Run a larger swarm

This recipe exports a single Git revision. It leaves local changes alone, omits Git history and keeps the session, activity log and answer outside the agent's workspace. Start in the project with `rupi` on your path.

```sh
run=$(mktemp -d)
mkdir "$run/project"
git rev-parse HEAD > "$run/revision"
git archive "$(cat "$run/revision")" > "$run/source.tar"
tar -xf "$run/source.tar" -C "$run/project"
(
  cd "$run/project" || exit
  rupi --provider superalloy --models
  rupi --sandbox-check
  time rupi --sandbox --provider superalloy --swarm --access yolo \
    --bash-timeout 45 --session-dir "$run/logs" -v \
    -p 'rewrite nginx in c++ using kevent' \
    > "$run/answer.txt" 2> "$run/activity.txt"
)
printf 'Inspect %s\n' "$run"
```

Use a project and prompt that go together. This example assumes an existing C++ server with a missing macOS event backend. Choose a longer timeout for large builds. To run local server tests on macOS, add `--allow-loopback` after reviewing the [network implications](sandbox.md#what-the-os-enforces). On Linux, the server and client must run in the same sandboxed command.

### What to measure

- **Time to useful work.** Note the first assignment, first project edit and first successful integrated build. Distinguish time spent generating arguments from time spent compiling. A Bash deadline only affects the latter.
- **Coordination.** Look for separate owners, messages about the common interface, reports from every worker, and a lead that checks the result. A high worker count alone says little about throughput.
- **Correctness.** Build from a clean copy without generated build directories. Use an independent check the model hasn't seen. For the example server, check the configuration, static files, HEAD, missing paths, proxying, concurrent clients and shutdown. Use the same sandbox or an isolated machine for the generated code.
- **Repeatability.** Give each run a fresh copy of the same revision. Record the model ID, request limits, worker count, effort, timeout and any competing inference load. Change one setting at a time. Count failed runs and manual interventions. Record a resumed run separately.

To compare ordinary delegation with a swarm, omit `--swarm` and keep the prompt unchanged. To isolate the cost of reasoning on a supported model, repeat with `--effort none`. Inspect correctness as well as elapsed time. A passing example project doesn't establish compatibility with all of nginx.

To test a prompt revision at a specific decision, [replay the recorded request](guide.md#replaying-model-requests) from the same checkout with `--session-dir "$run/logs"`. This preserves the original observations and tool results. [Profile the saved session](prompt-eval.md#profile-a-session-offline) to locate changes to the prompt prefix and measure worker overlap. Then [benchmark selected decisions](prompt-eval.md#benchmark-a-set-of-decisions) against the same seeds on Superalloy. Run the complete task again to measure whether the change improves the final outcome.

For a comparison across CLIs, see the [paired local trials](harness-evaluation.md). They include the fixture checks and cache observations for each run.

### Test responsiveness under load

A server can pass every HTTP check on cached files and still block its event loop during slow disk or DNS work. Check the starting source before judging a rewrite. The README may describe an older implementation.

1. In a separate copy of the output, instrument the static file and DNS functions to signal that work has started, then pause for 750 ms. Keep this test change out of the patch you evaluate.
2. Start a static request. Wait for the signal, then time a second connection to `/health`. Check the status and body of both responses. Repeat with a proxied request that triggers DNS resolution.
3. Run each case several times. Compare the health latency with an idle baseline and confirm the slow request is still outstanding when the health check finishes. Use a generous limit, such as half the injected delay. An absent signal means the test missed its target.
4. If a run fails, save the original output. Evaluate a specific repair request on another copy and record the extra time and mode separately.

### Reading a slow run

After ten seconds the TUI shows the longest **model request** in the footer. Open the agents panel with `a` or the swarm board with `b` to check individual workers. With `-v`, the CLI reports elapsed time and received output size every 30 seconds.

The clock includes time waiting for an inference slot. `waiting` means no output has arrived yet. Some providers hold back entire calls, so the counter can stay at zero while the model works. The byte count includes streamed reasoning, text and tool arguments. A running **bash** command takes priority in the footer with its own countdown. Its deadline is independent of the model.

For Superalloy, compare reported completion tokens and elapsed time when experimenting with reasoning controls. The [server's parser test](https://github.com/JMNI-labs/superalloy/blob/04d70e0072b38bc00fb290240e7ef1752495868c/forge/src/frontend/parser.rs#L3899-L3936) shows that a thinking token budget can suppress returned reasoning while processing further tokens. Rupi uses `reasoning_effort` to request a different generation behavior. The `/thinking` switch only affects display.

On NemoChonk, start with the discovered profile for implementation. [Mistral's model card](https://huggingface.co/mistralai/NemoChonk-Nano-95B-A7B-Preview) lists low, high and max effort. Some servers also accept `none`. The automatic Superalloy profile tries that setting in plan mode, including for planning workers. A malformed batch gets a correction at low effort. The server can also explicitly reject `none`, in which case Rupi falls back to low. Use `/effort low` to try a more deliberate plan, then `/effort auto` to restore the profile.

A model can consume the output limit or return thousands of reasoning tokens with no answer or tool call. On a normal coding step, rupi discards that response and retries once if the budget permits. The automatic Superalloy NemoChonk and Qwen profiles turn reasoning off for the retry and return to the usual setting after a usable reply. This keeps the same tool permissions and output budget. An incomplete review also gets a direct retry, with its decision budget raised from 2,048 to 4,096 tokens within the configured ceiling. An explicit effort setting, including `/effort default`, overrides automatic effort choices.

Rupi keeps previous reasoning in the active OpenAI-compatible conversation when the server supplies it, in line with [Mistral's multi-turn guidance](https://docs.mistral.ai/inference/conversations/reasoning#multi-turn-conversations). This consumes context. The SQLite database retains provider reasoning and reported token counts separately. Resume omits the saved reasoning from model input, so a resumed run can behave differently.
