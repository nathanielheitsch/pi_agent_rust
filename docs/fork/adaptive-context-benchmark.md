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

## Native RPC startup and nested resume (`bd-a4xoy`)

**The deferred planner met the 5% startup and peak RSS budgets on this
replay. It still delayed the first reply.** Compared with lossless folding
alone, the large resume added a median **22.9 ms** to first text, slower in
60/60 pairs. This is local processing, not a percentage prediction for a
live model. No tools were hidden and no retrieval or reasoning was tested.

Medians on the same M4 Max. Arrows run from folding alone to folding plus
deferred observation. Bounds are one-sided 95% upper bounds on the median
paired percentage change, not differences of column medians.

| Scenario | RPC ready (ms) | Upper | Peak RSS (MiB) | Upper | Prompt to first text (ms) |
|---|---:|---:|---:|---:|---:|
| New | 34.06 → 34.00 | +0.36% | 104.97 → 105.02 | +0.14% | 48.43 → 48.86 |
| Depth two, short tail | 41.24 → 41.42 | +0.65% | 106.24 → 106.34 | +0.11% | 136.13 → 136.48 |
| Depth two, four reads | 41.60 → 41.62 | +0.61% | 108.10 → 108.48 | +0.76% | 154.43 → 177.39 |

The new and short-tail checks took 60 and 61 µs respectively. On the large
resume, the existing path had already called the O200k counter **19 times**
before observation. The planner used that same table but made **31 more
calls** for 20 visible messages, nine tool schemas, the prompt and hypothetical
reader. Median observation cost was 22.92 ms (p95 23.33 ms); paired changes
were +23.15 ms process CPU, +22.63 ms to idle and +0.43 MiB peak RSS. No
second tokenizer-sized memory increase appeared here. This does not rule
out one on a model switch or on a path that otherwise avoids tokenization.

**Cold first request, separate diagnostic.** A 59,822-byte text-only prompt
tripped the conservative byte check despite an exact planner estimate of
only 12,996 tokens against a 52,224 trigger. No prior table calls. In 20
additional alternating pairs after warm-up, median first text moved from
51.7 to 137.5 ms (+86.0 ms paired), while idle moved by only +3.1 ms paired.
The timing is consistent with moving work from after the reply to before it.
Startup and full-process memory alone would miss that regression.

**Design implication:** in an active policy, skip exact *paging* work when
there is no eligible evidence to hide. Preserve the independent overflow
and fold checks. Do not drop no-op attempts from shadow measurements or
reuse a fold token count for differently screened or framed content.

### Native method and limits

- One instrumented copy of `a9ca1c834`, default features, pinned nightly,
  optimized Cargo profile. No changes to the shipping CLI. Both arms ran
  native RPC with lossless folding enabled, a fresh profile per process and
  one measured prompt to a loopback Chat Completions fixture. Observation
  ran **after** outbound secret screening and **after** RPC readiness. It
  received only the visible request. This isolates the incremental cost of
  the first attempt, not TUI startup, repeated appends or future indexing.
- Create two explicit folds via RPC, keeping a later correction visible.
  Snapshot that JSONL, then add four native `read` results (540 generated
  lines each) and snapshot again. Reopen identical bytes within each pair.
  Stress window 65,536, reserve and recent floor 4,096 each. Only the large
  resume activated exact counting (52,456 estimated). All resumed evidence
  was protected: no trusted provenance survives this fixture's restart.
- All 120 resume pairs matched raw HTTP request bodies byte for byte, kept
  the saved prefix unchanged and sent the correction but not the archived
  text. All 60 new pairs matched after normalizing only the checked, unique
  session UUID in `prompt_cache_key`. On every resume, counters read one
  `validate_entries` call and 17 fold decodes before observation, unchanged
  immediately afterward. These are not shutdown totals. Corrupting either
  archive digest separately produced `PI_FOLD_INTEGRITY` in both arms
  without a provider call or a write to the session file.
- Freeze after pilot; one warm-up pair then 60 alternating pairs per case.
  Ready = before launch through first `get_state` reply. Peak = macOS
  `wait4` through exit after the turn. Upper bound = 37th smallest of 60
  paired changes (sign test, rounded up). Bounds describe run noise assuming
  independent pairs, not workload diversity. Other local build activity
  overlapped the run. First text and idle are diagnostics, not verified
  completion. The cold diagnostic was not part of the scored sample.
