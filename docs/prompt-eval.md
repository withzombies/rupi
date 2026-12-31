# Compare a decision from a saved run

Use [`scripts/prompt-eval`](../scripts/prompt-eval) to find what a lead or
worker actually requested, then change one prompt and compare the next actions
on local Superalloy. The helper reads Rupi's SQLite database in read-only
mode. It never resumes the session or runs a model's proposed tools.

Each invocation reads one consistent snapshot, even if workers are still
writing. On systems where SQLite cannot open a closed recording read-only
after its write-ahead log is removed, the helper makes a private temporary
copy of the database. It discards the copy if the source changes during the
copy and removes it before any model request.

## Find a decision offline

Use Python 3.9 or newer. The script uses only the standard library. Run it in
the same project where Rupi recorded the conversation. Set `RUPI` to your Rupi
checkout.

```sh
RUPI="$HOME/src/rupi"
"$RUPI/scripts/prompt-eval" --agent lead --tool finish_persistent
```

This defaults to the latest SQLite session for that project. It reads the
captured replies, so a tool name in a prompt, an earlier tool result or
ordinary prose won't count. Each output line is a JSON object. Note the
`session` and one-based request number `seq`. Use the ID for subsequent
comparisons so another run cannot change the selection.

```sh
SESSION=your_session_id
REQUEST=6
"$RUPI/scripts/prompt-eval" --session "$SESSION" --request "$REQUEST"
"$RUPI/scripts/prompt-eval" --session "$SESSION" --agent lead --tool subagent --details
```

Use `--session-dir DIR` if Rupi recorded the session outside
`~/.rupi/sessions`. Interactive runs log by default. For a one-shot run use
`rupi --log -p 'your task'`. This helper targets Chat Completions captures in
SQLite schema 2 or 3. Version 2 lacks a reliable link to the usage table.
Older JSONL sessions have no captured HTTP exchanges, even after import.

## Edit a recorded decision

The lead can receive instructions in the system prompt, after inspection
and in the result of a tool call. Export those messages together to compare
different wording at the same point in a run.

```sh
CASE=$(mktemp -d)/decision.json
"$RUPI/scripts/prompt-eval" --session "$SESSION" --request "$REQUEST" --export-prompts "$CASE"
${EDITOR:-vi} "$CASE"
"$RUPI/scripts/prompt-eval" --session "$SESSION" --request "$REQUEST" --prompts "$CASE"
"$RUPI/scripts/prompt-eval" --session "$SESSION" --request "$REQUEST" --prompts "$CASE" --live --details --seeds 7 23
```

The file contains text from system, user and tool messages. It may include
private source code or command output. Rupi creates it with owner-only
permissions and refuses to replace an existing file. Keep it outside version
control. Edit the `content` fields and keep the message indices and roles.
The `include_reasoning` switches let you omit a prior assistant reasoning
field from the candidate by setting its message index to `false`. The file
does not contain the reasoning itself.

For a long lead conversation, export the whole request and pass
`--current-turn` with `--prompts` during comparison. Rupi finds the task
boundary in the original recording, so you can edit the current user
request and still compare the same turn. Edits to omitted turns have no effect.

The offline comparison checks the selection and prints both request sizes.
`--live` sends the original and edited requests to loopback Superalloy in
alternating order. The recorded tool calls, IDs, schemas and unedited
messages stay intact. Neither arm dispatches tools or writes to the session.
`worker_count` counts proposed assignments. Check `--details` for overlapping
tasks and shared instructions. A batch can restrict every worker to review
even if individual task descriptions mention code changes. These excerpts
can contain project information. Use an isolated project to verify actual
launches, edits and results.

## Profile a session offline

```sh
"$RUPI/scripts/prompt-eval" --session "$SESSION" --profile > profile.jsonl
tail -1 profile.jsonl
```

Each request gets a `metrics` object and a `prefix` comparison with the
preceding request from that agent. Add `--agent lead` to restrict both the
rows and totals. The last line contains the session `profile`.

- `prefix.shared_messages` counts identical leading messages, even if the
  tools changed. Appending messages preserves the earlier history.
  `changes` identifies the first differing field in each changed component.
  For example, `tools[18].function.parameters.properties.tasks.maxItems`
  means a schema limit changed. These are request differences. Tokenization,
  server eviction and concurrent prefills can also affect cache reuse.
  Comparisons skip omitted images.
