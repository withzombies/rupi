# Test-driven development in Rupi

Start with a behavior a user, tool, or caller can observe. Run the smallest test that demonstrates the bug and check the failure message. Make that test pass, simplify the implementation, and rerun the relevant integration scenario. Commit the test with its change.

For a refactor, capture the behavior that must stay the same before moving code. A passing characterization test is useful here. When a regression involves two systems, keep one test that crosses their boundary.

Unit tests live beside their modules in `tests.rs`. For instance, a test of `src/tools/shell.rs` lives in `src/tools/shell/tests.rs`. Use the top-level `tests/` directory for public API, provider, and built CLI tests. The terminal fixture in `src/ui/testing.rs` provides the keyboard, renderer, clipboard, workspace, and scripted provider.

## Choose a test

Run these filters from the repository root. They use no live model or provider credentials.

| Question | Focused command | Where to add a case |
| --- | --- | --- |
| Does the real terminal accept revisions and show the write prompt? | `cargo test --locked --test http terminal::` | [Pseudoterminal and loopback model](../tests/http/terminal.rs) |
| Does implementation wait for explicit approval? | `cargo test --locked --bin rupi ui::plan` | [Plan decisions](../src/ui/plan.rs) and [end-to-end turns](../src/ui/plan/tests.rs) |
| Does a correction pause the right turns? | `cargo test --locked --bin rupi queue::schedule` | [Scheduling](../src/ui/queue/schedule.rs) |
| What does the agent actually see after Enter and Tab? | `cargo test --locked --bin rupi enter_and_tab_run` | [Keyboard and journal](../src/ui/queue/tests.rs) |
| Which part of a request took the time? | `cargo test --locked --bin rupi ui::updates::tests::usage` | [Request timing in /usage](../src/ui/updates/tests.rs) |
| How do unobserved or ignored paths affect a shell recap? | `cargo test --locked --bin rupi changes::tests` | [Workspace snapshots](../src/changes.rs) |
| When does resume suggest compaction? | `cargo test --locked --bin rupi tool_heavy_resume` | [Restoring a session](../src/ui/resume/tests.rs) |
| Can a malformed answer consume the final step? | `cargo test --locked --lib agent::recovery` | [Recovery](../src/agent/recovery.rs) |
| Can compaction be undone after another turn? | `cargo test --locked --bin rupi ui::context` | [Excerpts](../src/context.rs) and [terminal history](../src/ui/context.rs) |
| What survives a rejected context? | `cargo test --locked overflow` | [Reduced context](../src/agent/overflow.rs) and [HTTP replay](../tests/http/recovery.rs) |
| Should a provider request retry? | `cargo test --locked --lib http::retry` | [Backoff and hints](../src/http/retry.rs) |
| Can a worker write after a denial? | `cargo test --locked --test agent approvals` | [Approvals](../tests/agent/approvals.rs) |
| Does a background command report completion exactly once? | `cargo test --locked --test agent background::` | [Job notifications and logs](../tests/agent/background.rs) |
| Which queue and messages survive restart? | `cargo test --locked --bin rupi sessions::` | [Replay](../src/sessions/replay.rs) and [journal I/O](../src/sessions.rs) |
| Which failures affect the exit code? | `cargo test --locked --bin rupi outcomes::` | [CLI outcomes](../src/outcomes.rs) |
| How are multiple replacements applied? | `cargo test --locked --lib tools::edit` | [Edit planning](../src/tools/edit.rs) |
| Does code appear before a write runs and stay in scrollback after an edit? | `cargo test --locked --test http live_file_preview` | [Streamed file calls in a terminal](../tests/http/terminal.rs) |
| Can a long check finish without a timer and accept a limit while running? | `cargo test --locked --lib tools::shell::tests` | [Supervisor and simulated clock](../src/tools/shell/tests.rs) |
| Can the user set and remove a timer at the terminal? | `cargo test --locked --test http live_timeout_controls` | [Live commands and partial output](../tests/http/terminal.rs) |
| Does a later success hide an interrupted worker check? | `cargo test --locked --test agent a_worker_report_preserves` | [Worker reports](../tests/agent/reports.rs) |
| Does a changed timeout count from now? | `cargo test --locked --lib changing_a_deadline` | [Shell controls](../src/tools/shell.rs) |

Use `cargo test --locked --test agent -- --list` or `cargo test --locked --test http -- --list` to browse scenarios. Cargo accepts a substring of the full test name. Check the number of tests run after changing a filter.

## Example — a correction during inference

The [interactive fixture](../src/ui/testing.rs) keeps the actual key handler, agent loop, and event channel. A test controls the provider reply.

1. Start with `let (_root, mut ui, mut model) = testing::project()?;`. Keep the directory handle alive for the test. The fixture isolates the workspace, journal and clipboard.
2. Submit the first prompt and await `model.next(&mut ui)`. The request is now pending. Send real key events while holding the reply.
3. Answer that request. Check the user messages on the next request, including which queued prompts are still absent.
4. Use `model.complete(&mut ui, "answer").await` to finish just one turn, including when a follow-up is queued. For approvals and questions, wait on `model.prompt(&mut ui).await`. The fixture bounds each wait and drives the same updates as the terminal. Finally, reload the journal and check the saved turns.

For agent tests that can answer a request immediately, use [`respond`](../tests/agent/main.rs) with a closure that checks the request and returns the next reply. Implement `Model` directly for a provider that needs to pause or coordinate with another task.

Use a paused Tokio clock for elapsed-time decisions. Keep process supervision tests on real shells in temporary workspaces. For request encoding and stream handling, the [HTTP fixture](../tests/http/fixture.rs) records the actual headers and JSON received over loopback.

Before merging, run the [feature matrix](../README.md#testing). Live provider checks are optional and documented separately in [model evaluation](evaluation.md).