- Private host evidence: `~/orca/archives/pi_agent_rust/adaptive-native-nNvkt9dJ/`
  (`probe/`, `frozen/`, `scored/measurements.jsonl`, `summary.txt`, `cold/`).
  The analysis print format needed an escaped percent sign; no sample or
  calculation changed. This benchmark is separate from the code quality gate.

## Skip impossible paging and verify historical recovery (`bd-n45os`, `bd-yey10`)

**Keep the negative check.** The offline `recovery` arm waits for a trusted
lookup or a second complete read of the same source before doing paging
accounting. A partial read or an identical retry cannot retire edit evidence.
Without the reader it never activates. On activation it accounts for the full
visible prefix once, including the protected groups, then counts appends.
The model-switch fixture resets eligibility. This is **not** a test for
overflow: never skip the baseline pressure, fold or recovery checks. Keep
the eager arm as the denominator, including unsuccessful pressure events.

### First reply on the two problem cases

Native RPC, local scripted responses, one measured request per fresh process.
Medians in ms, except peak RSS in MiB. Compare within rows only.

| Workload | Folding only | Byte check | Eligibility first | Paired first-text delta vs folding | Guarded vs folding peak RSS |
|---|---:|---:|---:|---:|---:|
| Large first prompt | 56.9 | 185.3 | 57.7 | +0.67 ms | 105.89 vs 105.95 |
| Depth-two resume, four protected reads | 214.6 | 249.9 | 215.8 | +1.14 ms | 109.29 vs 109.17 |

- Same two inputs and method as the native probe above, instrumented copy
  of `7887af22f` plus the opportunity check. Warm up once, then cycle all
  six orders six times per workload (36 triples each). Concurrent compiler
  activity; not a comparison against earlier absolute timings. Paired median
  reductions vs the byte check: 127.2 and 34.6 ms to first text, but only
  5.2 and 35.2 ms to idle. The first case mostly changes *when* Pi counts.
- In both cases the guard saw only protected evidence. It added zero BPE
  calls, vs 12 and 31 for byte-only deferral. The resumed path still made
  19 prior O200k calls, 17 fold decodes and one validation. Matched HTTP
  bodies in every triple (same fresh-session UUID normalization as above).
  Private host evidence: `~/orca/archives/pi_agent_rust/adaptive-skip-ukgiUNEo/`
  (`probe/`, `compare.py`, `timing/triples.jsonl`, `compare.log`). This does
  not measure the cost of admitting live evidence, paging or retrieval.

### Does each simulated replacement have a way back?

Run `cargo run --locked --example adaptive_context -- recovery`. The
[offline audit](../../examples/adaptive_context/recovery.rs) uses the frozen
scenarios. All 258 provider-bound contexts and ordered selections matched
the eager arm. The guard skipped exact work on 58 attempts (vs 17 with the
byte check). All **142** selected results (134 tool-heavy, eight model-switch)
round-tripped exactly through serialized pages. Only a **separate copy**
receives descriptors. The audit checks retry identity and verifies that each
descriptor with a full 64-hex-digit locator is cheaper than its body. The
frozen policy still prices a 32-digit ordinal placeholder; the audit does
not recalculate its landing rate or measure API savings.

Each locator binds the session, entry and exact text. An independent fixture
identifies trusted sources, never a saved tool name alone. The audit rechecks
the active plain-message path, call/result witness, source permission and
whole body before slicing UTF-8. Pages are marked historical and untrusted,
bounded to 8 KiB and 2,048 estimated tokens including JSON metadata. Each
source is tested in isolation with up to eight calls; this does **not** prove
that all sources can be recovered in one turn. The audit deliberately scans
history and rechecks old masks; it is not a runtime index or a latency test.

Tests also reopen JSONL and SQLite before and after source save with external
fixture provenance. These are normal save boundaries, not crash injection.
Remaining before exposure: native origin and live-ID reservation, transactional
screening and authority changes, bounded indexing, per-turn budgets and pins,
and full reader registration. Neither this replay nor the latency results show
that a model will notice, retrieve or use the right evidence. No live provider
or default change.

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
The 15 retries above are identical continuations.

### Additional controls: saved histories and native output shapes (`bd-97nmy`)

