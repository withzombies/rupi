# Where Rupi surprises users

**Follow-up** · The [implementation checklist](usability-plan.md) tracks fixes for all nine findings. The observations below are from the original review.

**Fix the model picker first.** A temporary failure while browsing models can split a conversation in two. For day-to-day coding, I’d prioritize preserving work, making approvals deliberate and showing where a message went. Context compaction is the next larger project.

I reproduced the following three behaviors in the release CLI on macOS using a scripted local provider and disposable projects. The priorities reflect the cost of a mistake. They are not estimates of how frequently users encounter it.

## 1. Opening the model picker can reset the conversation

**Reproduced · High impact.** Complete a turn, run `!printf STAGED_DATA`, make the model list return HTTP 503, then open `/models`. Restore the endpoint, refresh and send `FOLLOWUP`. The provider received only `FOLLOWUP`. The original conversation was still on disk, but the new turn started a second journal. The staged result was gone.

**Why it happens.** A missing match during refresh calls the same reset used for a new conversation. That also drops queued turns and attachments. Even a deliberate switch clears history, whereas ajent can carry a conversation across models.

**Fix and acceptance check.** Keep the current selection and state until the user chooses another model. Show a stale-list warning and Retry. Repeat the outage with a queued prompt. After recovery, verify one journal, the original answer, the staged result exactly once and the waiting prompt intact. See `src/ui/mod.rs:1373` and `src/ui/mod.rs:693`.

## 2. A navigation shortcut can approve a write

**Reproduced · High impact.** In ask mode, wait for an edit approval. Press Shift-Tab once. The fixture file appeared without pressing Y or selecting Allow. Shift-Tab changed ask to auto and the pending operation immediately inherited the new policy.

**Why it matters.** Tab moves between choices in this dialog. Someone trying to move backward can instead grant ongoing write permission. Both Rupi and ajent deliberately re-evaluate open approvals. Copying ajent’s shortcut preserves the same ambiguity.

**Fix and acceptance check.** While a question owns focus, make Shift-Tab move backward. Keep explicit permission commands available. With both an edit and shell approval waiting, cycling through choices must leave permissions and disk contents unchanged. See `src/ui/commands.rs:465` and `src/agent.rs:291`.

## 3. “Queued for the lead” can disappear on stop

**Reproduced · High impact.** While Bash was busy, I sent a correction with Enter, saw the acknowledgment, pressed Ctrl-C and sent `RESUME`. The next request contained only `RESUME` as user input. The correction was absent from the journal. Up-arrow history can help recover the text in the same process.

**Fix and acceptance check.** Show pending Enter messages until the lead consumes them. On stop, return undelivered text to the editor or a paused queue, as ajent does for pending input. Preserve any newer draft. Test cancellation immediately before and after delivery so the same correction never runs twice. See `src/ui/mod.rs:563` and `src/agent/swarm.rs:235`.

## What I’d change next

These are workflow gaps and design recommendations. The examples distinguish observed behavior from likely user confusion.

### Make the current mode obvious

**Your screenshots.** A solo run says `lead`, displays `update_plan` and counts tasks. It’s reasonable to infer that swarm or plan mode started. In fact, the first label identifies the primary agent and the other two describe its checklist. The normal chat mode has no corresponding label.

**Small fix.** Show `Chat · 2 of 3 checklist items` in an ordinary run. Omit the actor from solo tool errors. Show `Swarm · 2 workers active` only when coordinated work is underway. Keep the internal names for commands such as `/retry lead`. Check that the distinction survives at 60 columns.

### Make sending and undoing predictable

**Source review.** The queue previews the oldest item, but Alt-Up retrieves the newest. Esc can dismiss a panel, stop a user shell, cancel the agent or clear a draft. A waiting Tab prompt disappears on quit. ajent shows separate pending rows.

**Small fix.** Show the actual Esc action in the footer and let users inspect, edit or remove a specific waiting prompt. Display Enter messages as “before next step” and Tab prompts as “after answer.” With three queued prompts, removing the middle one should take one selection and leave the others in order.

### Show which project rules reached the model

**Observed.** In the 17,557-byte ajent AGENTS.md, Rupi’s 16 KiB excerpt omitted the Testing heading. The model got a truncation notice. The user had no equivalent view. Both clients skipped parent instructions in the fixture.

**Small fix.** Add a context view listing source paths, included bytes and omitted headings. Let the user include the rest. Launch from the repository root and a subdirectory and verify that the view shows exactly what was sent.

### Let the agent inspect Git without granting Bash

**Observed.** Rupi’s plan agent has no Git tools. You can now run `!git diff` yourself, but you still have to predict what the agent needs. ajent exposed status, diff, log and show in read-only mode.

**Next feature.** Start with bounded status and diff readers. A plan agent should be able to distinguish a pre-existing edit from its own task without requesting shell access. Test staged and unstaged changes separately.

### Tell users when a long session is about to fail

**Source review.** A healthy tokens-per-second figure says nothing about remaining input space. ajent shows context use and can compact a recorded session. Rupi can shorten certain swarm reports but retains the full conversation for later turns.

**Larger project.** First show estimated context use and reserved output. Then add recoverable summaries. Test a small window with a worker report, pending correction and tool result. After compaction, the next answer must retain all three without replaying the tool.

### Give scripts a reliable completion signal

**Observed.** An explicitly blocked Rupi goal exited zero. Both clients also exited zero when a rejected write was followed by a scripted success response. ajent’s JSON events made the underlying tool failure easier to inspect.

**For automation users.** Offer structured final outcomes and individual tool results. Distinguish blocked, interrupted and failed from completed. A transient failed command followed by a verified fix should still count as completed.

---

**Scope** · 30 December 2026 · Rupi working tree based on dc1d6b8 and ajent fbedba4. The three terminal reproductions above supplement the [80-feature comparison](rupi-vs-ajent.md) and its 54 original scenarios. These findings describe the build before the usability changes.
