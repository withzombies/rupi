# From review to a tested change

A request to fix a bug and a request to review it can look similar. File permissions alone cannot tell Rupi which outcome the user wants. The [role prompts](../src/agent/prompt.rs) and [delegation tool](../src/agent/toolset.rs) give the lead and each worker a specific next action.

## How the prompts work

1. **Assign a behavior.** The instruction after inspection asks the lead to assign an implementation owner for a build, fix or improvement. Give workers the expected behavior, separate files, user constraints and a way to check their work. With one worker the lead can own the regression test. Workers run focused checks and leave the full suite to the lead unless assigned. For a review, the deliverable is evidence.
2. **Carry the scope into each assignment.** Workers get their own conversation. Put common constraints in `shared` and give each owner a project-relative path and its required behavior. A worker with a complete specification for a new standalone file can start with `write`. For an existing file, read the target and nearby tests before editing. Group related cases in one file under one worker. A swarm can [reuse an idle worker by name or project file](swarms.md) to keep that context. For example, `parser-review` can fix a defect in its next assignment. A request for findings only still leaves files alone, even when writes are available.
3. **Keep the test.** Reproduce defects in the active project's test suite. The lead and workers share these files. When a file tool targets private shell scratch space, Rupi asks the model to retry with a project path. It never picks a destination or overwrites a project file on the model's behalf.
4. **Check each assignment.** After eight inspection calls, including Git and shell calls, Rupi can suggest a focused edit, a check of one missing fact or a review answer. Successful delegation restarts the count. A persistent swarm lead can get the same one-time reminder earlier when a worker returns findings. It asks the lead to take or assign any requested change that still lacks an owner.
5. **Check across assignments.** In a persistent swarm, short reviews can pile up even when each worker makes just a few calls. Once more assignments have finished than the size of the initial batch, Rupi shows the count and asks the lead to act on existing findings if the user requested changes. It checks again when the count doubles. With two initial workers, checks can occur at 3, 6 and 12 completions. Reusing names and overlapping assignments both count.

An observed project change retires the reminder for that assignment and restarts the swarm count. Only assignments launched after the change count. Rupi lets the first verification batch finish quietly and waits for at least three new completions before checking again. Failed writes and identical rewrites do not restart the count. Lead reminders apply to one request. Worker reminders remain in the worker's private history across reassignments.

Eight calls is a tuning choice. A shell command can already have changed code, so the reminder is conditional. Read-only tools, a queued turn or the final two steps suppress it. The lead also waits for any pending user decision. Tool permissions and file ownership still apply.

