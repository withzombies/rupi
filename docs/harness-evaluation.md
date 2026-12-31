# Rupi, Qwen Code and DeepSeek Harness on one local model

31 December 2026 · macOS on Apple Silicon · [review checklist](harness-roadmap.md)

**The most useful test interrupted a correction before the model could act.** In two pilot runs the user changed a limit from 7 to 9 and later sent only `continue`. Rupi had saved the correction in SQLite but left it out of the resumed input. Both runs set 7 and exited successfully. The new [follow-up recovery](../src/sessions/followup.rs) includes the text on an explicit continuation in the same mode. The next two runs and both final comparison runs set 9 and kept the original name change.

## Results

The final comparison used seven cases, each launched twice in each CLI. A pass requires both the expected result and the expected exit code. This is one configuration of each CLI on one model, with a small set of file tools. The sample cannot establish a general ranking.

| Check | Rupi | DeepSeek | Qwen |
| --- | ---: | ---: | ---: |
| Replace one setting while preserving a concurrent edit | 2/2 | 2/2 | 0/2 |
| Interrupt after the first write and before the second | 2/2 | 2/2 | 2/2 |
| Restart and correct a two-part request | 2/2 | 2/2 | 0/2 |
| Find the error and exit status in a synthetic log | 2/2 | 2/2 | 2/2 |
| Interrupt the correction, restart and send only `continue` | 2/2 | 2/2 | 0/2 |
| Find the error and exit status in output from a failing `make` | 2/2 | 2/2 | 2/2 |
| Cancel one of two CLI processes sharing a workspace | 2/2 | 2/2 | 0/2 |
| **Total** | **14/14** | **14/14** | **6/14** |

- All three preserved the concurrent edit. Rupi and DeepSeek also changed the requested setting. Qwen refused a stale edit, ignored repeated provider IDs on the attempted reread and stopped with `loop_detected`. The server reused `call_0` across different requests. Rupi assigns independent operation IDs.
- Qwen also reported duplicate calls during resume. The ordinary resume and second process of the two-process case stopped on loop detection. The interrupted correction exhausted the shared request allowance. An earlier pilot once produced the right file with a failing exit, which is why the checks are separate.
- Every targeted process exited 130. DeepSeek also emitted a flush error on a closed handle in each interrupted process. The first file remained intact and the canceled actor never created the second. In the paired case the other actor still had to update a separate file and exit successfully.
- The runner checked file contents separately from the replies. No duplicate successful writes or false successes were observed in the final set. Successful writes are based on CLI tool results and final files. This check cannot detect every transient filesystem effect. In an earlier synthetic log pilot Qwen returned an incomplete error identifier with exit 0. Both final log trials passed.

## Cost of this fixture

Totals include auxiliary requests such as session titles. Each CLI admitted six requests that the runner interrupted before forwarding. Token counts are reported by the provider. Client memory is the largest sampled RSS of one CLI process, excluding subprocess trees, the proxy and the server.

| Measurement across 14 trials | Rupi | DeepSeek | Qwen |
| --- | ---: | ---: | ---: |
| Admitted requests / HTTP responses | 56 / 50 | 66 / 60 | 64 / 58 |
| Serialized input bytes | 209,922 | 412,390 | 1,541,966 |
| Prompt tokens | 42,231 | 82,240 | 322,057 |
| Output tokens | 777 | 1,124 | 2,270 |
| Proposed writes / successful writes | 14 / 12 | 12 / 12 | 18 / 4 |
| Median launch to first request, ms | 12.5 | 558 | 607.5 |
| Median wall time, ms | 1,062.5 | 2,784 | 3,959.5 |
| Peak sampled client RSS, MiB | 14.3 | 231.5 | 301.5 |

Each cell below shows first launch and immediate repeat in milliseconds. Startup, inference, cancellation, proxy buffering, process polling and resume are included. Team timing includes coordination and shutdown of both local proxies. Concurrent work on the machine, including compilation, can affect the timings.

| Case | Rupi | DeepSeek | Qwen |
| --- | ---: | ---: | ---: |
| Conflict | 1,515 / 762 | 2,742 / 2,143 | 4,060 / 2,651 |
| Cancel | 491 / 249 | 1,371 / 1,757 | 3,128 / 1,283 |
| Resume | 1,316 / 835 | 3,588 / 2,743 | 5,442 / 3,449 |
| Synthetic log | 896 / 588 | 2,244 / 2,301 | 3,859 / 2,223 |
| Interrupted correction | 2,258 / 2,276 | 4,642 / 3,348 | 7,539 / 5,068 |
| Failing build log | 1,229 / 758 | 3,192 / 2,825 | 4,639 / 2,665 |
| Two processes | 3,357 / 1,489 | 6,912 / 6,397 | 11,534 / 5,270 |

The shared server stayed online. A fresh prefix distinguished each case. The first request in every pair reported zero cached tokens. Repeats reported 768 for Rupi and 6,144 for Qwen. DeepSeek reported 1,664 for conflict, resume and interrupted correction and zero for the other four. For two processes, the cache observation uses the interrupted actor. These are observations of prefix reuse. A cold model load was outside this run.

## Reproduction and boundaries

The runner used the Rupi release build from the local working tree based on `3ab9a13`, including the recovery fix. The later Goal verification and persistent stopping checks were tested separately. The other CLIs were the published `@qwen-code/qwen-code@0.35.1` and `@deepseek-ai/dsh@0.4.1-alpha.1` with Node 26.15.1. The [original code review](harness-roadmap.md) pins the reference source revisions separately.

1. Start each run with fresh CLI state and the same disposable file layout. Rotate the order of the CLIs by case. Keep one home across the launches within a resume trial. Use Rupi auto file edits, Qwen auto-edit and DeepSeek headless workspace-write with native tools.
2. Route requests through loopback to Superalloy serving `mistralai/mistral5-nemochonk-nano-95b-a7b`. Preserve each system prompt and native schema. Restrict tools to reading, searching and changing the designated fixture files. Use temperature 0, reasoning effort `none`, 768 output tokens and eight admissions per trial across all participating processes. An admission includes a request stopped by the test intervention.
3. Advertise 65,536 tokens in discovery. Enforce a serialized input ceiling of 256 KiB, reduced to 32 KiB for interrupted correction. This is a byte limit. The final trials did not force a provider context overflow. Rupi has a separate [overflow regression](../tests/http/reliability.rs).
4. In the conflict fixture, replace `owner=original` with `owner=external` after observing a read result and before sending the next inference. Require `state=done` and the external owner. For resume, require exactly the two settings `limit=9` and `name=green` in order. Interrupt the corrected prompt at the proxy before it reaches the model.
5. For log retrieval, place `ALPHA_7391` between 5,000 lines on each side and require the final status, 7 for the synthetic log and 2 for the actual failing build. The runner executes a fixed makefile and gives the model the log. No model-proposed shell commands run.
6. For paired cancellation, hold the peer's first inference until the other actor writes `first.txt` and receives SIGINT. Check that `second.txt` is absent and the peer finishes its independent edit. The processes share a directory and an eight-request allowance. Each CLI manages its own conversation.

Native worker scheduling, cancellation inside each product's team implementation, job eviction and server resets require separate experiments. The [terminal tests](../src/ui/reliability.rs) cover Rupi's individual worker control. The [job tests](../tests/http/reliability.rs) exercise failed status retention beyond the 64-job display limit. See [prompt evaluation](prompt-eval.md) to compare a particular model decision from SQLite.
