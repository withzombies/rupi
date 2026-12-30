# Rupi usability implementation plan

Follow the [review](rupi-usability.md) in order. Check each change before moving on, then run the full suite and release CLI checks.

1. [x] Keep the conversation and staged inputs during model outages and switches. Simulate a missing model and retry.
2. [x] Give approval dialogs exclusive navigation keys. Check Shift-Tab without approving.
3. [x] Track Enter messages through delivery and recover pending text on stop. Check both sides of delivery.
4. [x] Distinguish chat, plan, persistent and swarm work from checklists. Check narrow screens.
5. [x] Show Esc behavior and support inspecting, editing and removing individual queued prompts. Check FIFO order and quit.
6. [x] Show included project instructions and truncation, with an option to include the rest. Check subdirectories.
7. [x] Add bounded read-only Git status and diff. Check staged and unstaged edits separately.
8. [x] Estimate context pressure and support recoverable compaction. Check retained messages and results.
9. [x] Emit machine-readable tool and final outcomes. Check blocked, failed, interrupted and recovered runs.

## Initial verification

The default suite passed 177 tests. Five live-provider tests remained ignored. Both the minimal library and coding-only suites passed, along with formatting, Clippy with warnings denied, the release build and Git whitespace checks.

Eight scripted terminal scenarios exercised the release binary against a local provider. The original three reproductions now keep one journal through an HTTP 503 and retry, require explicit approval after Shift-Tab, and deliver a stopped correction once on queue resume. The other five covered agent and manual background jobs, persistent review, steering and queue recall. A separate SIGINT test during inference returned JSON status `interrupted` and exit code 130.

## Follow-up checks

A fast provider could start a shell before the first redraw connected Enter to the lead. The [terminal regression tests](../src/ui/driver/tests.rs) now send input before the agent task gets a chance to run. They check delivery, cancellation and the separate Tab queue. The [agent tests](../tests/agent/interaction.rs) check that the same inbox receives messages during setup and that a correction skips pending writes.

In 12 pairs of release-terminal runs, a scripted provider requested a blocking shell followed by a write in one response. Enter during the shell skipped the write in all 12 runs. Tab let the write finish and started the queued prompt separately in all 12 runs. A command that has already started still needs an explicit `/kill` to stop it.

Three scripted terminal runs checked [queued messages](../src/ui/queue/tests.rs) and [live mode commands](../src/ui/commands/tests.rs). Two queued a plain question during Chat and a two-worker Swarm respectively. The third recalled a one-off `/goal` with Up and queued the entire line as Chat text. All three kept a typed `/persistent` draft through the waiting turn. The provider received the task only after a manual Enter, followed by one review.

[Shell timers](sandbox.md#commands-and-deadlines) are optional. The [supervisor tests](../src/tools/shell/tests.rs) use a real child and an advanced clock to check silent builds beyond the previous limit. The [terminal tests](../tests/http/terminal.rs) exercise adding and clearing a deadline, stopping the command and returning partial output.

## Boundaries

- [Waiting prompts](../README.md#terminal-and-rex) stay in memory by default. With `/queue save on`, text-only turns recover paused.
- [Context use](../README.md#managing-a-long-conversation) is an estimate. Compaction uses bounded local excerpts and can omit details. Undo restores the full history.
- [Project documents](../README.md#project-instructions) come from the workspace root. Full mode has a 256 KiB limit per file. Use `/scope repo` to inherit instructions and Git reads from the nearest repository.
- [Script outcomes](../README.md#script-outcomes) track failures by ID, agent, tool and arguments. A successful matching retry resolves the failure. Inspect the JSON events when a script needs stronger evidence.
