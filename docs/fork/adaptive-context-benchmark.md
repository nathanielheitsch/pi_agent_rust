# Adaptive context: offline pressure benchmark, revision 1

**Decision: keep lossless folding. Do not enable paging or eager shadow counting.**
The simulated policy reached its target in **64/76** tool-heavy pressure events
(84.2%, above the predeclared 60% floor). But it helped in **0/11** text-heavy
events and the eager implementation substantially exceeded both resource budgets.
This measures room to shorten requests, **not** coding quality, recall, actual
API token savings or a faster Pi. No live models, customer sessions or billing.

## What was measured

- [Fixed synthetic inputs](adaptive-context-fixtures.json), SHA-256
  `6dc586ca852075f17c158908a9388530bde6be5c4ff15bbfe5b378e539628ca4`.
  [Decision rules](adaptive-context-spec.md#54-exit-gate-with-the-opportunity-rate-made-explicit)
  fixed before replay. Each seed produces a separate transcript, not an independent
  sample of users. These are deliberately repetitive stress fixtures: most tool
  bodies are 104 generated lines with similar token density across tools. They
  are not a distribution of actual `grep`, `find`, `ls` or `read` output sizes.
- Window 24,576 minus 4,096 combined output/reasoning reserve, trigger 17,408,
  target 13,926, recent floor 4,096. These are stress budgets, not model limits.
  Count the system prompt and actual registry schemas, text and reasoning blocks,
  flat attachment estimates and approximate message framing. Price the hypothetical
  reader once (111 O200k tokens here when available) and each hypothetical
  descriptor separately. No event crossed the threshold solely due to that schema.
- The [planner](../../src/compaction/shadow.rs) sees only appended groups, not a
  session or archive. It retains counts, synthetic source keys, ordinals and the
  last decision. Only successful, single-call text groups with explicit fixture
  provenance qualify; minimum body 512 tokens. Superseded complete reads take
  priority, then oldest eligible lookup. The latest full read remains protected;
  a partial read cannot retire it. Unknowns, metadata-bearing previews, errors,
  shell output, media and split groups stay visible. This narrow offline model
  is **not** an origin or authorization check suitable for production.
- Count each distinct at-or-above-trigger generation once, even if it could not
  shrink. Carry simulated savings forward. No-trigger controls do not count as
  successes. A miss is not necessarily overflow. Replay continues past hard
  limits for measurement; a real provider could refuse those requests.

## Results

| Scenario | Paired attempts | Target reached / pressure | Still above limit | Bodies simulated |
|---|---:|---:|---:|---:|
| Single authored turn | 21 | 7/7 | 0 | 15 |
| Navigation | 20 | 7/7 | 0 | 15 |
| Repeat read | 21 | 7/7 | 0 | 15 |
| Partial read | 19 | 5/5 | 0 | 11 |
| Diagnostics | 18 | 6/6 | 0 | 12 |
| Spills | 18 | 6/6 | 0 | 12 |
| Active anchors | 18 | 6/6 | 0 | 12 |
| Mixed shell | 18 | 6/6 | 0 | 12 |
| Restricted (no reader) | 13 | 0/6 | 4 | 0 |
| Multiple turns | 22 | 7/7 | 0 | 15 |
| All protected | 13 | 0/6 | 4 | 0 |
| Investigation | 20 | 7/7 | 0 | 15 |
| **Tool-heavy only** | **221** | **64/76** | **8** | **134** |
| Text-heavy control | 19 | 0/11 | 9 | 0 |
| Short control | 2 | no trigger | 0 | 0 |
| Model switch control | 16 | 1/9 | 7 | 8 |

The first single-turn batch at generation 7 would replace two bodies, taking
17,755 estimated tokens to 13,245 (−25.4%). The earliest changed message is
index 2. That early change could invalidate almost the entire cached prefix.
Provider cache hits, priced usage, retrieval accuracy and time to verified
completion are unknown. The switch control rebuilds from the visible context
with a different counting table and protects old results lacking a trusted
sidecar. It illustrates the cost of dropping previous eligibility, not a
comparison of providers.

## Resource check

Apple M4 Max, macOS arm64, pinned nightly 2026-08-31, default features, dev
profile. Fresh processes, alternating order, same executable and inputs.
Medians of macOS `/usr/bin/time -l` observations; RSS converted from bytes.

| Probe | Pairs | Off | Eager shadow |
|---|---:|---:|---:|
| Short process wall time | 8 | 0.02 s | 0.30 s |
| Short peak RSS | 8 | 26.6 MiB | 75.4 MiB |
| Full corpus wall time | 4 | 2.205 s | 3.695 s |
| Full corpus user CPU | 4 | 2.19 s | 3.675 s |
| Full corpus peak RSS | 4 | 29.4 MiB | 90.5 MiB |

The short probe includes initialization, one group and an identical retry,
not shell-to-interactive CLI startup. Wall times are rounded to 0.01 s per run.
Every short pair exceeded the 5% budget for both metrics. In the paired replay,
first observation took 315 ms, versus about 6–7 ms at the start of subsequent
same-table scenarios. Single-turn post-first p95 was 4.85 ms including the retry.
The cold spike is consistent with first use of the BPE tables. The full run
also loads the second table. This is a reason to avoid eager counting, not a
measurement of overhead in the normal CLI, which never creates this planner.

## Deferred counting: optimized follow-up (`bd-a4xoy`)

**Keep the cheap check. It removes most of the short-session penalty; it
does not make long-session tokenization free.** The production CLI still
does not run the planner. Keep lossless folding and test retrieval quality
before deciding whether to pay for paging.

The deferred arm in `cf27e16d3` uses the same counted text, framing, media
estimates, prompt, tool schemas and hypothetical reader as the eager arm.
Each ordinary BPE token covers at least one byte, so UTF-8 bytes plus fixed
charges bound the **planner's estimate**, not provider billing. Below the
trigger it checks only new messages, saves offsets and fixture provenance,
and emits no exact pressure record. At equality or above it borrows the
visible transcript once, restores group and retry boundaries, then uses the
ordinary exact planner on appends. A model change starts a new segment.
This relies on append-only fixtures; length alone cannot validate a live
prefix, tool schema or permission state.

### Measurements

Medians, optimized local example on the same M4 Max, default features,
pinned nightly. Compare columns within this table, not against dev timings.

| Probe | Off | Eager | Deferred |
|---|---:|---:|---:|
| Short wall (ms) | 9.89 | 104.17 | 10.03 |
| Short CPU (ms) | 8.49 | 102.46 | 8.69 |
| Short peak RSS (MiB) | 12.91 | 61.00 | 12.95 |
| Full corpus wall (ms) | 296.71 | 744.71 | 735.94 |
| Full corpus CPU (ms) | 294.79 | 741.43 | 732.52 |
| Full corpus peak RSS (MiB) | 15.67 | 75.67 | 75.41 |

- Short probe: median **paired** deferred minus off was +0.20 ms and
  +0.03 MiB. Median paired percentage differences were +1.99% wall
  (95% bootstrap interval −0.82% to +3.19%) and +0.24% RSS (−0.06% to
  +0.67%). This is one small synthetic tool result plus a retry, **not**
  native startup or a nested resume qualification.
- Only **17/258** attempts skipped exact evaluation. In the first tool-heavy
  scenario the preflight took 39 µs. It activated on request **2**, although
  the first pressure event was request **7**. Median cold catch-up was
  **95.7 ms**, versus **3.18 ms** in the next, similarly shaped scenario
  using the warm table. Median within-run p95 for subsequent non-retry
  appends in the first scenario was **1.34 ms**. Switching to the second
  table plus rebuilding the visible history cost **55.1 ms**. These timings
  include counting; they do not isolate table initialization.
- `records` checked all three arms' provider-bound inputs. Every skipped
  attempt was below the eager trigger; all remaining decisions agreed in
  every field except latency. All 258 eager records also matched the earlier
  dev replay excluding latency. Outcomes remained **64/76** tool-heavy and
  **0/11** text-heavy. No requests were actually shortened.

The full replay hits both tokenizer families. Its roughly 60 MiB increase
is a process peak, **not** a per-turn charge or a predicted CLI delta.
`AgentSession::maybe_compact` and RPC's fold-capable path already call
`estimate_model_context_tokens`, which uses the same process-wide tokenizer
singletons. A warm session may already have paid for one table. The exact
work still includes counting candidate bodies separately from their enclosing
messages. Those counts are not interchangeable at token boundaries.

**Tradeoff:** a one-time pause around 0.1 s and millisecond-scale work on
large appends could be reasonable if fewer context failures or better task
completion justify them. The higher-risk costs are resident memory across
concurrent agents, premature activation, prefix-cache invalidation and extra
retrieval turns. Measure the incremental cost over folding on real validated
resume paths, then compare verified completion, recall, cache usage and
latency against folding alone. Do not enable eager initialization or remove
folding on this evidence.

### Method

Build only the local example with `cargo build --locked --release --example
adaptive_context`. Use `target/release/examples/adaptive_context` with
`startup-off`, `startup-shadow`, `startup-deferred`, then `off`, `shadow`,
`deferred` for the full corpus. Run `records` separately for equality checks.
One warm-up triple per workload; fresh process per arm; cycle all six arm
orders over 30 short and 12 corpus triples. Measure launch through exit with
`perf_counter_ns`, capture stdout and use macOS `wait4` for user + system CPU
and maximum RSS in bytes. Bootstrap paired percentage changes by resampling
whole triples 10,000 times (Python seed 4; percentile intervals). Intervals
describe run variability on this host, not different workloads. Other local
compilation overlapped sampling. A second series gave +0.14 ms short paired
wall, +0.02 MiB RSS and 94.6 ms cold catch-up. Neither is a quiet-host gate.

## Review and validation boundary

The [replay](../../examples/adaptive_context.rs) feeds scripted messages to
`Agent::run_continue_with_abort`. The synthetic provider observes `Context`
after filtering, hooks, image handling and secret screening. It hashes serialized
system prompt, tools and messages **after** observation, excludes those hashes
from measurements, and discards each canned reply before the next scripted
step. The agent transcript is checked against a separately populated in-memory
`Session`. All **258/258** paired contexts matched, including 15 repeated
attempts. This is not an HTTP wire comparison or proof of durable writes on
all surfaces. A separate check in [fold_rpc](../../tests/fold_rpc.rs) exercises
real post-turn folds, depth-two reopen and read-only shadow observation of the
validated projection. It does not skip normal integrity checks.

Review traced the production paths against [the source map](adaptive-context-spec.md#31-verified-source-map):
`stream_assistant_response` can retry within the tool loop; SDK overflow restores
the incomplete tail before compaction; RPC can reduce again after persistence.
FTUI `run_compact_command` and classic `handle_slash_compact` are explicit
operator paths, not per-attempt pressure checks. None invokes the experiment.
The synthetic retry probes are identical continuations, not induced stream-rule
interruptions, SDK overflow or both TUIs' manual-command captures.

**Hold before B/C.** `bd-a4xoy` remains open for paired optimized native
startup/RSS and validated nested v4 resume. The deferred offline experiment
does not satisfy that requirement. `bd-97nmy` tracks outstanding paired surface traces
and broader fixtures. No quality claim or default change without those checks
and the later model-specific trial. Do not relax eligibility to improve the score.

## Verification

**Deferred follow-up.** A third series after the build ended (same binary
and method) reproduced the pattern: short paired +0.14 ms, +0.04 MiB;
93.0 ms first activation, 2.99 ms next warm activation, 1.31 ms subsequent
single-turn append p95. Full-replay wall medians were 293/721/718 ms and
peak RSS 15.6/75.5/75.3 MiB (off/eager/deferred).

The shared `scripts/verify_local.sh` rerun `pi-verify-local.f4l18z48` passed
all seven lanes (45,453 passed, zero failed, 39 ignored), including five
example tests and three shadow tests. This was `cf27e16d3` plus a doc-comment
lint fix and concurrent unrelated work, not the isolated benchmark build.
The prior run had one unrelated coalescer failure (`bd-c8163`).

**Original eager experiment.**

The full local gate passed all seven lanes on an isolated checkout of
`8fb8ae1c7` (run `pi-verify-local.riac6j5n`: 45,429 tests passed, zero failed,
34 ignored). A fresh build of that commit reproduced the 258 paired attempts
and all 15 scenarios' counts and estimated savings. Resource timings above
are from the pre-commit candidate, before a documentation lint fix and an
explicit lock drop after recording the request digest.

## Reproduce

Use the pinned nightly on `PATH` and the shared Cargo target, outside a gate run.

```sh
cargo build --locked --example adaptive_context
target/debug/examples/adaptive_context records
/usr/bin/time -l target/debug/examples/adaptive_context startup-off
/usr/bin/time -l target/debug/examples/adaptive_context startup-shadow
/usr/bin/time -l target/debug/examples/adaptive_context off
/usr/bin/time -l target/debug/examples/adaptive_context shadow
```

Reverse arm order on even pairs. `records` emits content-free per-attempt JSON
followed by each case summary and a final opportunity verdict. `paired` omits
individual records. Only paired modes check request identity. The full local
quality gate remains `scripts/verify_local.sh`, separate from this benchmark.