Separate from the frozen corpus, [test-only snapshots](../../src/compaction/shadow.rs)
check **24 provider attempts** against reopened sessions. The tests retain
each request's system prompt and tool definitions, rebuild its messages, run
read-only shadow accounting and compare the serialized context byte for byte.
This tests the message projection, not independent regeneration of the schema
or two live provider runs. Payloads are in memory only in the fixture harness;
they are not pressure records. Unknown provenance stays protected on reopen.

| Scripted path | Attempts | What has to match |
|---|---:|---|
| [Stream interruption](../../src/agent_tests.rs) | 2 | Original input, then input plus durable directive. No discarded draft or attempted write. |
| [SDK overflow](../../src/sdk/tests/recovery.rs), no older history | 3 | Input, write pair, then read pair on the failed request. Stop without retry. |
| SDK overflow with older history | 5 | Same three stages plus a summary reconstructed from the old prefix and a retry from the new projection. Neither tool runs twice. |
| [Classic](../../src/interactive/perf.rs) and [FTUI](../../src/interactive_ftui.rs) | 4 | Each manual fold and unfold calls no provider. The next SDK prompt uses the reopened view, and the reply is saved. |
| [Native lookups](../../src/agent_tests.rs) | 10 | Image input and each successive prefix of nine real tool calls in a generated workspace. |

The native control separately forces pressure (2,048 window, 1,024 reserve,
zero recent floor). Only four results are selected: a superseded full read,
complete grep, find and plain ls. A partial read, current full read, fixture-
pinned ls, limited grep and ls with assistant text stay visible. The pin is
a fixture annotation, not a live pin implementation. **The partial read has
no result metadata.** Absence of truncation metadata cannot establish complete
coverage: carry trusted coverage from native execution or leave the earlier
anchors protected. No message is actually hidden. Do not pool this one
deliberately pressured case with the opportunity rate above.

**Decision:** proceed to an isolated source-identity and retrieval experiment
(B-1, `bd-rfn3v`). Keep paging off and retain folding. Before hiding a body, prove
that its reference survives save/reopen and fails closed on authority changes.
Do not relax eligibility to improve the score or infer coding quality from
successful replays.

## B-1: live result identity

The two [`observation_binding` tests](../../src/agent_tests.rs) (`bd-rfn3v`)
ran a scripted agent against a generated file using the native `read` tool.
The test compared the live pair with the next provider request, reserved a
session-scoped entry ID before saving the result, then bound its parent at
ordered append. The reference covers the exact rendered UTF-8, including
line numbers, not the original file. No reader, projection or additional
durable record was installed.

| Experiment | JSONL | SQLite |
|---|---|---|
| Failed save, reopen before commit | Only the prompt | Only the prompt |
| Drop a pending flush before writer handoff | Admission blocked | Not exercised: synchronous transaction |
| Commit, simulate lost acknowledgement, retry and reopen | Exact text, four entries | Exact text, four entries |
| Retry after a later descendant | No change to leaf, entries or autosave metrics | Same |
| Sibling, fork, conflicting parent, changed call or altered result | Refused without navigation | Same |

**Limit:** the test retained a small binding witness across reopen, including
the entry ID and original call digest. It supplied the native coverage and
permission decisions. This proves identity survives the real stores, not
that a reference alone recovers trusted evidence after process restart.
The resolver walks the test branch; it is not a bounded production lookup.
B-2 (`bd-38kmj`) must drop the witness, bound cold hits and misses, and
refuse sources whose origin cannot be validated. Keep folding and leave
all bodies visible. No task-quality or resource gain was measured here.

## B-2: cold lookup

**Decision (`bd-38kmj`): keep folding; do not expose a reader or hide
results.** Finding the right bytes worked. Establishing that the bytes
came from a complete, direct, unmodified native read did not. The proposed
lookup also stops working once the branch exceeds its ancestry budget.

### What survived a cold reopen

The [`observation_binding::cold` tests](../../src/agent_tests.rs) persisted
an early read, folded the prefix twice, saved, appended 512 more call/result
pairs and saved again. Only the ordinary session path and a trial token
crossed the function boundary. No B-1 witness, second archive, observation
cache or picker lookup was needed. A zero-entry cache models total eviction.