- `cached_fraction` divides total hits by total input for requests reporting
  both counts. `cache_samples` shows coverage. When older Chat Completions
  captures have usage in the response, the helper recovers it locally.
  Unreported counts and unavailable timings are null.
- `uncached` breaks down input tokens that missed the cache. `opening` covers
  first requests, including a worker's first request in each turn. `changed`
  counts all misses on requests with a recorded prefix change. For unchanged
  prefixes, `prior_input` estimates the gap between the previous input size
  and current cache hits, floored at zero. `growth` is the remaining miss
  count, including replayed output and tool results. Matching fragments can
  still tokenize differently. These categories describe where misses occurred
  without assigning a cause. Incomparable history is `unclassified`.
  Missing or invalid counts yield null and are excluded from these totals.
- `queue_us` measures the local wait for a model slot. `first_output_us`
  measures dispatch to the first streamed text, reasoning or tool output.
  It excludes that queue wait and ignores metadata. Buffered JSON has no
  first-output timing. `elapsed_us` includes prefill and generation.
  Each distribution includes sample count, total and nearest-rank p50/p95.
- `output_tokens_per_second` uses the time from the first request start
  through the last observed end. `active_output_tokens_per_second` excludes
  gaps. Concurrent time counts once. `concurrency_us` gives the duration at
  each positive number of simultaneous HTTP requests. `mean_active_requests`
  is the time-weighted average during those intervals. Missing end times
  are excluded from overlap. Check `states` and `output_samples` before
  comparing partial sessions.
- `first_change_us` starts at the first request and ends at the first
  recorded effective file edit. Shell effects and proposed writes do not
  count. Older operations have no timestamp.
- `editing_workers` counts distinct worker names that changed files, excluding
  the lead. Compare with `requests_by_agent` to see who ran. The maps
  `file_changes_by_agent` and `first_change_us_by_agent` include the lead
  when it edited files. Times are relative to the first selected request.
  Each successful change counts once, even on the same file. A worker
  without edits may have supplied test results, advice or other help.
- `repeated_cross_agent_inspections`
  counts proposals for the same read, grep, find or ls with identical
  arguments from another agent in the same turn. A repeat may be warranted
  after a file changes.
- `successes_before_later_edits` counts successful foreground shell
  commands followed by a file change anywhere on the team in the same
  turn. Compare with `foreground_successes`. The count uses event order,
  even on old captures. Check what each command actually covered before
  treating it as verification. Background launches and unchanged writes
  are excluded.

## Benchmark a set of decisions

Pick request numbers from one session and record the expected next action
for each. This example checks one exact tool call, one tool choice and an
exact text reply. Replace the numbers and expectations with your own.

```json
[
  {"request": 4, "expect": {"tool": "read", "arguments": {"path": "src/lib.rs"}}},
  {"request": 8, "expect": {"tool": "update_plan"}},
  {"request": 9, "expect": {"text": "ready"}}
]
```

Save this array as `cases.json` and a complete replacement system prompt as
`candidate.txt`. Preview the pairs offline, then run them on an idle local
Superalloy instance.

```sh
"$RUPI/scripts/prompt-eval" --session "$SESSION" --benchmark cases.json \
  --system candidate.txt --seeds 7 23
"$RUPI/scripts/prompt-eval" --session "$SESSION" --benchmark cases.json \
  --system candidate.txt --seeds 7 23 --live > comparison.jsonl
tail -1 comparison.jsonl
```

The helper checks every case in one SQLite snapshot before sending anything.
Each seed receives both prompts, alternating which runs first. Both variants
use the same history and tools. For a suite of blocked stops you can use
`--follow-up` instead. If a recorded follow-up is missing, supply `--baseline`
as well. Each case scores one response. Use the single-request `--next`
option separately to explore a second step.

A tool expectation requires a single call to the named advertised tool
with a call ID and a JSON object. Supplied arguments must match exactly,
ignoring object key order. Omitting arguments tests tool selection only.
A text expectation requires an exact answer with no tool calls.