Other agents use different signals. [Cline's Focus Chain](https://cline.bot/blog/how-to-think-about-context-engineering-in-cline) periodically brings the task list back into view. [Gemini CLI](https://github.com/google-gemini/gemini-cli/blob/main/packages/core/src/services/loopDetectionService.ts#L285-L315) detects recurring sequences of tool calls. [Pydantic AI](https://github.com/pydantic/pydantic-ai/blob/main/docs/harness/system-reminders.md) supports reminders triggered by a condition. Repeated identical calls are stronger evidence of a loop, but can miss a long sequence of different reviews.

## Keeping a reusable request prefix

Superalloy can reuse earlier work when consecutive requests share the same opening tokens. A changing number in a tool schema can break that match before the conversation even starts.

During the opening swarm inspection, the system prompt tells the lead to preserve staged work. If any paths were already staged, their count appears after the project instructions for that request only. A change in the count can then leave the project instructions in cache. The server still has to process a cold request in full.

During ordinary work, the lead sees current worker capacity in results and board updates. The worker limit in the schema stays fixed. The paging tool is available before the first large result, and leads with background shell access can inspect job status before starting a job. Workers get the latest assignment at the end of their existing history. Each request includes project guidance once, at the front, with the original user text preserved in the conversation.

Workers with the same permissions, tools and workspace can reuse the prompt through the project instructions. Each assignment carries the worker's name and team details after those instructions. This applies to both direct workers and swarms. The dispatcher still routes messages, permissions and file ownership using the worker's assigned identity.

On Superalloy, Qwen preserves separate user messages for the project and task. NemoChonk combines consecutive user messages. When workers share a project reference, Rupi uses the initial team roster as an assistant message between the common input and each worker’s task on NemoChonk. Only Rupi’s roster goes in that message. Project files, shared instructions and tasks stay in user messages. The [first worker can get a short head start](swarms.md) to let the server save the shared prefix.

A worker keeps its one-time progress check in its private conversation. Later requests, retries and reassignments can reuse the earlier messages. Final reporting instructions still apply to one request, and the lead’s history never receives the worker’s reminder.

When nearby grep matches have overlapping context, Rupi returns each source line once. A colon marks each match and a dash marks surrounding context. This reduces new input to the next request without changing earlier messages.

When a persistent lead asks a question asynchronously, its tool definitions and instructions stay the same. The tool result tells the lead to continue independent work. Rupi rejects a second question until the first answer reaches the lead. A question never grants permission.

Permission changes, new project instructions, context reduction and transitions between inspection, assignment, work and final reporting can still change the prefix. Each stage must advertise only the actions it supports.

Run `cargo test --locked --test agent prefix::` for [regression tests](../tests/agent/prefix.rs). To measure a model's actual input, export two consecutive [recorded requests](guide.md#replaying-model-requests) for the same agent and compare the token IDs from Superalloy’s local `/tokenize` route. Count matching tokens from the start until the first difference. Check `usage.prompt_tokens_details.cached_tokens` in the recorded responses separately to see how much the server actually reused.

## Check both outcomes

Run `cargo test --locked --test agent focus::` for deterministic checks of what reaches the model. To try a local model, follow the [live test setup](guide.md#testing) and run

```sh
cargo test --locked --test live superalloy_swarm_change_and_review -- --ignored --nocapture --test-threads 1
```

Both cases start with fresh copies of the same C++ bug, a two-worker limit, file writes enabled and shell access disabled for the model. The lead picks the team size. Every worker it starts must report back. Each case uses persistent swarm mode with a stopping condition, a 12-step limit and a five-minute timeout.

- The fix must change the implementation and the existing test. The harness compiles the test against both versions. It must fail before the fix and pass afterwards. A separate program checks three inputs around the boundary.
- The review must name the boundary and leave both files unchanged. The harness also checks for extra files and successful project writes. Read the answer to judge the explanation.

Compare the time and tool calls to the first successful project edit with total time, total calls and both outcomes. Run both revisions with the same model, effort and server load. Include failed runs. A fast first edit can still be wrong.

## Check recovery from unsupported claims and repeated reviews

These [live tests](guide.md#testing) script the earlier mistake, then let Superalloy choose the next steps.

```sh
cargo test --locked --test live superalloy_goal_recovers -- --ignored --nocapture
cargo test --locked --test live superalloy_swarm_acts -- --ignored --nocapture
```

The goal starts with a claim that a missing file was created and verified. The model must create it and read it back. The swarm starts with a documentation edit and three reviews of the shipping bug. After the progress check, the model must fix the implementation, add a regression test and honor the stopping instruction. The harness checks both versions of the code.

## Check a blocked task

For a saved run, [find the lead's blocked call and compare two follow-ups](prompt-eval.md). This checks which task the model selects and what it asks a worker to do. Use the live test below to verify actual edits.

Run `cargo test --locked --test agent continuation::` to exercise a partially blocked checklist, repeated writes, worker reuse and twelve hours of simulated progress. The clock advances in the test. Persistent mode has no twelve-hour target.

To check a local model with the same [live setup](guide.md#testing), run

```sh
cargo test --locked --test live superalloy_persistent_finds -- --ignored --nocapture
```

Three scripted calls list the project, set a checklist and try to stop because a carrier service is offline. The model takes over when Rupi asks it to look for a regression case. It must name a local task before editing, fix the fee calculation, leave the carrier check open and stop at the user's limit. The new test must fail on the old code and pass on the fix. The harness also checks the boundary independently.

## Research behind these choices

| Source | What informed Rupi |
| --- | --- |
| [Mistral NemoChonk Nano](https://huggingface.co/mistralai/NemoChonk-Nano-95B-A7B-Preview#usage-guidelines) | Give the lead a short example of splitting a concrete change. |
| [Meta Muse Glimmer](https://dev.meta.ai/docs/muse-glimmer/prompting) | Put the objective and completion criteria early. Keep tool details in the schemas. |
| [Qwen3-Coder-Next](https://huggingface.co/Qwen/Qwen3-Coder-Next#agentic-coding) and [Qwen function calling](https://qwen.readthedocs.io/en/latest/framework/function_call.html) | Describe the assignment inside the tool parameter the lead fills in. |
| [Qwen Code](https://github.com/QwenLM/qwen-code/blob/main/packages/core/src/core/prompts.ts#L382-L396) | Start implementing once enough is known. Repeat passing checks when something has changed or a risk remains. |
| [Pi prompts](https://github.com/earendil-works/pi/blob/v1.10.0/packages/coding-agent/src/core/system-prompt.ts#L94-L125) and [agent loop](https://github.com/earendil-works/pi/blob/v1.10.0/packages/agent/src/agent-loop.ts#L274-L305) | Match guidance to available tools. Pi supports follow-ups without requiring every turn to edit a file. |
| [Mistral Vibe](https://github.com/mistralai/mistral-vibe/blob/main/vibe/core/prompts/cli.md#L56-L74) | Verify observable behavior and report what remains untested. |
| [Mini-SWE-agent](https://github.com/SWE-agent/mini-swe-agent/blob/main/src/minisweagent/config/mini.yaml#L4-L16) | Reproduce the defect, change the code and rerun the reproduction. |
| [Anthropic on long-running agents](https://www.anthropic.com/research/effective-harnesses-for-long-running-agents) | Pick one improvement at a time with evidence of completion. |
| [Fan et al., Table 6](https://arxiv.org/html/2609.20804v1#S4) | Plans and reminders reduced runs without edits on Nemotron-3 30B at a cost. Measure overhead too. |
| [PAUSE, Figure 1](https://arxiv.org/html/2610.29870v1) | A Qwen3-Coder experiment saw substantial shell activity before editing. Include shell calls when measuring inspection. |

These sources motivate experiments. The two studies used different models from the local NemoChonk and Muse Glimmer builds. Results can also change with the serving template and quantization.
