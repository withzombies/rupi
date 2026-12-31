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
SQLite schema 2 or 3. Version 2 leaves token counts unknown. Older JSONL
sessions have no captured HTTP exchanges, even after import.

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