The last line reports passes, improvements, regressions and per-variant
metrics. `paired_delta` measures candidate minus baseline for pairs that
reported both values. A negative latency delta means the candidate was
faster. A live run exits 1 after printing the report if any candidate
missed its expected action. Input or transport errors exit 2. The benchmark
never executes generated actions. Verify the resulting project separately
in an end-to-end trial.

## Compare two follow-ups

Choose a lead request whose reply was a single `finish_persistent` call with
`"status":"blocked"`. Write the **complete proposed tool response** in a text
file. For example, to see whether a shorter instruction changes the next
action, create a file outside the project.

```sh
STUDY=$(mktemp -d)
cat > "$STUDY/new.txt" <<'EOF'
Keep blocked items open. Select an independent regression, assign it to
one owner and verify it. Respect the original scope and permissions.
EOF

"$RUPI/scripts/prompt-eval" --session "$SESSION" --request "$REQUEST" \
  --follow-up "$STUDY/new.txt"
```

The preview stays offline. If Rupi already challenged the blocker,
`follow_up_seq` identifies the next lead request that actually contains that
tool result. The baseline keeps it intact. The candidate changes only the
result text. Both keep later board messages, model settings and tools.

If `follow_up_seq` is null, there is no matched follow-up. The helper appends
the captured assistant call and your proposed result to the selected input.
This gives one candidate. Supply `--baseline "$STUDY/old.txt"` with an earlier
response to compare two alternatives. A real terminal stop had no subsequent
model response.

To sample both versions on the same seeds, make sure the recorded model is
loaded and Superalloy is idle.

```sh
"$RUPI/scripts/prompt-eval" --session "$SESSION" --request "$REQUEST" \
  --follow-up "$STUDY/new.txt" --live --seeds 7 23 73 --next --details
```

Only `--live` contacts a server. It uses `127.0.0.1:8080` by default. Set
`--port` for a different local Superalloy port. Each seed runs the variants in
alternating order. Omit `--seeds` to keep the captured sampling settings. Even
a fixed seed can yield different answers.

## Read the result

The first line describes the original request. Each subsequent line describes
one variant. Check the following fields.

| Field            | Meaning                                  |
| ---------------- | ---------------------------------------- |
| `calls`          | Proposed tools                           |
| `plan.previous`  | Size of the last acknowledged plan       |
| `plan.retained`  | Entries with unchanged text and status   |
| `plan.completed` | Completed items in the new plan          |
| `plan.pending`   | Pending items in the new plan            |
| `plan.active`    | Number of steps in progress              |
| `next.calls`     | Proposed tools after the simulated reply |
| `active_steps`   | Selected step excerpts                   |
| `assignments`    | Worker names and assignment excerpts     |

Use `--details` to see the excerpts and distinguish a review from an
implementation task. Rewording an entry counts as a change. With `--next`, a
single valid `update_plan` call receives a simulated `Plan updated` response
if that tool was available.

The extra sample freezes the advertised tools and settings. It cannot predict
later steering, scheduling, permission decisions or whether a test will pass.
Run the task end to end to measure those outcomes.

## Other comparisons and limits

- Use `--system FILE` in place of `--follow-up FILE` to compare the original
  system prompt with a complete replacement on the selected request. With
  neither option, `--request N --live` samples the original input once.
- Inputs over 550,000 encoded bytes are refused before inference. For a long
  lead conversation, preview with `--current-turn` to preserve the system
  message, project instructions attached to the current task, and every
  message since the saved prompt. This drops older turns, including any
  earlier constraints. Check `dropped_messages` and `request_bytes`. If the
  task boundary cannot be located or that turn alone is too large, the helper
  stops.
- No generation runs for missing images, incomplete or truncated recordings, a
  different loaded model, or a busy server. The helper never sends credentials
  or follows redirects. Recorded inputs can contain private code, tool output
  and prior reasoning. Keep the database and any detailed reports private.
- Use Rupi's [native replay](guide.md#replaying-model-requests) for raw
  request bodies, provider responses and Anthropic Messages recordings.

Run the offline tests from the Rupi checkout with
`python3 -B scripts/test_prompt_eval.py`. The HTTP fixtures use loopback and
require no model.
