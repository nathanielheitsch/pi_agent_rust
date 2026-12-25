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

**Hold before B/C.** `bd-a4xoy` tracks cheaper accounting and paired native
startup/RSS including nested resume. Try a conservative byte upper bound before
initializing a tokenizer, share counts on append, and separately measure any
first-pressure catch-up. `bd-97nmy` tracks outstanding paired surface traces
and broader fixtures. No quality claim or default change without those checks
and the later model-specific trial. Do not relax eligibility to improve the score.

## Verification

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