The 68-character trial token uses `obs_` and unpadded base64url of a random
16-byte entry UUID plus a 32-byte digest. The UUID is a **reversible routing
hint**, not a secret or a grant. The digest covers the B-1 locator (session,
entry and exact text) and ordered pair metadata including the call, parent
and timestamps. This is a separate test encoding, not a published handle.

| Check after reopening | JSONL and SQLite |
|---|---|
| Early reference under two folds, repeated lookup | Structural match, 1,033 ancestry rows, one result body per lookup, zero additional archive decodes |
| Absent UUID or malformed token | No ancestry walk or source hashing |
| Wrong digest for an existing UUID | One candidate body checked; no match |
| Sibling branch, altered same-length path or body | No match |
| Body over 64 KiB | Rejected before screening or hashing |
| 2,048 vs. 2,049 ancestry rows | Match at the cap; refusal at the next row before touching the body |

The probe checks canonical rows through the existing session index in memory,
not the shared session picker. It walks parent links to the root on each hit
and admits only a narrow flat call shape with at most 4 KiB of serialized
metadata. Native fold validation at session open is unchanged; only the
additional lookup work was counted. No startup, fleet or quality claim.

### Why a match is insufficient

With the same read arguments and a fixed clock, the agent recorded identical
serialized result rows for a direct two-line read, a forwarded nested eval-host
read, and a three-line file read limited to two lines **after a simulated hook
removed the continuation notice**. The unmodified partial output differed,
but had no `details`. The test explicitly forwards the nested output to the
recorder; nested execution by itself did not append a direct result. This is
an ambiguity at the recording boundary, not evidence of a live bypass.
Neither a digest nor the absence of `details` proves how the result was made.
The probe reports only internal work and match status, never evidence.

### Cost and limits

One fixed 8,192-byte read descriptor, in tokens (not a corpus average):

| Token table | Phase A ordinal | B-1 digest | B-2 routed |
|---|---:|---:|---:|
| O200k | 33 | 60 | 70 |
| Cl100k | 34 | 60 | 74 |

Reprice the corpus before using Phase A savings to predict a live result.
Separate [offline controls](../../examples/adaptive_context/recovery.rs)
searched only synthetic metadata (1,024 rows, 512 bytes per row, 256 KiB
total, 20 hits), distinguishing truncation from a complete miss. Serialized
pages including escaping and cursor fit 8 KiB and 2,048 tokens; without BPE
the experiment charges one token per byte. No cold match feeds these controls.

`bd-jtpnj` tracks the decision: retain folds alone or review trusted origin
at execution and a durable, bounded way to validate ancestry. Do not infer
authority for old transcripts, silently add a sidecar, or proceed to B-3.

## Verification

**B-2.** `scripts/verify_local.sh --json` run `pi-verify-local.i2jabdop`
on `c2a847394` plus the experiment passed all seven lanes (45,507 passed,
zero failed, 41 ignored). The fixture loop and pricing allocations were
adjusted during the check lane, before Clippy and tests. Supplemental
`cargo test --locked --no-default-features --features sqlite-sessions --example adaptive_context recovery::tests::`
passed all seven recovery tests without BPE. Omitting `sqlite-sessions`
failed to compile unrelated memory and session-index imports (`bd-0c5lo`).

**B-1.** Shared `scripts/verify_local.sh --json` run `pi-verify-local.ycwc8du2`
on `d1e0d2738` plus these tests and concurrent session-save changes passed
all seven lanes (45,495 passed, zero failed, 41 ignored), including both
store cases and the partial-read control.

**Additional controls.** `scripts/verify_local.sh` run `pi-verify-local.3ypg1ms8`
passed all seven lanes on `b425a04f9` plus the replay tests (45,484 passed,
zero failed, 41 ignored). The 24 attempts are assertions inside five tests,
not 24 independent trials.

**Eligibility and recovery.** Shared `scripts/verify_local.sh` run
`pi-verify-local.s9dh44rp` passed all seven lanes on `7887af22f` plus this
experiment and concurrent resource work (45,473 passed, zero failed, 40
ignored). All 11 adaptive example tests passed. The test suite exercises
the first tool-heavy case and all controls for recovery; the separate
`recovery` command above exercises all 15 scenarios. The earlier unrelated
PageDown timeout (`bd-kca9e`) passed in both subsequent test runs.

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
