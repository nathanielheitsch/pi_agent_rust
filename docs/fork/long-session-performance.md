# Long-session performance spec (bd-c25jr)

Baseline: `78cd2214e` on `main`. This spec applies ideas from
[Pi-Bolt](https://github.com/opensec-git/Pi-Bolt/tree/8a86235660ceaa18098a7846a497a261a092def3)
to the native FTUI, Responses provider and RPC. The comparison is between
Rust implementations; upstream measurements are not Rust speedup estimates.

## Scope anchor and corrections to earlier planning

The fork scope of record (`docs/fork/README.md`, top section) governs: a
performance claim is only real with a landed measurement; no capability is
kept merely because it exists. Three corrections to the earlier plan are
binding:

1. **"Encoding" means provider JSON serialization** — converting the
   conversation into the provider request body and serializing it to bytes. It
   does **not** mean BPE/tokenizer work (`src/bpe.rs` is untouched) and does
   not mean prompt caching or `prompt_cache_key` (gh #188, server-side affinity,
   orthogonal — keep as-is).
2. **The stats target is the RPC `get_session_stats` path**: `session_stats` at
   `src/rpc.rs:14741`, which today calls `session.to_messages_for_current_path()`
   (full model replay) on every call. The FTUI status fast path
   (`status_snapshot_usage`, `src/interactive/conversation.rs:237`) is a
   *different* consumer and is already landed; do not conflate them and do not
   regress the FTUI path.
3. **`Session::entries` is public** (`src/session.rs:3003`). No cache keyed
   solely on entry length, leaf id, or a pointer/identity guess is acceptable —
   those keys go stale silently (edits, folds, branch switches, rewind can all
   preserve length or leaf while changing content). Prefer **direct borrowed
   ordinary-path stats**: walk `entries_for_current_path()` borrowed in place.
   Only if a reliable generation/revision signal exists for the projection may a
   cache be added, and it must invalidate on every mutation that can change the
   projection (append, fold admission, unfold, context edit, rewind, branch
   switch, fold-replay failure). When no reliable generation exists, the correct
   behavior is the fallback, not a stale cache.

Hard constraints for every work stream: no `unsafe` (`#![forbid(unsafe_code)]`
holds), no QuickJS/extension/plugin work, no durability changes (autosave
metrics, WAL sync, flush counters, durability modes are preserved exactly),
no changes to bounded tool parsing (`src/tools.rs` discovery counters and byte
caps) or build policy (`Cargo.toml` profiles, `.cargo/config.toml`).
Speculative compiler/layout changes (arena line storage, `#[repr]` tweaks,
Fenwick indices) only with benchmark evidence that the simple version is
insufficient. Lossless folding semantics and fold-replay fail-closed behavior
(`try_to_messages_for_current_path` returning `Result`) are preserved.

## Baseline evidence to beat

PTY echo, 4000 synthetic messages with identical last 20, older Markdown
answers grown 5 → 35 paragraphs: median input-to-PTY latency was 3.81 ms vs
17.17 ms on an M4 Max. These are two workloads on the same baseline, not a
before/after speedup or a frame-time measurement. The paired PTY example
below supersedes this initial diagnostic.

---

## Owner 1 — `src/interactive_ftui.rs`: viewport-first rendering + incremental streaming Markdown

**W1a — viewport-first bounded assembly** (`src/interactive_ftui/viewport.rs`).
The old `conversation_text` cloned the full transcript before slicing. Keep
the exact cumulative row ends of measured blocks instead. One
`conversation_window` call updates the heights, records `rendered_total_lines`
for scroll clamping, and resolves the tail-relative window at the actual
frame width. Copy only the overlapping styled rows. A cold layout or resize
still measures all entries. A warm frame uses binary search, not a full
height scan; pending cards must refresh with the spinner. Recheck revisions
on in-place changes and grouped reads, preserving unchanged heights. Measure
active cards separately from the unchanged typing path.

Keep at most 2,048 styled rows or the visible working set of whole blocks
if larger. This is not a hard byte cap: one visible answer can be very long.
Eviction must never change scroll offsets or make a viewport spanning a
large answer and a short prompt re-render both on every keystroke.
`conversation_text` remains a test-only wrapper.

**W1b — incremental streaming Markdown** (`src/interactive_ftui/streaming.rs`).
Only checkpoint complete, independent paragraphs ending in a blank line.
Unresolved references, lists, fences and other ambiguous constructs stay in
the suffix. Preserve the renderer's inter-block spacing and wrapping. Reuse
stable rows on append; on non-append mutations reset the layout, including
same-length replacements. Invalidate on width or spacing changes.

Compare styled rows to a full `render_streaming` at every tested prefix.
Measure the growing suffix separately for prose, inline markup and fenced
code. Cost may still grow with the unfinished suffix; do not describe fallback
numbers as incremental speedups. Don't ship a new rendering mode to users
unless differential checks and the PTY comparison succeed.

### Acceptance tests (owner 1)

- Existing render-cache, scroll, and theme-flush tests keep passing unchanged:
  `render_cache_leaves_streaming_tail_uncached` (`:20638`),
  `render_cache_is_dropped_when_the_body_width_changes` (`:21111`),
  theme-change flush (`:20659`).
- **Per-prefix differential tests**: for a fixed transcript and scroll offset,
  `conversation_window` output is identical to the corresponding slice of
  a fresh uncached build — across append-only growth, width change,
  entry revision bumps mid-window, and >65535-line transcripts (the u16
  saturation case).
- **Streaming differential**: streamed-then-settled final render equals
  single-shot `md.render` for the same text, across fixtures with unterminated
  fences, CJK, tables, code blocks, `$`-math, and partial emphasis; chunked
  delivery produces the same final lines as single-shot delivery.
- Tail-follow scroll preserved: appends while scrolled-up do not yank the view;
  resize at arbitrary frame sizes (first frame, no prior `Event::Resize`)
  renders correctly.

---

## Owner 2 — `src/providers/openai_responses.rs`: reuse of converted and serialized stable inputs

Reuse an ordered, settled prefix of provider **input items**, stored as owned
compact JSON. Keep one bounded entry per provider, not a second tree of
converted messages. Recompute instructions, options, tools and all other
fields each request. No changes to the public fresh builder's wire format.

- Validate exact conversion inputs, including origin and order. A retained
  `Weak` can prove identity for immutable `Arc` values; a bare address cannot.
  Ordinary CLI secret screening may detach the allocations, so compare
  content as well. Reject ambiguous assistant-to-assistant merge boundaries.
- A hit saves repeated conversion and serialization of the prefix, not the
  cost of validating it or emitting the complete HTTP body. This is not an
  O(tail) request or a reduction in network bytes.
- **Correctness preconditions (all must hold or bypass the cache):**
  - No pending/streaming message in the context (a streaming reply is never
    reused);
  - No `before_provider_request` rewrite in flight for that request — a rewrite
    invalidates byte reuse for it; fall back to fresh conversion + fresh
    serialization, fail-open semantics unchanged;
  - Position-dependent converter state (cache markers on latest messages,
    tool-id handling) is recomputed outside the cached region;
  - The cache stores owned converted items; borrow lifetimes must not leak
    across requests.
- Bound the cache: one live entry per session/provider (latest request order
  only) is sufficient; do not build a multi-table eviction LRU without evidence.
- Applies to both the plain Responses path and the Codex stream path (same
  builder, different field set — cache the input items, not the whole request,
  since Codex/non-Codex fields differ).

### Acceptance tests (owner 2)

- **Byte-parity oracle (mandatory before any timing claim)**: cached-path
  request JSON is byte-identical to fresh-conversion JSON for: repeated requests
  on a growing session; post-compaction; post-branch-switch; with a pending
  streaming message present (must bypass); with an active
  `before_provider_request` rewrite (must fall back and still serialize
  correctly).
- Existing `provider_streaming` fixtures pass unchanged.
- In-module comparison probe (owner 2 supplies it, since the cache is private):
  conversion + serialization time on a synthetic 4000-entry context, cached vs
  uncached, alternating order. If reuse yields no measurable win, the honest
  outcome is "no change needed" with the measurement recorded.

---

## Owner 3 — `src/rpc.rs`: RPC session stats without full replay

`get_session_stats` calls `session_stats` under the existing session locks.
`borrowed_stats` walks the active path once using `entries_for_current_path()`.
It counts assistant messages, tool-call blocks and usage in chronological order
without cloning message bodies or building the model transcript. Custom
**messages**, visible or hidden, count as user messages; custom metadata does
not. Bash executions count as user messages unless `excludeFromContext` is
boolean true. Branch summaries and summary message payloads count as user
messages. Sibling branches do not contribute. No stats cache or generation
counter is added; each call reads current entry contents. This remains a
linear scan with a vector of borrowed entry references, not an O(1) lookup.

A compaction, fold/unfold overlay, or `rewind` custom row on the active path
defers to the same full model projection through its fallible accessor,
`try_to_messages_for_current_path()`. Checkpoint markers alone do not affect
message totals. A failed fold replay returns an RPC error instead of successful
stats for a truncated path. The success payload builder is shared and reads
live autosave metrics as before; session identity, durability mode, pending
counts, flush counters, `persistenceStatus` and `uxEventMarkers` are unchanged.
`src/session.rs`, `last_assistant_text`, and the FTUI status path are unchanged.

The in-module `session_stats_*` tests compare the complete success payload
with the pre-change replay oracle. Fixtures cover mixed messages and metadata,
same-length Bash exclusion edits, branch switches with compaction on only one
branch, checkpoint/rewind, fold/unfold, corrupt fold replay, and persistence
fields before and after a manual flush.

On a quiet host, use the pinned nightly and shared canonical target (no
concurrent gate or build). Record host, toolchain, features, test profile,
source identity and target directory with the raw output:

```sh
cargo test --locked --lib long_session_perf_ -- --ignored --nocapture --test-threads=1
```

The `long_session_perf_rpc_get_session_stats_4000_messages` probe builds 2,000
user/assistant pairs and clones that history for an admitted fold retaining
about half the messages. It checks full payload parity for both lanes before
timing. Each lane measures eight alternating AB/BA pairs, with eight stats
calls per arm using `black_box`: A runs full model replay and B runs the
production stats function. Both build the same RPC data payload. Output records
raw batch nanoseconds, order, call counts, entry counts, projected counts and
serialized sizes; divide each batch by its call count for per-call timing.
Results measure in-process payload construction, including fold replay in both
folded arms, not RPC transport, disk, a rendered frame or a TypeScript
comparison.

---

## Owner 4 — offline comparative benchmark suite

The PTY example (`examples/long_session_perf_probe.rs`) runs the production
executables. In-module `long_session_perf_` probes exercise private paths
against their original algorithms, not replicas of them in the example.

```sh
cargo build --locked --example long_session_perf_probe
target/debug/examples/long_session_perf_probe --baseline "$BASELINE" --candidate "$CANDIDATE" \
  --baseline-commit "$BASE_SHA" --candidate-commit "$CANDIDATE_SHA" \
  --binary-profile release --binary-features default --sizes 20,1000,4000 --pairs 8 --quiet-host
```

Use two distinct prebuilt binaries with verified matching profiles/features.
The probe hashes them; the profile and feature labels are operator declarations.
Each arm uses a clean home, loopback provider configuration and an unsent
draft. No model call is needed. One warm-up per binary and workload precedes
recorded pairs. The PTY checks landmarks and echo, not full frame equivalence.

### Requirements

- **Matched histories**: run both binaries against the same generator. Include
  20, 1,000 and 4,000 messages plus a 4,000-message case where older answers
  grow from 5 to 35 paragraphs and the final 20 messages are identical.
- **Controlled PTY echo latency and RSS**: spawn the binary in a PTY with echo
  off, wait for the tail marker, type keys, measure keystroke-to-output
  latency and sample RSS. Distinguish a point sample from a sampled peak.
- **Streaming / long answers**: measure growing replies at 8 and 32 KiB
  in 256-byte increments. Compare average layout cost per chunk; exclude
  network and terminal output.
- **Repeated requests and stats**: exercise the RPC `get_session_stats` path
  (owner 3) and request-build path (owner 2) repeatedly on the long session;
  report medians.
- **Lifecycle and correctness checks**: every timing lane first passes its
  equivalence gate (byte-identical request bodies, byte-identical rendered
  windows, identical stats payloads) — no timing number is reported without
  equivalence. Session open/edit/resume/quit lifecycle runs clean; no orphan
  processes; exit codes checked.
- **Practical stress extensions**: resize during streaming, scroll-up during
  appends, fold-then-resume, branch switch mid-session, and a >65535-line
  transcript smoke case.
- **Methodology controls (mandatory)**: alternating AB/BA order per sample
  pair, medians of ≥8 samples, environment fingerprint (toolchain, features,
  profile, commit, target dir) printed like `scripts/verify_local.sh` run dirs,
  quiet-host precondition, raw data to the coordinator's private archive — not
  the repo. **No timing assertions in committed code**; thresholds live in the
  report, not in tests.

### Acceptance criteria (owner 4)

- Harness runs offline, deterministically, from the repo tree, on the pinned
  nightly, without the gate lease held by another process.
- Produce echo latency and RSS from the paired PTY run and layout, request
  and stats costs from the filtered in-process run. Report profiles separately.
- Stress extensions all pass (no hangs, no panics, correct exit).

---

## Cross-cutting acceptance criteria

- **AC1**: PTY echo (4000 msgs, identical last 20, 35-paragraph history) median
  input-to-PTY latency returns toward 3.81 ms — target ≤ 2x that value, stated
  as measured, not hoped.
- **AC2**: offline paired benchmark shows warm settled-window assembly
  stays nearly flat: 4x history size yields <1.5x slice time, while full
  assembly scales roughly linearly.
- **AC3**: streaming per-delta render cost does not grow quadratically: 4x
  reply length yields <2x per-delta time (or the documented fallback with its
  numbers).
- **AC4**: all existing render-cache, scroll, status-projection,
  provider_streaming, and RPC tests pass unchanged; new differential tests
  (slice-vs-full, streamed-vs-settled, cached-vs-fresh request bytes,
  stats-vs-replay) added and green.
- **AC5**: full `scripts/verify_local.sh` green at landing; the report cites the
  run directory. `--fast` is diagnostic only; never report a hand-picked subset.
- No mandatory timing assertions in committed test code — measurements are
  evidence in reports, correctness is the assertion.

## Validation and measurement expansion

The coordinator runs the differential tests, then the in-module probes and
paired PTY harness separately from any active builds. Full local verification
is `scripts/verify_local.sh` on the pinned nightly with the shared canonical
target dir and cache lease; `build.jobs`, profiles, and toolchain are not
overridden. Check the staged UBS delta and module reachability before commit.

## Risks and fallbacks

1. **Viewport slice changes scroll feel** (tail-follow jitter, boundary
   off-by-one). Fallback: full assembly behind a gate until differential + PTY
   checks pass; default-on only on evidence.
2. **Streaming split produces visibly different mid-stream output.** Fallback:
   full-tail render with skip-if-unchanged cache. Never ship a visual
   regression; the frozen-prefix stability differential is the oracle.
3. **Request reuse cache serves stale bytes** (edits, folds, branch switches,
   hook rewrites). Mitigation: path-projection keys, settled-boundary-only
   reuse, hook bypass, byte-parity oracle before any timing claim.
4. **Stats path diverges from replay** (projection semantics drift, e.g.
   Custom-message counting). Mitigation: field-by-field differential against the
   replay path as the test, not as review.
5. **Benchmark noise.** Alternating order, medians, ≥8 samples, quiet host; if
   variance exceeds ~15% per pair, re-run rather than report.
6. **u16 saturation / >65535 lines.** The slice mechanism is the mitigation;
   the stress extension proves it. Never regress to whole-document text plus a
   `Paragraph::scroll` offset.

## Results — 2026-12-25, `9b121df24`

**Typing no longer slowed down as the hidden history grew in this test.**
On the longest workload, median keystroke-to-PTY output went from 24.85 ms
to 1.14 ms. The candidate had the lower per-process median in all 16 pairs
at each of the three long-session workloads. The short control was close
(11 of 16 wins). Opening a large session still requires measuring its rows.

### Matched optimized Rust executables

| Messages / paragraphs per older answer | Echo p50 ms, old → new | Echo p95 ms, old → new | Sampled RSS MiB, old → new | Launch to tail ms, old → new |
|---|---:|---:|---:|---:|
| 20 / no older answers | 1.27 → 1.19 | 1.54 → 1.46 | 40.2 → 40.3 | 652 → 652 |
| 1,000 / 5 | 4.45 → 1.17 | 5.71 → 1.47 | 46.7 → 44.3 | 670 → 670 |
| 4,000 / 5 | 13.96 → 1.21 | 17.80 → 1.50 | 64.8 → 52.5 | 693 → 687 |
| 4,000 / 35 | 24.85 → 1.14 | 28.49 → 1.43 | 131.6 → 69.9 | 770 → 756 |

Two runs of the PTY command above, each with eight alternating pairs, one
warmup per binary per workload, identical final 20 messages, 120×40 PTY,
24 unsent keys 35 ms apart. All 128 measured processes exited successfully.
Echo percentiles use nearest rank over 384 keys per binary per workload;
RSS is the median of each process's maximum at 0/8/16/24 keys, **not** a
continuous peak. Launch is the median time to the transcript marker under
this harness, not a general startup measurement. The two long/35 echo p50s
were 24.57 → 1.14 and 25.15 → 1.14 ms. The 21.7× ratio uses unrounded
pooled p50s. Differences in the earlier exploratory harness are not speedups.
These runs exclude terminal display latency, model inference and network I/O.

Apple M4 Max, macOS arm64, pinned nightly `908501772`, shared `target/`,
default features, local `cargo build --locked --release --bin pi`. Baseline
is the preserved `fd6bc5e15` preview, not the planning checkout. Intervening
source changes outside this patch are the offline compaction shadow module;
Cargo profiles and lockfile match. The probe was built in dev, from the
candidate checkout with unrelated issue metadata dirty. Binary SHA-256:

- `fd6bc5e15`: `c371c1b463016ce4cdc8477b5fb1d9b6908ea4cfe7f61fe029c06bd3964bfbb7`
- `9b121df24`: `8c41a3a5ad3fd8ef990747aead7834fba4cd12e1c900e0eb67b26baed4077d66`

Two preliminary runs with a symbol-retaining candidate are excluded.
For the matched build, `DYLD_FALLBACK_LIBRARY_PATH="$(rustc --print sysroot)/lib"`
and `SOURCE_DATE_EPOCH="$(git show -s --format=%ct HEAD)"` applied only to
the candidate Cargo invocation. Both Mach-O executables have 291 symbol
entries. The underlying build-tool packaging issue (`bd-q2o1e`) remains open.

### In-process comparisons (unoptimized test profile)

These compare algorithms inside `9b121df24`, **not** optimized executable
latencies. Medians of eight alternating pairs, normalized per call or per
256-byte delta. All five ignored probes passed their equality checks.

| Work | Reference | Candidate |
|---|---:|---:|
| Warm window, 1,000 / 4,000 messages | 3,490 / 13,826 µs | 5.78 / 5.64 µs |
| 4,000 messages, append / spinner / grouped read | 13,673 / 13,631 / 13,672 µs | 11 / 11 / 83 µs |
| Prose, 8 / 32 KiB | 262 / 981 µs | 36 / 33 µs |
| Inline markup, 8 / 32 KiB | 491 / 1,898 µs | 51 / 52 µs |
| Fenced code fallback, 8 / 32 KiB | 815 / 3,176 µs | 820 / 3,181 µs |
| RPC stats, ordinary / folded | 0.772 / 67.00 ms | 0.078 / 67.16 ms |

Request body construction (ms), detached 4,000-message histories, fresh →
cached. Growth appends two messages. Mixed includes reasoning, tool calls,
results and signed answers. Each pair compared the full serialized bytes.

| Provider / history | Repeat | Growth | Cold |
|---|---:|---:|---:|
| Responses / text | 39.85 → 0.59 | 39.98 → 0.61 | 39.92 → 42.09 |
| Codex / text | 39.99 → 0.61 | 39.98 → 0.62 | 39.94 → 42.12 |
| Responses / mixed | 32.80 → 9.80 | 32.89 → 9.82 | 32.84 → 44.68 |
| Codex / mixed | 32.76 → 9.78 | 32.76 → 9.82 | 32.77 → 44.68 |

Cold mixed construction costs about 36% more; a single subsequent hit more
than repays that cost on these fixtures. Reuse can be bypassed entirely,
including for hooks, media, uncertain completion and conservative size
limits (8,192 messages, 32,768 items, 16 MiB accounted storage). Settlement
relies on Responses API tags, usage and stop reason, not an explicit flag.
Fenced-code-only streams and folded stats retain the original work.

### Validation and provenance

`scripts/verify_local.sh` passed all seven lanes on the candidate changes
before commit, including provider streaming, resize during streaming, scrolled
tool completion, >65,535 rows, fold resume and active-branch statistics.
Run directory: `/private/var/folders/t0/g6z9d6f56dq3d6jnxzxxm61h0000gn/T/pi-verify-local.3_62scve`.
The staged UBS delta and reviewer self-tests passed; whole-file inventory
is tracked separately as `bd-5xbvz`. The review document exceeded its old
4 MiB cap. The new 8 MiB cap is boundary-tested; the 10,000-record limit
and individual finding checks remain in force.

Local evidence: `~/orca/archives/pi_agent_rust/bolt-perf-4qgGlw86/` (`matched1.json`,
`matched2.json`, `matched-build.log`, `final-probes.log`, `gate1.log`,
`worker-receipts.txt`). No private histories or remote model calls were
used for these benchmarks.

## Follow-up — 2026-12-25, bd-vpiqe

Compared the Rust implementation at `13c05c617` with the follow-up on
`cf27e16d3` using the same three offline probes in the unoptimized test
profile. After the gate finished, ran candidate, baseline, baseline, candidate
serially on the same Mac. Each run alternated fresh and optimized paths for
eight pairs. These are the medians of **16 optimized samples per version**,
not a comparison against TypeScript, network latency or release builds.
All four runs passed the full-render, replay and request-byte checks.

| Work | Before | After | Speedup |
|---|---:|---:|---:|
| Repeated closed Rust fences, 8 KiB, per 256-byte update | 823 µs | 70.2 µs | 11.7× |
| Same, 32 KiB | 3,222 µs | 70.5 µs | 45.7× |
| Repeated folded RPC stats, 4,000 messages, per call | 67.36 ms | 14.54 ms | 4.63× |
| Responses mixed, repeat / append | 9.86 / 9.88 ms | 1.66 / 1.67 ms | 5.94× / 5.90× |
| Codex mixed, repeat / append | 9.84 / 9.90 ms | 1.66 / 1.72 ms | 5.94× / 5.74× |
| Responses / Codex mixed, cold | 45.05 / 45.30 ms | 36.66 / 36.72 ms | 1.23× / 1.23× |

- Streaming commits independent triple-backtick blocks followed by a blank
  line. An open block still renders as a whole. Ambiguous delimiters,
  references and special renderers retain the conservative fallback. At
  32 KiB, prose and inline markup stayed near 33 and 52 µs per update.
- A session can reuse one validated base archive projection (up to 4 MiB
  source JSON and 4,096 projected messages, not a heap-size guarantee).
  The cache matches the exact immutable archive allocation and relevant
  metadata. Live prefix comparison, suffix replay and persistence reporting
  still run. Clones start cold. Ordinary stats stayed near 76 µs per call.
- Detached thinking and tool blocks compare individual fields instead of
  re-encoding whole blocks. Tool arguments still compare exact serialized
  bytes. Cold mixed requests take about 19% less time than before, but
  still about 12% more than fresh construction without caching (~32.7 ms).
  Text-only cold construction stayed near 42 ms.

Reproduce at each revision using the pinned nightly and the shared target:

```sh
cargo test --locked --lib -- --ignored --test-threads=1 --nocapture \
  long_session_perf_streaming_layout long_session_perf_responses_input \
  long_session_perf_rpc_get_session_stats
```

`scripts/verify_local.sh` passed all seven lanes on the rerun
(`pi-verify-local.f4l18z48`). The sole first-run failure was an unrelated
batch-drain timing assertion (`bd-c8163`); it passed 12 isolated runs and
the unchanged full rerun. Local evidence:
`~/orca/archives/pi_agent_rust/bolt-followup-t8HfrFxy/` (`paired2.log`,
`base{2,3}.log`, `final{2,3}.log`, `gate{1,2}.log`, `retry.log`,
`delta3.log`, `worker-receipts.json`).

## Open code blocks, live fold checks and cold tool calls — bd-i41ae

One growing Rust code block now costs about 26 µs per 256-byte update at
both tested sizes. This measures layout, not terminal output or inference.
On 4,000 messages, repeated folded RPC stats fell below 1 ms on the text
fixture. These are Rust **unoptimized test-profile** results on one arm64 Mac.

| Work | Baseline | Candidate |
|---|---:|---:|
| Open Rust block, 8 KiB, per update | 225.6 µs | 26.45 µs |
| Open Rust block, 32 KiB, per update | 863.8 µs | 26.25 µs |
| Repeated closed Rust blocks, 32 KiB, per update | 71.0 µs | 70.1 µs |
| RPC stats, ordinary / folded | 0.077 / 14.44 ms | 0.076 / 0.87 ms |
| Responses mixed, cold / repeat / append | 37.49 / 1.67 / 1.70 ms | 35.82 / 1.67 / 1.68 ms |
| Codex mixed, cold / repeat / append | 37.36 / 1.69 / 1.71 ms | 35.59 / 1.67 / 1.69 ms |

- Inside an eligible open fence, only the last source line and appended text
  need rendering. The language header and complete rows are provisional: a
  backtick, carriage return, `[`, `$` or `*` forces a reparse. Closing a
  block can still cost a full render. The fixture repeats short lines; a
  growing single line, special renderers and ambiguous Markdown do not get
  this guarantee.
- Fold checks compare ordinary user text and text-only assistant turns
  directly, including timestamps, signatures and usage. Uncertain or unequal
  pairs still go through the previous JSON comparison. No new transcript
  cache was added. Tool-heavy archives may see less benefit.
- Cold construction reuses tool argument JSON captured from the very same
  message and block. The fresh control also ran faster in the candidate
  series, so the full cold difference cannot be attributed to this change.
  Median paired **cache overhead** (cold minus fresh) fell from 3.99 to
  3.17 ms for Responses and 3.99 to 3.03 ms for Codex. Cold construction
  still cost about 9–10% more than fresh. No warm speedup is claimed.

Baseline: `8daa7fcaa` plus only the new `open` fixture in
`long_session_perf_streaming_layout`. Candidate: this patch. Run the three
probes above with the pinned nightly `908501772`, default features and shared
`target/`. After one preliminary run each, the archived test executables ran
serially in candidate, baseline, baseline, candidate order before the gate.
Each run alternated the reference and optimized algorithms for eight pairs.
Table entries are medians over 16 optimized samples per version. All four
runs passed styled-row, statistics payload and request-byte equality checks.

Local evidence: `~/orca/archives/pi_agent_rust/bolt-round3-Cxh5YlDQ/`
(`probe.diff`, `*.fingerprint`, `base{2,3}.log`, `candidate{2,3}.log`,
`focus1.log`, `gate1.log`, `delta2.log`, `released.json`).
`scripts/verify_local.sh` passed all seven lanes (`pi-verify-local.ndk41qcf`;
45,457 reported passes, zero failures, 39 ignored). The staged UBS delta
passed after individual review. Whole-file inventory remains tracked in
`bd-5xbvz`.

## Saved workflow and native tools — bd-5lf9m

**What changed.** JSONL full rewrites move entries out of the worker's
snapshot rather than cloning every new row. The index counts messages and
keeps the last non-null name directly from the merged entries, not stale
session state or another finalized copy. Parent-first rows need no child
lists or ready queue. Out-of-order rows still use stable topological repair.
Duplicate/conflicting IDs, missing parents and cycles remain errors. No lock,
file sync, directory sync, generation sync or index commit was deferred.

### Isolating the save change

Baseline `ba1ad6899` vs that source with only `src/session.rs` and
`src/session_index.rs` changed. Same arm64 Mac, pinned nightly, default
features, locked offline Cargo release profile. Twelve pairs per workload,
alternating first arm, fresh roots, no retries. Times in ms; delta is the
median of candidate minus baseline **within pairs**.

| Operation | Baseline | Candidate | Delta | Candidate lower |
| --- | ---: | ---: | ---: | ---: |
| First save, 10,000 messages | 195.29 | 185.17 | −9.97 | 11/12 |
| First small save, empty root | 43.87 | 43.61 | +0.12 | 6/12 |
| New small session, populated root | 19.48 | 18.95 | +0.40 | 5/12 |
| Subsequent save, median of eight | 15.07 | 15.02 | −0.07 | 8/12 |
| First indexed list | 1.93 | 2.22 | +0.31 | 4/12 |
| Second indexed list | 1.84 | 1.71 | +0.02 | 6/12 |

`session_workload_bench --mode prepare --messages 10000 --target-tokens 1200000
--session <fresh.jsonl>` includes runtime construction in save time, not
message generation. Checked message content equality, row counts, unique
IDs, parent order and file sizes. `--mode index --append 8` checks both rows
and counts on both lists. **Only the large save showed a consistent gain.**
Neither workload measures rewriting a populated 10,000-row file.

Three separate candidate index traces (`RUST_LOG=pi_persistence=trace`) put
the first SQLite connection at 23.0 ms median, versus 0.75 ms during the
24 appends. Median append generation sync, JSONL sync and index commit were
4.14, 3.81 and 4.56 ms respectively. These are stage measurements, not
evidence that removing a barrier would be safe. No crash-equivalence claim.

### Daily replay

Optimized candidate Pi, SHA-256
`0f33db946b8dc821e881c67660a4056c16ef13ed25c0a694191688489082eb6d`,
vs the frozen TypeScript Pi **1.8.0** profile with its usual extensions,
not the current launcher. Local synthetic provider, isolated workspaces,
JSONL on both sides. Each protocol had its own qualification and warm-up
pair, then ten alternating measured pairs. Verified a read, two edits using
the returned anchors, intermediate and final bytes, history after restart
and the reply to a new sentinel. These medians compare implementations,
not the effect of the save patch or network/model latency.

| Interactive terminal, warmed Node/jiti caches | Rust | TypeScript |
| --- | ---: | ---: |
| Start to editable prompt | 61.2 ms | 305.3 ms |
| Restart to editable prompt | 63.0 ms | 302.9 ms |
| Idle RSS after five seconds | 41.5 MiB | 147.8 MiB |
| Sampled peak RSS | 50.0 MiB | 172.5 MiB |
| CPU through both exits | 229.5 ms | 1,055.7 ms |
| Enter to visible edit reply | 85.5 ms | 104.9 ms |
| Enter to visible resumed reply | 33.5 ms | 49.3 ms |

Rust was lower in all ten pairs on each row. Editable means an insertion
rendered with terminal echo disabled, not all extensions loaded. Sampled
RSS can miss spikes. The sum of the two prompt waits and two reply waits
was 239.0 vs 761.2 ms (median of sums); this excludes deliberate idle waits,
typing, shutdown and time between stages.

[Direct RPC](headless-rpc-benchmark.md) used fresh temporary caches per pair
and a **different endpoint**: an idle state response after the turn.

| RPC metric | Rust | TypeScript | Rust lower |
| --- | ---: | ---: | ---: |
| Ready | 41.0 ms | 1,588.9 ms | 10/10 |
| Edit prompt to idle | 92.4 ms | 52.8 ms | 0/10 |
| Restart to restored history | 35.5 ms | 290.4 ms | 10/10 |
| Resumed prompt to first text | 23.6 ms | 24.4 ms | 7/10 |
| Resumed prompt to idle | 40.0 ms | 26.2 ms | 0/10 |
| CPU through both exits | 238.3 ms | 2,944.0 ms | 10/10 |
| Sampled peak RSS | 59.7 MiB | 442.1 MiB | 10/10 |

The edit-turn gap was already present before the first read event (51.1 vs
28.8 ms). Observed read start-to-end was 0.26 vs 3.57 ms; edits took 9.92
and 9.61 vs 3.72 and 1.17 ms. Last tool end to agent end was 17.3 vs 5.6 ms.
These are client frame intervals, not isolated tool CPU or proof of cause.
Rust waits for explicit disk syncs the frozen TS writer does not request.
Four TS process-group checks initially returned permission errors; all
subsequently confirmed exit without signals. The driver itself disallows
automatic comparisons. Separate raw audits checked request/reply contents,
captured timings, session files, samples, identities and clean exits for
all 96 client processes across both protocols.

### Tool costs and next experiments

`tests/tools_hardened.rs::native_tool_latency_probe` is opt-in. Run the
`tools_hardened` test target alone with `--ignored --exact native_tool_latency_probe
--nocapture` in an isolated environment. Three optimized Unix test processes,
each taking the median of 21 repeats after one first call per case. Times
below are medians of those medians. The timer covers native execution,
including normal caching, not input construction, output checks or a model.

| Operation | Warm ms |
| --- | ---: |
| Read 4,050 bytes | 0.136 |
| Read head of 8.1 MB with line counts | 3.16 |
| In-process grep for the final marker in 8.1 MB | 11.07 |
| Bash `printf ok` | 46.89 |
| Bash `cat long.txt`, 8.1 MB, check final marker | 110.08 |

These are diagnostic costs, **not before/after improvements**. Prioritize
short Bash commands and output draining (`bd-dqnwy`), then fresh-index
initialization and the saved RPC path (`bd-k6r8m`). For startup, the CLI
constructs a registry before returning into FTUI, where the SDK constructs
its own. Failover arguments also clone the available catalog before checking
for configured chains. Test these independently (`bd-x75ze`); neither was
changed or credited with the terminal numbers here.

Private evidence: `~/orca/archives/pi_agent_rust/bolt-workflow-txVr9xrN/`
(build receipts and binaries, `measure.log`, `trace-*/events.log`,
`terminal/measured-audit.json`, `candidate/measurement/audit.json`,
`review.py`, `tool-probe/`, `probe-results.log`, `gate1.log`). The first
tool wrapper expected a different Cargo output directory and stopped before
launch. The three runs used the exact optimized test executable from Cargo's
JSON artifact record. Both workflow builds logged the known LLVM strip-tool
warning; these are local execution measurements, not distribution artifacts.

`scripts/verify_local.sh` passed all seven lanes (`pi-verify-local.2ztansz5`):
45,458 reported passes, zero failures and 40 ignored. The manual tool probe
is one of the ignored tests and passed separately in all three optimized runs.

## Bash, new sessions and FTUI startup — bd-dqnwy, bd-k6r8m, bd-x75ze

Compared optimized local Rust builds on the same Apple Silicon Mac. The
baseline was the saved `bd-5lf9m` build: its 665 recorded source inputs
matched `c46676aef`. The candidate changed `Cargo.toml`, `src/jobs.rs`,
`src/session.rs` and `src/main.rs`. Both used the pinned nightly and the
same Cargo profiles, with the previously noted strip-tool warning. These
are alternating pairs, not live inference or a new TypeScript comparison.
The tables show arm medians and how often the candidate was lower.

### Native commands

Unix output readers now wait for pipe readiness instead of sleeping
through available data. The second pump to finish wakes the monitor once.
The monitor still reaps the child under the cancellation lock. A program
that closes both streams before exiting falls back to the normal 25 ms
check; inherited writers cannot disable the timeout or sealing checks.

| Warm native call | Before | After | Lower |
| --- | ---: | ---: | ---: |
| Bash `printf ok` | 42.69 ms | 10.19 ms | 6/6 |
| Bash `cat long.txt` (8.1 MB) | 97.59 ms | 43.34 ms | 6/6 |
| Read 4,050 bytes | 0.110 ms | 0.107 ms | 3/6 |
| Read head with line counts | 2.89 ms | 2.96 ms | 1/6 |
| In-process grep | 10.96 ms | 10.86 ms | 4/6 |

Same opt-in probe as above: 21 timed repeats after one first call, per
case and process. All 528 Bash artifact hashes matched the expected pair
of contents, including the final marker. This tests the managed path, not
`background:false`. Whole-probe CPU fell from 1.62 to 1.46 seconds.

CPU for the separate one-second timeout test, including setup and teardown,
rose from 56.4 to 68.8 ms (six pairs). To isolate the wait, another 12 pairs
sampled the Rust test process via macOS `proc_pid_rusage` while the same
`sleep` child was present at both boundaries. Across a 605 ms window, CPU
was 3.89 vs 4.01 ms (median paired difference +0.05 ms); interrupt wakeups
were 61 vs 60.5. No evidence of spinning or of a whole-timeout CPU saving.

### Session persistence

When staging a new JSONL transcript with plain user text and metadata,
one scoped thread syncs the temporary file while the writer durably
increments the namespace generation. Both must succeed before V2 sidecar
invalidation or rename. A thread creation failure uses serial sync. Existing
files and possible attachment writes retain the original ordering. The
parent sync, immediate index transaction and strict database open remain.

| `session_workload_bench --mode index --append 8` | Before | After | Lower |
| --- | ---: | ---: | ---: |
| First session, new index | 50.10 ms | 47.09 ms | 9/12 |
| Second session, populated index | 27.09 ms | 23.15 ms | 10/12 |
| Median subsequent append | 21.66 ms | 21.44 ms | 6/12 |

Both list queries in every run verified both session IDs and counts.
Within-pair median savings for first and second saves were 4.29 and
3.33 ms. This does not remove the roughly 23 ms fresh database connection
cost observed in the previous traces. We did not cache a connection across
writers, defer index publication or change the journal policy.

### Saved workflow

FTUI now uses just the SDK registry and undo recorder. Startup moves loaded
resources into autocomplete and skips catalog and auth copies when no
fallback chains are configured. The replay measures the combined patch,
not each allocation in isolation.

| Metric | Before | After | Lower |
| --- | ---: | ---: | ---: |
| Terminal editable prompt | 45.29 ms | 43.41 ms | 6/10 |
| Terminal resumed prompt | 65.45 ms | 66.03 ms | 4/10 |
| Terminal five-second idle RSS | 41.52 MiB | 41.14 MiB | 8/10 |
| Terminal edit reply visible | 90.28 ms | 92.35 ms | 3/10 |
| Terminal CPU through both exits | 221.33 ms | 227.48 ms | 4/10 |
| RPC prompt to first read | 49.24 ms | 49.56 ms | 6/10 |
| RPC edit turn to idle | 87.92 ms | 89.06 ms | 5/10 |
| RPC resumed turn to idle | 36.60 ms | 37.97 ms | 3/10 |

Each protocol used a separate qualification pair and a discarded warm-up
pair before ten measured pairs. The sandbox allowed only the local fixture
endpoint and writes under a fresh private root. Audits checked requests,
anchored edits, saved bytes, replayed history, samples and clean exits
across 48 roots and 96 processes. Idle RSS was modestly lower; **neither
overall terminal latency nor saved RPC latency consistently improved**.
The next RPC investigation should isolate fresh driver initialization from
the cost of finishing each turn. Do not infer engine internals from elapsed
connection time alone.

Private evidence: `~/orca/archives/pi_agent_rust/bolt-latency-ICDEObMY/`
(`compile5.py`, `paired5.py`, `candidate/*/summary.json`, `audit5.py`,
`candidate/audited.json`, `quiet5.py`, `quiet-run.log`). The first quiet
wrapper stopped on argument parsing before launching any process; the
corrected run is separate from the original six timeout pairs.

After measurement, the channel check changed from a pattern match to
equality, the fixed poll timeout conversion now propagates an I/O error
instead of panicking, and four test assertions explicitly use `std`.
`scripts/verify_local.sh` passed all seven lanes on the final source
(`pi-verify-local.0rbr_gim`): 45,460 reported passes, zero failures and
40 ignored. The optimized probes ran separately.

## Overlapping JSONL sync and index open — bd-k6r8m

The ordinary saved RPC replay has two distinct persistence boundaries:
save the user turn before running it, then save the result before emitting
`agent_end`. The first `get_state` poll follows that event immediately;
only a busy response requires a sleep. The edit replay spent about 0.21 ms
between `agent_end` and observed idle in both builds. We kept the RPC
ordering, queue acknowledgement and compaction checks unchanged.

The writer now starts the usual one-shot SQLite worker after the JSONL
rename or append. It can acquire the index lock and open the connection
while the writer syncs the parent directory or appended file. Only after
successful sync does the writer send the metadata. The worker then runs
schema setup and the FULL WAL transaction. The writer joins it before
returning, still under the session lock. A failed sync may leave an opened
database but cannot authorize the row or advance the index's scan marker.
No open handle is shared across saves or processes.

### Saved RPC replay

Optimized Rust baseline `a9ca1c834` and candidate on the same arm64 Mac,
pinned nightly, offline and locked. Of 665 recorded build inputs, only
`src/session.rs`, `src/session_index.rs` and `src/session_sqlite.rs` differed.
The local fixture, sandbox and audit were the same as the previous RPC
run. One qualification and one warm-up pair preceded ten measured pairs,
alternating order. All 48 clients across 24 private roots passed the edit,
saved bytes, restarted history and exit checks with no audit warnings.
This is not a live provider or TypeScript comparison.

Before and after are arm medians in milliseconds. Δ is the median of
within-pair differences (after minus before), not the difference between
the two medians. Lower counts pairs where the candidate was faster.

| Interval | Before | After | Δ | Lower |
| --- | ---: | ---: | ---: | ---: |
| Edit prompt to first read | 51.21 | 49.11 | −1.20 | 7/10 |
| Edit first text to `agent_end` | 15.36 | 13.95 | −1.16 | 10/10 |
| Edit prompt to idle | 90.89 | 87.58 | −3.37 | 9/10 |
| Restart to restored history | 35.89 | 36.35 | +0.55 | 4/10 |
| Resumed first text to `agent_end` | 14.88 | 14.39 | −0.38 | 9/10 |
| Resumed prompt to idle | 37.52 | 36.83 | −1.83 | 9/10 |
| CPU through both exits | 227.59 | 226.75 | +1.97 | 4/10 |

The median edit-to-idle change was −3.44 ms with the baseline first and
−3.29 ms with the candidate first. First text to `agent_end` includes all
remaining work, not just persistence. There is no clear CPU or startup win.

### Isolated index workload

`session_workload_bench --mode index --append 8`, 20 separate alternating
pairs. Both list queries verified session IDs and message counts in every
run. Append is the median of eight saves per process.

| Interval (ms) | Before | After | Δ | Lower |
| --- | ---: | ---: | ---: | ---: |
| First session, new index | 51.18 | 51.37 | +0.46 | 8/20 |
| Second session, populated index | 27.53 | 24.68 | −2.92 | 13/20 |
| Subsequent append | 25.22 | 25.58 | +0.21 | 9/20 |

**The cold open is not fixed.** In four additional traced pairs, first
connection time was 22.98 vs 28.59 ms. For subsequent appends, median
lock acquisition took 0.66 vs 4.20 ms and the sync itself 3.95 vs 4.19 ms.
Overlapping phase timers are not additive: `session_index_upsert` now
includes the overlap, and `session_index_apply` can include waiting for
the row. The observed RPC improvement is not a general save speedup.

Private evidence: `~/orca/archives/pi_agent_rust/bolt-index-DGcs2UFc/`
(`compile6.py`, `paired6.py`, `candidate/{index,trace,rpc}/summary.json`,
`candidate/rpc/audited.json`). The first preflight stopped before running
a workload when HEAD advanced to `203b78c71`. The driver verified that
only Beads and an unrelated document changed, then rechecked all source
and executable hashes before and after each run.

After measurement, only the `SqliteConnection` doc comment changed in
the benchmarked sources. `scripts/verify_local.sh` passed all seven lanes
(`pi-verify-local.h1s1fbcu`): 45,462 reported passes, zero failures and
40 ignored. The new tests check that a failed sync neither replaces nor
evicts the previous index row, and that a new process sees the correct
session ID and count immediately after both the first save and an append.

## Concurrent Pi clients and the Pi Core experiment — bd-kskok

**Decision:** change retry timing only for the shared session index. Keep the
four-worker runtime and local token counting in Pi. The optional token service
is a synthetic benchmark, not an installed daemon. No session, provider,
permission, credential, tool or workspace state moves into it.

### Why not put the database in a daemon?

The normal JSONL file is authoritative. Its generation counter helps detect
gaps in the shared SQLite discovery index. An index update takes a directory
lock compatible with TypeScript Pi, opens the database, updates the row and
closes inside the lock. This is not one resident index connection per agent.
The optional SQLite transcript backend is a separate concern.

At 20 writers a separate traced run measured p95 **535 ms waiting for the
index lock**, 171 ms for generation bookkeeping, 8 ms to open the database
and 16 ms for commit. These are not additive. Reusing connections alone
would miss the dominant delay. The old deterministic retry sequence left
contenders sleeping up to 240 ms between attempts. Index callers now wait
4–12 ms with independent jitter for the first 64 conflicts, then revert to
the slow cadence for long holds. No extra polling on uncontended acquisition.
Other locks, exclusivity, stale recovery, heartbeat, timeouts, JSONL sync,
generation checks, transaction scope and FULL commit policy are unchanged.

| Writers | Save median, old → new (ms) | Save p95, old → new (ms) | p95 reduction |
| ---: | ---: | ---: | ---: |
| 5 | 84.7 → 84.6 | 197.9 → 129.8 | 34% |
| 10 | 169.7 → 154.2 | 394.6 → 221.1 | 44% |
| 15 | 255.2 → 221.9 | 637.9 → 354.4 | 44% |
| 20 | 325.9 → 263.9 | 870.1 → 398.2 | 54% |

Four paired trials per size, alternating order, two shared and two distinct
working-directory layouts, one common sessions root per arm. Three synchronized
one-message saves per client, with one client verifying the complete index
after **each** barrier and all transcript IDs and message counts checked on
disk at the end. Timings are inside each process, excluding pipe delivery and
the verification query. Pooled nearest-rank p95, 60–240 saves per arm above.
All four 20-client p95s were lower (351–419 vs 626–1,057 ms). Faster polling
can cost CPU: average total client CPU including verification rose 142 → 150 ms
at five and fell 806 → 753 ms at twenty. No claim of a universal CPU win.

The four single-writer trials were noisy (combined median 14.9 → 18.3 ms).
In 32 additional alternating pairs the median first save was 45.02 → 43.31 ms
and append was 13.93 → 13.91 ms. Treat solo performance as unchanged.

### Runtime and startup

Actual optimized Rust RPC processes, synthetic model, no network, no tools
executed. First successful `get_state` response, not time to model output.
The sandbox denied stored auth access; the fixture passed an explicit dummy
key. The table shows one shared-directory wave per size with default workers,
0.4 s settling then 3 s idle. Footprint is the sum of macOS per-process
physical footprints, **not** summed RSS, exact unique pages or peak memory.

| Clients | Footprint (MiB) | Threads | CPU ms/s | Interrupt wakes/s | Median ready (ms) |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 35.7 | 11 | 9.5 | 677 | 49 |
| 5 | 180.3 | 55 | 49.3 | 3,399 | 54 |
| 10 | 355.4 | 109 | 140.9 | 6,810 | 52 |
| 15 | 525.2 | 159 | 122.1 | 10,253 | 54 |
| 20 | 701.4 | 212 | 265.8 | 13,590 | 50 |

At 20, two workers gave 174 threads and 697 MiB; one gave 157 and 693 MiB.
Interrupt wakes stayed above 13,500/s. Across separate working directories
default CPU was only 145 ms/s, so do not infer CPU savings from thread count.
The experimental override was removed. Attribute wakeups before changing
runtime scheduling or risking cancellation latency (`bd-bdo72`).

In a second experiment each new process waited for its predecessor to be
ready. Four paired 20-process waves per mode, alternating arm order, default
workers. Median for clients 2–20: 30.34 → 30.04 ms with saving enabled and
30.03 → 29.77 ms with `--no-session`. No prompt or save in this probe. First
launch varied from 36 to 548 ms; caches were not flushed. Neither the 20%
warm startup nor the 30% idle CPU goal is demonstrated.

### Pi Core: shared tokenizer, benchmark only

`session_workload_bench --mode fleet --session <root>` requires a fresh, short,
private directory, shared only by clients in the same experiment. Never point
this at a real profile. Start N copies in isolated synthetic environments. Wait
for each JSON `ready` line. Send `save` to all, flush, collect all JSON replies,
then `list` on one client; repeat three times. For tracing only, set
`RUST_LOG=pi_persistence=trace`. Send `o200k` four times, then `cl100k` four
times, with a barrier after each command. Each reply includes microseconds,
count, bytes and the helper PID or null. Send `quit` to each and wait for exit.

For the current macOS/Linux example set `PI_BENCH_CORE=1` and provide a fresh
shared `PI_BENCH_CORE_KEY` as described under **Batched token replay** below.
The original experiment here used a different protocol. On first demand,
binding a versioned Unix socket elects the launcher; in that version it
passes the listener across exec with an empty environment. Both ends verify
the effective UID. Up to 32 connections, one thread each, 8 KiB maximum frame,
no response cache. No TCP listener. The connection is the lease; after the
last disconnect the helper exits after about two seconds. A failed request
pins that client to local counting. The disposable directory can retain a
socket after exit: never unlink or take over a path of unknown ownership.
Use a new root per arm. An initial run exposed a bind-before-listen race;
the client now retries refusal for up to 31 ms of sleeps before falling back.

| Clients | Both tables local (MiB) | Shared, including helper (MiB) |
| ---: | ---: | ---: |
| 1 | 60.6–62.6 | 63.9–64.3 |
| 5 | 312.9–313.4 | 89.1–89.5 |
| 10 | 611.6–615.7 | 122.3 |
| 15 | 928.9–935.5 | 150.9–151.4 |
| 20 | 1,241.7–1,241.8 | 181.6–184.0 |

Two runs per arm and size, opposing order, shared and split working directories.
These are small synthetic session clients **after both tables were used**,
not the idle CLI above. The 4,112-byte mixed source/Unicode fixture counted
1,142 and 1,143 ordinary tokens respectively in both arms. At 20, first O200k
count medians fell from 152–156 to 103–116 ms, but warm medians rose from
0.34 to 1.49–1.63 ms; warm Cl100k rose from 0.50 to 2.08–2.20 ms.
The shared arm used 62 threads versus 40. All ten helper exits were checked;
a separate forced helper failure left both clients able to count locally and
read the expected index. This is not evidence for sharing real session text.

Pi already avoids loading exact tables below many compaction thresholds.
The pinned tokenizer uses heap maps and compiled regexes, not a directly
mappable immutable image. Before considering deployment, measure batched
counts on representative compaction workloads, authenticate build/profile
identity, bound connect and whole-request time, test stale endpoint recovery,
and verify isolation and process cleanup beyond a trusted fixture (`bd-30ao6`).
Do not pool MCP, language servers, HTTP clients or credentials on this evidence.

### Evidence and limits

Apple Silicon, pinned nightly, optimized local builds from `7887af22f` plus
the recorded worktree changes. Common checkout including concurrent adaptive
context work. The save comparisons use the same synthetic client protocol;
the token comparison uses one binary with sharing off/on. Source and executable
hashes, driver scripts, stderr, PID and sample receipts are in the private
`~/orca/archives/pi_agent_rust/pi-core-CELdomrJ/` archive (`initial`, `idle`,
`saves`, `confirm`, `sequential`, `finalAB`). `tokenAB` before the final
framing, visibility and test cleanup showed the same tradeoff. The earlier
failed launch is excluded. Separate directories mimic worktree layout, not
full Orca or live-provider activity. No result here measures inference, active
tool peaks, or cross-platform speedups.

Final `scripts/verify_local.sh` run `pi-verify-local.s9dh44rp` passed all
seven lanes (45,473 reported passes, zero failures, 40 ignored), including
lock exclusion and retry bounds, explicit fleet root, protocol rejection,
disconnect fallback, both token tables and idle shutdown.

## Idle RPC and compaction under load — bd-bdo72, bd-gggcc, bd-30ao6

Two changes belong in Pi: remove the idle RPC picker task and skip unobserved
compaction calibration. Keep tokenization local. Sharing the tokenizer cuts
memory in a synthetic fleet but still costs too much time under contention.

### Idle RPC

The RPC picker forwarder waited for a channel even with `--tools read`. With
a live task and no timer, asupersync 0.5.0's `block_on` rechecks after 1 ms.
RPC now formats a picker frame on demand and tries the existing bounded stdout
queue directly. Publication and registration share the close/response lock;
a full or disconnected queue dismisses the request. No runtime polling, worker
count, TUI transport or permission changes.

| RPC clients | Interrupt wakeups/s before → after | CPU ms/s before → after | All ready, ms before → after |
| ---: | ---: | ---: | ---: |
| 1 | 669 → 4 | 9.15 → 0.19 | 40.7 → 39.7 |
| 5 | 3,371 → 20 | 43.77 → 0.85 | 43.9 → 44.7 |
| 20 | 13,524 → 80 | 201.11 → 2.93 | 93.7 → 89.5 |

Four alternating pairs per size. Real offline CLI, synthetic provider, shared
directory, 400 ms settle, 2 s idle. Totals from macOS `proc_pid_rusage` per
fleet; medians across runs. These are interrupt wakeups, not energy readings.
At 20, physical footprint stayed about 700 MiB. Other live tasks can still
trigger the runtime recheck.

A burst of 20 simultaneous `get_state` calls was noisier and sometimes slower:
median run p95 0.80 → 2.31 ms, including the driver's serial write/read and JSON
processing. In six extra alternating pairs with one request outstanding at a
time (200 per fleet), p95 was 0.206 → 0.195 ms. Do not claim uniformly faster
responses. Four additional single-process pairs each cancelled five 2 s sleeps
and checked `printf done`: median abort 29.2 → 30.3 ms, echo 12.71 → 12.71 ms.
Idle wakeups after those commands were 671 → 4/s. Single-client SIGINT and
normal EOF checks passed.

A separate eight-pair burst test rotated write order, timed raw line receipt
and parsed JSON only after all 20 replies arrived. Over 30 bursts per fleet,
median run p95 from first write to last response was 4.58 → 5.47 ms (six of
eight pairs slower). All 9,600 replies matched their sessions. Treat this as
a latency tradeoff; investigate scheduling under orchestrator load (`bd-xp1up`)
rather than restoring the millisecond poll.

### Local compaction planner

`estimate_context_tokens` used to recount the whole history for a debug event
even with logging off. When the latest assistant reports nonzero usage, only
estimate messages after it; calibration now counts the prefix only when debug
is enabled and reuses the trailing estimate. The cut can still require BPE.

| Clients | Warm measured plan, ms before → after | First measured plan, ms before → after | Warm without usage, ms before → after |
| ---: | ---: | ---: | ---: |
| 1 | 9.34 → 0.53 | 86.47 → 78.32 | 9.38 → 9.43 |
| 5 | 9.85 → 0.61 | 93.67 → 83.79 | 9.81 → 9.89 |
| 20 | 9.96 → 0.63 | 153.89 → 143.25 | 9.87 → 9.93 |

Run the fleet protocol above with sharing off. Send `measured`, `compact`,
then `shadow`, five times each in blocks, with a barrier per call. First plan
includes history construction. Each row is the median of four alternating
runs' per-client medians, excluding first calls for warm results. These are
the real `prepare_compaction` and pressure `Shadow` paths on synthetic 128-turn
histories, not model summaries. Measured usage was 42,000; unmeasured totals
were 35,280; shadow included 1,024 extra tokens. Every plan agreed on 226
messages to summarize, one prefix message and a split turn. Warm 20-client
shadow evaluation was 9.27 → 9.35 ms.

### Batched token replay

Use a new private root and the same fresh 64 random hex digits in
`PI_BENCH_CORE_KEY` across one shared fleet. Only the benchmark reads the key.
The listener inherits it but no other environment. The peers check UID and
exchange role-specific HMAC proofs over nonces, protocol, directory and executable
file identity. This is a trusted synthetic fixture, not a security boundary
against other code running as the same user. No real session text crosses IPC.

Use `scalar` and `batch` five times each, reversing order between pairs. They
replay the same 256 strings as the local planner (including assistant newlines)
with one or 32 strings per request. No joins across token boundaries. Each
reply reports per-string counts, fallback count and helper PIDs. Four pairs
per size, same executable. Warm medians below exclude the first scan of each
kind. Footprints include the helper, sampled after O200k only, **not** after
both tables as in the earlier experiment.

| Clients | Local batch, ms | Shared scalar, ms | Shared batch, ms | Local → shared MiB |
| ---: | ---: | ---: | ---: | ---: |
| 1 | 9.00 | 11.35 | 9.04 | 49.0 → 51.8 |
| 5 | 9.29 | 22.24 | 15.98 | 246.7 → 69.2 |
| 20 | 9.45 | 56.25 | 48.63 | 994.8 → 134.6 |

Every string matched the local oracle. Both table probes also matched. At
20, batching saved 14% over scalar IPC but still took 5.1× local time. This
is a token replay, not a shared implementation of the planner. In particular,
the improved measured path often does not need a full scan at all.

The helper permits 32 connections, 64 items per frame, 16 KiB per string and
64 KiB total text. Client socket operations share a two-second deadline per
exchange, including one reconnect on established transport loss. A refused
owned endpoint can advance to another of eight names; nothing is unlinked.
A five-client forced crash recovered exact counts through one replacement.
Separate roots produced distinct helpers. A wrong key on the same root fell
back locally without disturbing the existing fleet. All 15 normal helper exits
and the deliberate crash were observed. A connected idle peer can keep a lease;
do not deploy this protocol as a general service.

### Other sharing candidates

`src/autocomplete.rs` already refreshes on demand off-thread with a 30 s TTL
and retains at most 5,000 paths. On this checkout, `fd 10.4.2 --type f
--strip-cwd-prefix` returned 3,874 paths (201,198 bytes). Three repetitions at
1/5/20 concurrent launches gave median per-command times of 15.9/39.9/66.5 ms
during compilation. This measures directory enumeration, not keystroke latency.
Before adding IPC, try skipping extra roots once the ordered result is full;
test invalidation when roots, ignore rules or worktrees change. Do not pool
live MCP or language-server connections: `src/mcp/manager.rs` binds discovery
and trust to the workspace; `src/lsp.rs` serializes document synchronization,
edits and action identity within a tool instance.

Evidence: optimized Apple Silicon builds from `6fe605724` plus these edits.
Private archive `~/orca/archives/pi_agent_rust/idle-core-9UYLQ7De/` contains
drivers, logs, samples and receipts (`askAB`, `latency`, `live`, `planner`,
`shared`, `burst`, `index.log`). Build inputs and hashes are in the sibling
`pi-core-CELdomrJ/idle8{base,ask,bench,candidate}` directories. The RPC pair
differs only in `ask.rs` and `rpc.rs`; the planner pair also includes benchmark
cleanup, with unchanged synthetic inputs. After measuring, the example dropped
a redundant `Result` wrapper from `fleet_scan` and fixed two doc comments.
No live provider or Orca load claim.

## Concurrent saved workflows and local counting — bd-38y85, bd-bc81g

### Saved workflows in Orca terminals

Baseline **before** this round, same optimized Apple Silicon `pi` as the
preceding checkpoint (`idle8candidate`, SHA-256
`d96f7463af9f02aab74907a48fae95e29fcb2721b57967b06667b39eb8502327`).
Twenty local Orca terminals each hosted an independent replay driver. Groups
of 5, 10 and 20 started together in rotating order (5/10/20, 20/5/10,
10/20/5). Idle slots waited at barriers. Each active slot ran a sandboxed
Rust RPC client with its own empty profile, working directory, JSONL store,
index and loopback replay server. No live inference, paid calls, TUI rendering
or shared-index contention. The sandbox denied stored auth lookup as expected;
the only key used was synthetic. Terminal creation is outside the timings.

`scripts/perf/headless_rpc_benchmark.py` checked the advertised schema, a
read and two edits using successive returned anchors, byte snapshots, saved
history, restart, a new sentinel turn and clean exits. All **105** distinct
sessions (210 client processes) passed. Start, edit, restart and resumed prompt
each had their own barrier. Times are pooled per-client median / nearest-rank
p95 in ms, not whole-fleet completion times. Only three waves per size.

| Active | Ready | Edit to idle | Restart to history | Resumed prompt to idle | Pi footprint after edit, MiB |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 5 | 55 / 66 | 331 / 348 | 58 / 63 | 97 / 120 | 197 |
| 10 | 59 / 67 | 552 / 604 | 47 / 63 | 172 / 187 | 392 |
| 20 | 80 / 95 | 971 / 1,090 | 83 / 97 | 262 / 276 | 797 |

Footprint is the median of per-wave sums of `proc_pid_rusage` physical
footprints sampled after 600 ms idle per process. Not simultaneous peak RSS;
excludes drivers, providers and Orca. Median CPU through both exits was
208 / 186 / 182 ms per client. At 20, prompt acknowledgement took 0.46 ms,
but `agent_start` arrived at 675 ms. Read and edit tool intervals together
took 202 ms; first text to idle took 85 ms. These are separate medians.

A separate replay of all 105 workflows with `pi_persistence=trace` under
shell drivers, not Orca tabs, isolated the main delay. At 20 clients, first
JSONL rewrite including index update was 624 ms vs 90 ms for the subsequent
append. The two index opens' combined `session_index_connect` time was 347 ms
on the edit turn, but only 2.8 ms after restart. Index upserts totaled 572 ms
on the edit turn. These timers nest and overlap: **do not add them**. Fresh
per-agent databases exaggerate creation costs. Next compare existing indexes
and the usual shared profile before changing the save path. No durability
setting or session behavior changed.

### Can the OS share the rank data?

`src/token_count.rs` uses `tiktoken-rs` 0.12.1. The embedded **source** is
already file-backed. The process-local maps, decoded keys and regex state
are not. Gzipping the source or wiring the dormant `src/bpe.rs` would not
share those allocations. The production counter and dependencies are unchanged.

In a separate 20-process optimized `session_workload_bench` run, aggregate
physical footprint moved from 62 MiB at ready to 983 MiB after first O200k
count and 1,208 MiB after Cl100k as well. Median first calls including table
setup and counting were 145 and 61 ms. These are forced table loads, **not**
a cost paid by every short session.

An external layout probe decoded the pinned assets into immutable linear-probe
tables with 8-byte slots (offset/length and rank) and a packed byte pool.
Read-only mappings of 3,494,822 and 1,692,406 bytes returned all 300,254
ordinary ranks and rejected 300,254 constructed misses. Twenty Python readers
touching every page added about 99 MiB summed RSS but under 0.1 MiB summed
physical footprint relative to those readers before mapping. File-backed pages
still consume system memory. This is **not** a Rust tokenizer or an estimate
of its savings: it omits regex splitting, merges and all other tokenizer state.
Miss probes reached 178 slots. Before considering a runtime change, benchmark
a safe build-time packed `include_bytes!` lookup against `count_ordinary`
including long misses, malformed-looking input and special-token literals.
No daemon, unsafe mapping or tokenizer substitution was added.

### Where RPC bursts wait — bd-xp1up

In a temporary optimized diagnostic build, timestamps were buffered until
shutdown: line read, async receive, `get_state` entry, response ready, writer
dequeue and flush. The server intervals use `Instant` internally. The client
timed first write through last raw line, rotated send order, then verified JSON
and session identity. No timing patch remains in `src/rpc.rs`.

Four waves per condition, 20 clients, one outstanding request each, 20 ms
between bursts. Forty bursts per quiet wave, 100 per loaded wave. Load was a
five-client saved replay overlapping part of the wave, not sustained traffic.
All 14,400 burst replies passed. Median of per-wave p95s in ms for the **last
responder**; columns are independent quantiles, not additive:

| Condition | Whole burst | Read → async receive | Handler incl. encoding | Ready → writer | Write + flush |
| --- | ---: | ---: | ---: | ---: | ---: |
| Quiet | 4.43 | 2.90 | 0.52 | 0.22 | 0.011 |
| Overlapping replay | 4.72 | 2.91 | 0.48 | 0.32 | 0.009 |

Uninstrumented baseline quiet p95 was 4.72 ms. Traced and baseline idle
samples were both about 80 interrupt wakes/s across 20 clients. This is not
a demonstrated speedup. The read-to-receive gap includes enqueue and thread
scheduling; it does not prove a particular channel or runtime defect. Keep
event-driven waiting and cancellation semantics rather than reviving polling.

### Ordered workspace scans — bd-hbutm

`src/autocomplete.rs` stops scanning once earlier roots fill the 5,000-entry
limit and formats only the remaining paths in the last root. The cache now
checks root order before accepting even a queued result. Per-root discovery,
sorting, ignore handling and the 30 s refresh policy are unchanged. Tests
cover prefix equivalence and scan counts, reordering while a result waits,
and changed ignore rules on the next scan.

Run the ignored `autocomplete::tests::bench_multi_root_early_stop` test with
`--nocapture`. Twelve alternating pairs in the test profile, with 5,050 files
in the first directory and 500 in each of two more, yielded median **21.56 ms
full vs 9.74 ms bounded**. All retained paths were identical. Bounded was
faster in 11/12 pairs; the first bounded scan took 33.76 ms. This measures
background refresh on saturated roots, not keystroke latency or a benefit
when all roots fit.

### Reuse counts within a compaction plan — bd-gqky1

`src/compaction.rs` records one `u64` per exactly estimated suffix message,
not the text, and consumes those counts backwards while finding the cut.
With no usable provider total the suffix is the full history. If the cut
reaches provider-covered messages they are counted lazily. Counts live only
for this invocation; there is **no reuse across requests** and no new cache
invalidation contract. The cheap below-threshold check still runs first.

Optimized `session_workload_bench` fleet protocol as above, four alternating
pairs per size, five calls per operation, first excluded, median of per-run
warm medians. Each arm returned the same token total, 226 messages to
summarize, one prefix message and the same split decision. No RPC timing
hooks in this comparison. The only Rust change after timing was qualifying
`ignore::WalkBuilder` at an autocomplete call site.

| Clients | No usage, ms before → after | Provider usage, ms before → after | Unchanged shadow path, ms before → after |
| ---: | ---: | ---: | ---: |
| 1 | 9.402 → 9.122 | 0.536 → 0.559 | 8.834 → 8.975 |
| 5 | 9.876 → 9.478 | 0.603 → 0.614 | 9.294 → 9.415 |
| 20 | 9.959 → 9.544 | 0.627 → 0.645 | 9.315 → 9.443 |

Without usage the candidate was faster in all 12 pairs (3–4% lower medians).
With usage it was slower in all 12 pairs (about 10–23 µs higher medians).
The unchanged shadow path also ran slightly slower. Do not infer a universal
speedup or attribute small differences entirely to count reuse.

Private evidence: `~/orca/archives/pi_agent_rust/fleet-next-FEJIjAgW/`
(`fleet.py`, `active`, `audit.py`, `traces`, `timings.py`, `ranks.py`,
`stream`, `diag.patch`, `burst5.py`, `finalAB`, `metrics.py`, `focused.log`).
Binary and input hashes: sibling `pi-core-CELdomrJ/` directories
`idle8candidate`, `fleet5diag` and `fleet5final`. No deployment or release.

## Concurrent session index attribution — bd-p8ecl

**The common shared-index case waits for exclusivity, not a connection.**
This is an attribution experiment, not a before/after optimization. Same
optimized Apple Silicon `fleet5final` Pi as the compaction candidate above
(SHA-256 `5f6a301d49891ed96d7790bfad5158bc3e135ecef678054735fc34a9ac0461d8`).
20 synchronized clients, each with its own work directory, fixture provider,
profile and saved JSONL session. Only the sessions root is shared in the
shared arms. Fresh means empty, warm means one completed and resumed workflow
per root before the wave. Four randomized blocks (seed 329), 80 measured
sessions per condition. Local replay, no inference; tracing enabled throughout.
The headless RPC driver checked tool schema, read + two anchored edits, final
bytes, saved messages, restart identity and the resumed sentinel exchange.
Excluded a pilot with a zero-RSS sample during process launch. The new sampler
re-reads such samples up to ten times at 5 ms before rejecting the run.

| Sessions root | Edit to idle ms p50 / p95 | Index lock ms | Connect ms | Schema ms | Resume prompt to idle ms p50 / p95 |
| --- | ---: | ---: | ---: | ---: | ---: |
| Private, fresh | 864 / 971 | 40 | 354 | 60 | 258 / 284 |
| Private, warm | 510 / 625 | 42 | 2.1 | 0.8 | 286 / 321 |
| Shared, fresh | 742 / 873 | 518 | 2.2 | 0.8 | 434 / 561 |
| Shared, warm | 675 / 857 | 418 | 2.3 | 0.8 | 415 / 560 |

Phase columns are medians of per-client sums over the edit turn. They overlap
with other work. Lock includes acquisition and heartbeat setup, not just sleep.
Only one client creates a shared database; a median hides that first open
but includes other clients waiting behind it. Pre-seeding is **not free**.

After each wave, checked a copy of each quiescent database and WAL with
SQLite quick_check, matched every path, ID, cwd, message count and byte
size against JSONL, and checked four generation increments per session,
no fabricated complete-scan generation and no stranded index lock. Five
additional sandboxes denied database creation on the first turn only. All
five saved and resumed the same session, repaired the row and retained the
two extra invalidation increments from failed writes. No lock, sync, commit
or recovery policy changed.

The same pattern held when **both profile and sessions root** were shared:
three more alternating fresh/warm pairs, 60 clients per condition. All 120
measured workflows passed the same checks. A common local provider router
used unique synthetic request keys; do not pool these times with the private
profile experiment. Median edit was 787 / 698 ms fresh / warm; lock
570 / 439 ms, connection 2.4 / 2.3 ms. The next useful split is lock-holder
time (including any wait for JSONL sync) versus gaps between holders.

### RPC scheduling — bd-nei8h

The optimized diagnostic binary at `e9463372f` plus temporary probes timed
line read, return from the existing send helper, entry to the poll that
returned Ready, and its return. We wrapped the actual pinned receive future;
no additional poll, timer or wake. All stage intervals are same-process
Instant differences. A receive can race the sender returning. The gap is
not a direct kernel scheduler measurement. No instrumentation remains.

Four alternating pairs, one or twenty clients, 100 quiet bursts per wave,
one outstanding get_state per client, rotating send order, 20 ms between
bursts. Median of wave p95s in ms for the last responder. Columns are
independent quantiles. The uninstrumented control is the earlier
`fleet5final` build; these are attribution checks, not a speedup claim.

| Clients | Whole burst control / traced | Read → send return | Send return → ready poll entry | Ready poll duration |
| ---: | ---: | ---: | ---: | ---: |
| 1 | 0.681 / 0.737 | 0.030 | 0.036 | 0.010 |
| 20 | 3.507 / 3.584 | 0.019 | 2.108 | 0.005 |

All 16,800 burst replies matched ID and session. Idle interrupt wakeups/s
were 4 single and about 80 across twenty for both builds. Every client
acknowledged idle abort, answered a subsequent state request and exited on
EOF. Three active aborts per arm while the loopback provider withheld its
response all yielded an aborted assistant, the original idle session and
clean EOF; the provider can see a broken pipe after cancellation. No reason
here to replace the queue or bring back 1 ms idle polling.

### Repeated exact compaction checks — bd-gbekv

Three real saved RPC sessions using scripted text responses, **not** a sample
of user histories. Eleven consecutive prompts per session. Checked the full
message prefix at the provider on every request, streamed text, stable session
identity and saved assistant usage. With the same temporary build, recorded
numeric bounds and exact estimator calls. At a 111,616-token threshold:

- Short, no usage: no exact calls. Long, with synthetic nonzero usage:
  no exact calls either.
- Long, no usage: 270 repeated lines per response (about 18.6 kB).
  After turn six the byte bound reached 111,846 while exact usage was
  only 21,078 tokens. Eleven exact calls covered six different histories.
  The 12, 14, 16, 18 and 20-message prefixes each appeared twice, at
  RPC finalization and before the next prompt. The last 22-message
  prefix appeared once. No threshold crossing by exact count or summary.

This establishes a duplicate-work case, not a 45% user latency saving.
A message count, mutable entry ID, leaf ID or digest alone cannot prove
identity. Before retaining anything, require an exact immutable snapshot or
a mutation witness covering in-place edits, branches, usage and provider
changes, attachments, folds and compaction. Overflow still needs its own
forced decision. No text, counts or decisions retained across requests.

### Packed ordinary token counting — bd-ez6b2

**Promising standalone Rust experiment, not the Pi binary.** The comparison
used tiktoken-rs 0.12.1 singleton count_ordinary versus a safe Rust counter
with the same regular expressions (fancy-regex 0.19.2), a packed ordinary
rank table and count-only adjacent merges. No special token interpretation.
The packed bytes are compiled in with include_bytes, not mapped unsafely.
This version buckets by the high 18 / 17 bits of a 32-bit FNV-1a hash,
uses a little-endian u32 offset directory with one terminal offset, and
stores a one-byte length, three-byte rank and raw key per entry. Always
compare the bytes. O200k / Cl100k blobs were 3,246,242 / 1,569,146 bytes.
A lookup examines at most **seven** entries in either pinned asset, instead
of up to 178 in the earlier linear-probe test. No claim about future assets.

Short pieces (up to 96 bytes) use a stack array, merging lowest rank first,
ties leftmost. Longer pieces use a linked sequence and a min-heap. The first
prototype queued rank plus three positions. In 12 shuffled solo triples it
lost every 32 KiB repeated-letter comparison. Keeping only rank and left
position, validating the current rank at pop and invalidating removed nodes
reversed all 24 comparisons across both tables. The same rank at a live
position cannot denote a longer byte string in a one-to-one vocabulary.

Each version matched all **318,319** ordinary count comparisons: 208,636
O200k and 109,683 Cl100k. Included every individually valid UTF-8 ordinary
key, literals such as <|endoftext|>, combining marks, whitespace, repeated
pieces and 10,000 seeded cases per family. Also checked all 300,254 raw
keys by rank and the same number of constructed misses. This is differential
evidence, not proof over arbitrary input.

Four alternating pairs of 20 fresh processes, pinned nightly, offline Cargo,
release profile (z, LTO, one codegen unit). Medians across waves of sums
for physical footprint or within-wave client medians for time. Both arms
used the same payload, loading O200k then Cl100k. First call includes regex
and table initialization plus counting about 4 KiB of code. Footprint
samples follow warm counts, not simultaneous peak RSS or a system memory
meter. File-backed pages still consume memory.

| Standalone 20-process benchmark | Current | Revised packed |
| --- | ---: | ---: |
| Ready, MiB | 28.5 | 28.5 |
| After O200k, MiB | 997.3 | 128.2 |
| After both, MiB | 1,216.0 | 146.8 |
| First O200k call, ms | 134.94 | 3.62 |
| First Cl100k call, ms | 52.31 | 2.48 |
| Stripped executable, bytes | 6,533,776 | 6,021,488 |

Warm solo medians in µs, 12 trials, eight counts per observation:

| Input | O200k current → revised | Cl100k current → revised |
| --- | ---: | ---: |
| Code | 311 → 312 | 602 → 628 |
| Mixed Unicode | 396 → 330 | 663 → 606 |
| 32 KiB repeated letter | 4,693 → 4,545 | 4,718 → 4,493 |
| Whitespace and punctuation | 1,004 → 965 | 1,637 → 1,625 |
| Mixed identifier | 305 → 305 | 566 → 573 |

Warm performance is mixed. In particular, Cl100k code also went from 680 to
766 µs in the 20-process test. Test concurrent calls *inside* one process,
pathological inputs, build cost and actual Pi sessions before replacing the
library. An integration candidate could generate the blobs in OUT_DIR from
a pinned build dependency, checking all ordinary ranks without using a local
Cargo registry path or a runtime network fetch. No production change to
token counting or token budgets.

Local probe archive: `~/orca/archives/pi_agent_rust/fleet-follow-5Vdf8as6/`
(index.py, profile.py, recover.py, verified, profiles, recovered, diag.patch,
bursts.py, bursts, abort.py, cancellation, plans.py, repeated2, pack.py,
Cargo.lock, src/main.rs, compile.py, heap, compare2, solo, compute.py).
The diagnostic binary and clean rebuild are under sibling
`pi-core-CELdomrJ/{follow6diag,follow6clean}`. No private user sessions,
live inference or deployment.

## Packed tokenizer in Pi — bd-lqm5z

**Opt-in only:** add `--features packed-bpe` to a development build. Ordinary
builds still use the upstream counter. Minimal builds without either BPE
feature retain the heuristic. Cargo also resolves the optional host decoder
when the regular BPE dependency is enabled, but only the experimental build
generates and embeds packed tables. No runtime download, disk cache, service
or cross-client access to text.

Compared the previous clean optimized build with a tokenizer-only change on
the same Mac. Source snapshots differed only in Cargo.toml, Cargo.lock,
build.rs and the token_count module. The build script decodes ordinary ranks
using tiktoken-rs 0.12.1. Both generated blobs matched the earlier standalone
experiment byte for byte. Feature tests check all 300,254 ranks and the same
number of misses, compare counts for every valid UTF-8 key, and exercise
eight concurrent callers, repeated runs and literal special tokens. A regex
execution error uses the conservative whole-text byte count, not a partial
sum. These checks are not a proof for all Unicode strings.

### Saved Pi sessions

Four alternating pairs, **20 real RPC clients** per wave, independent session
directories, synthetic loopback responses, no usage reported. Eight turns
each, synchronized at turn boundaries; checked every provider history,
streamed reply, identity, saved assistant text and usage, and clean exit.
The first five turns stay below the byte bound. Turn six initializes O200k
during finalization, after first text. Medians across waves of sums for
macOS physical footprint, client medians for time. Samples after settling,
not peak RSS or system-wide memory. File-backed pages still cost memory.

| 20 clients | Reference | Packed |
| --- | ---: | ---: |
| After turn five, MiB | 854.8 | 844.9 |
| After turn six, MiB | 1,722.4 | 873.0 |
| After turn eight, MiB | 1,754.0 | 899.5 |
| Turn six, prompt to idle, ms | 434.6 | 306.4 |
| Turn six, CPU per client between samples, ms | 127.7 | 33.0 |
| Turn six, first text, ms | 142.9 | 163.6 |
| Turns seven and eight, prompt to idle, ms | 313.2 | 293.5 |

This is about **855 MiB less** after eight turns, not the full standalone
two-table saving. It does not show faster first text. Most short or
usage-reporting sessions never pay for a tokenizer here.

### Pi library benchmark

Six alternating pairs at each concurrency, fresh processes, mixed 4,112-byte
corpus in the existing session workload example. Loaded O200k then Cl100k;
one first and eight warm counts each. Both builds returned 1,142 and 1,143
tokens respectively. The 256-message plans agreed on counts (35,280
unmeasured and 42,000 measured), cut sizes and split status.

| 20 processes | Reference | Packed |
| --- | ---: | ---: |
| Both tables loaded, MiB | 1,208.5 | 126.6 |
| O200k first, ms | 138.06 | 4.61 |
| Cl100k first, ms | 57.28 | 3.05 |
| O200k warm, µs | 319 | 279 |
| Cl100k warm, µs | 502 | 465 |
| Unmeasured plan warm, ms | 9.67 | 8.54 |
| Optimized Pi executable, bytes | 43,756,752 | 43,261,232 |

The first feature build of Pi plus the example took 351 s with a populated
cache, including new host dependencies. Not a clean-build delta. Mixed text
does not resolve the earlier warm Cl100k code regression. Keep the experiment
off by default pending broader workloads, worst-case scratch memory and
build-cost review.

The first four solo pairs were noisy. On turns 7–11, median time to idle
rose from 64 to 82 ms, but the usage-reporting control that never initialized
the tables also rose from 38 to 63 ms. In six further alternating triples
(reference, packed, packed plus the following experiments, then reversed),
the tokenizer-only comparison was 66 → 63 ms on warm long turns and 37 → 38
ms on the usage control. The first exact turn fell from 138 to 48 ms.
Treat the warm difference as inconclusive.

## Stop counting when the remainder must fit — bd-usqul

**Enabled on the normal planning path.** Session entries are publicly
mutable. A cached result keyed by ID or length would be unsound, and an
extra retained copy of the history is a poor fit for a memory optimization.
Instead, on an ordinary unmeasured history, start with the existing upper
bound minus the effective threshold. Subtract the difference between each
message's bound and its exact count. Stop only if the remaining excess
would go negative. At equality, continue. Never use partial counts for a
cut. Measured usage and debug calibration, forced overflow, disabled mode
and a saturated bound keep the complete estimator. No text, result or
invalidation state survives the call. The two decision points still run.

Six alternating solo pairs of the previous clean binary and the new default
build, independent of the packed backend and retry trial. Same saved RPC
fixture as above, extended to eleven turns. Median across pairs of each
client's median for turns 7–11; CPU from the difference between the settled
samples after turns 6 and 11 divided by five. All six long-session pairs
improved on median time to idle.

| Per turn, ms | Reference | New default |
| --- | ---: | ---: |
| Long, no usage: first text | 31.8 | 23.8 |
| Long, no usage: idle | 65.5 | 53.3 |
| Long, no usage: CPU | 37.0 | 22.8 |
| Short, no usage: idle | 31.7 | 31.6 |
| Long, measured: idle | 37.4 | 36.8 |

The first cold exact turn still loads O200k. A separate four-pair workload
with an actual cut kept identical plan fields; 20-process warm planning
was 10.11 → 10.23 ms without usage and 0.70 → 0.69 ms measured. No speedup
claimed for required cuts, live inference, or all session shapes.

### Shared index: faster polling rejected — bd-gwysq

Compared the original 4–12 ms index retry jitter (64 attempts before slow
polling) to 2–6 ms (128 attempts). No lock ownership, heartbeat, JSONL sync,
FULL commit, recovery or acknowledgment changes. Both builds used packed
counting; the second also had the incremental compaction check below, which
the short edit fixture never reaches. Six alternating pairs of 20 synchronized
writers with one warm shared index and separate client profiles, four pairs
of warm private indexes and four solo pairs. Each workflow included a
restart. Checked provider and tool history, saved identities and messages,
SQLite quick_check, row/file agreement, generations and lock removal.

| Warm shared index, edit | Original | Faster retry |
| --- | ---: | ---: |
| Median of wave medians to idle, ms | 647.5 | 700.2 |
| Median of wave p95s, ms | 811.3 | 825.2 |
| Median summed index acquisition per client, ms | 411.3 | 441.3 |
| Median client CPU, ms | 73.6 | 73.5 |

Shared edit latency worsened in five of six pairs. Resume was mixed
(442 → 431 ms); private edits were 551 → 533 ms and solo 62 → 65 ms.
These are separate medians, not additive components.

Aligned persistence trace timestamps for the two acquisitions per client.
For the original policy, **126 of 199 ms mean wait per acquisition** overlapped
a prior holder between successful acquisition and connection close, including
101 ms in commits. Only about 1 ms overlapped an unfinished JSONL barrier
after connection open. Of the remaining 73 ms, 24 ms overlapped post-close
cleanup up to upsert completion or the next acquisition, whichever came
first. The last 49 ms includes filesystem work, scheduling and retries, not
necessarily sleep. Faster polling did not reduce it (50 ms). These boundaries
bracket release and acquisition; they do not timestamp the kernel directory
operations. Keep the original retry policy. No durability tradeoff.

Local evidence: `~/orca/archives/pi_agent_rust/pi-trial-EwY5sJaj/`
(trial.py, fleet.py, real.py, retry.py, handoff.py, results.py, pack1,
pack2, standard, pair, many, one, repeat, plan, standardAB, retries).
Control: sibling `pi-core-CELdomrJ/follow6clean`. The timed experimental
builds predate a build-script diagnostic change for unexpected ranks or
lengths; the final feature tests regenerated identical table bytes.
No private sessions, live provider, or deployment.

## Packed BPE qualification — bd-palmm

**Decision: use the packed counter for the existing default `bpe-tokens`
feature.** The separate experimental `packed-bpe` switch is retired.
Keeping two production paths would leave the reference splitter's panic
reachable. Minimal builds still use the heuristic. The pinned decoder is
the build input and differential oracle, not a per-process writable map.

Compiled the actual packed module against the pinned dependencies and the
same generated tables as Pi. Optimized arm64 macOS, alternating order,
one warmed process per arm and family, 12 counts after a warm-up per
thread, eight pairs. One caller, median microseconds per 16 KiB excerpt:

| Source | O200k reference → packed | Cl100k reference → packed |
| --- | ---: | ---: |
| Compaction | 1,045 → 1,015 | 1,891 → 1,862 |
| FTUI | 1,149 → 1,129 | 2,084 → 2,051 |
| Python RPC driver | 1,261 → 1,240 | 2,240 → 2,219 |
| Generated TypeScript | 2,046 → 1,959 | 3,369 → 3,280 |
| Cargo.lock | 1,850 → 1,785 | 3,133 → 3,062 |

Eight callers in one process, barrier before counting, slowest worker's
mean per call. An initial 11.6% O200k slowdown on compaction code did not
repeat: 2,188 → 2,153 µs across 16 more alternating pairs with 24 counts
per worker. In that repeat the ratios of arm medians across the five
excerpts plus mixed Unicode were 0.895–1.041 (O200k) and 0.936–1.053
(Cl100k). This does not establish a general warm speedup. All compared
counts matched, including the separate eight-thread 512-byte Rust cases.

### Long unbroken inputs

Fresh processes after warming one family. Sampled process physical footprint
every ~2 ms; not allocation totals or a guarantee of the instantaneous peak.
Three trials per case, medians in MiB. Narrowing the heap position and link
offsets to checked 32-bit positions halves their storage on this host.
The end sentinel must fit too; otherwise count bytes rather than truncate.

| Repeated letter | Reference | Initial packed | Revised packed |
| --- | ---: | ---: | ---: |
| O200k, 4 MiB | 241.6 | 168.0 | 87.9 |
| Cl100k, 4 MiB | 223.1 | 167.2 | 87.0 |
| O200k, eight concurrent 512 KiB counts | 241.9 | 165.6 | 85.5 |
| Cl100k, eight concurrent 512 KiB counts | 219.0 | 164.4 | 84.3 |

Also checked long punctuation, mixed case, CJK and blanks. One exception
to reference comparison: the optimized upstream O200k counter aborted
on 1 MiB of spaces (regex stack limit). The experimental fallback had
charged 1,048,576 tokens. A remaining run of spaces/tabs at end of text
with no line breaks is unambiguously one splitter piece; we now merge it
directly on that error. The stress run returned 8,192 tokens. Test the
preceding text as well so a partial result cannot pass. Other splitter
errors still use the conservative whole-text byte bound.

### Build cost

The pre-change locked release library graphs had 836 Cargo units for
both regular and packed BPE. Both already included the host decoder and
its dependencies as well as target tiktoken-rs. The minimal graph had
neither decoder. Ran both compiled build scripts six times in alternating
order, each into a fresh empty output directory. Identical common files
and identical packed table hashes to the previous trial. Generating the
tables added 459 ms (median paired difference). This isolates generation,
not total clean-build wall time; the shared Cargo cache was not purged.

## Where session-index transfers wait — bd-anv7s

Compared the same optimized default source with and without temporary
directory timing, including the shared-index lock in the saved RPC edit
and restart. Six alternating pairs of 20 writers on one seeded index;
three pairs each of 20 separate seeded indexes and a solo writer. Each
client acquired twice per turn. Checked provider history, persisted rows,
file sizes, IDs, generations, SQLite quick_check, absence of leftover locks
and clean exits. Median shared edit-to-idle across wave medians was 679 ms
without diagnostics vs 653 ms with them; wave p95 medians were 819 ms
in both. Treat small differences as noise, not a speedup from tracing.

Mean elapsed ms per acquisition during edits:

| Component | Shared (240) | Private (120) | Solo (6) |
| --- | ---: | ---: | ---: |
| Total acquisition | 192.96 | 26.33 | 0.37 |
| Actual retry sleep | 176.76 | 0 | 0 |
| Failed mkdir + stale checks | 12.17 | 0 | 0 |
| Successful mkdir | 3.03 | 17.46 | 0.22 |
| Initial mtime refresh and identity | 0.88 | 8.75 | 0.11 |
| Heartbeat start | 0.02 | 0.04 | 0.01 |
| Stop and join on release | 0.03 | 0.06 | 0.02 |
| Directory removal on release | 1.80 | 7.16 | 0.07 |

Sleep included 28.18 ms beyond the requested delay. It is **not** all
recoverable: aligning timestamps shows 143.44 ms of acquisition overlapped
other holders, including 99.92 ms inside commits. Another 48.71 ms
overlapped intervals between removal and the next completed acquisition.
That interval averaged 5.15 ms per transfer, including successful mkdir and
setup. These are overlapping views, not additional times to sum. Even
writers with separate indexes paid substantial filesystem costs without
a single failed attempt. Retain the heartbeat, retry policy, cross-client
directory protocol, commit and sync barriers. No timing patch shipped.

## Saved workflow refresh — bd-dc2o0

Compared the previous default (source inputs matching `c15dc9fa7`, executable
SHA-256 `23f6952f21d840af29429c7c67f97d597e85a73f466905f70f8216587ba58439`)
to the new default
(`b3fb727c204416a6a00c461a21d1ab980b61cec042c2d288b344d01e9531d32e`).
The optimized local executable shrank from 43,773,280 to 43,244,704 bytes.

### Twenty simultaneous saved RPC sessions

Four alternating Rust pairs, 20 independent processes and profiles per arm.
Eight synthetic long turns without provider usage, 270 reply lines each.
All 160 clients checked the conversation, replies, stored session and exit.
Memory is the sum of sampled physical footprints after the turn; medians
across waves. Time is the median of client medians within each wave,
then across waves. Turn 6 first needs exact counting.

| Metric | Previous default | Packed default |
| --- | ---: | ---: |
| After turn 5, MiB | 847 | 841 |
| After turn 6, MiB | 1,723 | 872 |
| After turn 8, MiB | 1,749 | 902 |
| Turn 6 CPU, ms per client | 116.5 | 32.2 |
| Turn 6 to first text, ms | 141.7 | 163.2 |
| Turn 6 to idle, ms | 416.6 | 279.1 |
| Turns 7–8 to idle, ms | 278.6 | 284.5 |

The benefit appears **when the table is used**, not at startup. First text
was later in three of four pairs on turn 6; the gain is in completing the
turn, not starting the reply. No claim of better warm latency.

### Final Rust build vs frozen TypeScript Pi 1.8.0

Same arm64 Mac, pinned nightly, locked optimized default build. Repeated the
[offline daily replay](#daily-replay) before and after the default change.
These numbers are for the **final** build only. For each protocol: a new
qualification pair, one discarded warm-up, ten alternating measured pairs.
Read, two anchored edits, restart with the saved history, then a sentinel.
TypeScript used its usual frozen extensions and `read`/`edit`. Rust used
`read`/`hashline_edit`, advertised `xdev` and also `submit_plan` in RPC.
Separate raw audits checked the wire data, files, process identities and
exit across 48 private roots and 96 processes per build. Four transient TS
process-group permission observations in the final RPC run; all groups
subsequently confirmed absent. Medians, lower is better:

| Interactive PTY, warmed Node/jiti caches | Rust | TypeScript | Rust lower |
| --- | ---: | ---: | ---: |
| Editable prompt | 58.6 ms | 294.6 ms | 10/10 |
| Restart to editable prompt | 61.3 ms | 297.4 ms | 10/10 |
| Idle RSS after five seconds | 41.2 MiB | 147.2 MiB | 10/10 |
| Sampled peak RSS | 49.9 MiB | 171.9 MiB | 10/10 |
| CPU through both exits | 223 ms | 1,040 ms | 10/10 |
| Edit reply visible | 87.6 ms | 103.9 ms | 7/10 |
| Resumed reply visible | 30.5 ms | 50.7 ms | 10/10 |
| Sum of prompt and reply waits | 230.1 ms | 744.4 ms | 10/10 |

| Direct RPC, fresh workspace caches | Rust | TypeScript | Rust lower |
| --- | ---: | ---: | ---: |
| Ready | 40.5 ms | 1,610.3 ms | 10/10 |
| Edit to first text | 72.2 ms | 52.8 ms | 0/10 |
| Edit to idle | 86.3 ms | 54.5 ms | 0/10 |
| Restart to restored history | 36.0 ms | 293.2 ms | 10/10 |
| Resumed prompt to first text | 21.8 ms | 23.8 ms | 9/10 |
| Resumed prompt to idle | 35.8 ms | 25.7 ms | 0/10 |
| CPU through both exits | 112 ms | 2,997 ms | 10/10 |
| Sampled peak RSS | 59.7 MiB | 442.6 MiB | 10/10 |

Do not mix visible terminal replies with the RPC idle-state acknowledgment.
In RPC the first read event arrived at 48.3 vs 29.4 ms. The read itself
took 0.26 vs 3.62 ms and last tool end to agent end took 16.0 vs 5.8 ms.
These are observed event intervals, not isolated disk or tool timings.
The previous Rust build vs TS also showed a gap (87.6 vs 51.8 ms to idle).
The short fixture does not exercise the long-session counting optimization.
These results describe synthetic local replay, not live model latency,
Orca integration, a release or the current TypeScript launcher.

Private evidence for these three investigations:
`~/orca/archives/pi_agent_rust/pi-qual-jyj7mHKy/` (tokens.py, stress.py,
cost.py, baseline, compact, finalcost, diagnostic.patch, handoff.py,
analyze.py, compare, compile.py, paired.py, real8.py, twenty, daily.py,
rerun.py, final-replay, final). Synthetic fixture roots are identified in
the corresponding process records. No daemon or shared writable cache added.

## Saved RPC: overlap first index creation — bd-6vdag

**Small improvement on a new sessions root, not a general turn speedup.**
For a new, staged text transcript with no existing index, the writer now
reserves the generation under lock before starting the existing SQLite worker.
The worker can create the database while the writer syncs the generation and
staging file. Both syncs must still succeed before sidecar invalidation and
rename. The worker receives no row until parent-directory sync succeeds.
A failure can leave an empty database, not a new row or scan-completeness
claim. Appends still open the index during file sync and wait for FULL commit.

### Optimized Rust pairs

Same arm64 Mac, default features, pinned nightly, `--offline --locked
--release --bin pi`. Baseline `f8d209f9f` inputs matched the saved packed
binary above. Candidate SHA-256
`366e1e1a7a40a87e4df6b94940a87adf941af07d67aa65564acece7937257090`.
Only `src/session.rs` and `src/session_index.rs` differed among build inputs.
The failure test fixture was made platform-independent after timing.
Alternating order, loopback provider, 0.6 s post-turn idle sampling, fresh
processes and profiles. Medians in ms; paired differences are computed
before taking the median. No tracing in these comparisons.

| Fresh index, 14 pairs | Before | After | Paired change | After lower |
| --- | ---: | ---: | ---: | ---: |
| Prompt to first read event | 47.19 | 43.93 | −4.04 | 12/14 |
| Prompt to first reply text | 70.55 | 67.14 | −3.73 | 11/14 |
| Prompt to idle | 85.70 | 81.56 | −3.10 | 11/14 |
| Last tool end to agent end | 16.18 | 16.19 | +0.00 | 7/14 |
| Resumed prompt to idle | 34.88 | 34.88 | +0.10 | 6/14 |

With an already populated index, edit-to-idle was 59.09 vs 58.16 ms
(six pairs). With 20 simultaneous writers on a new shared index it was
763 vs 717 ms (four pairs of wave medians, lower in three). Neither small
control series establishes a speedup. Across 220 workflows including seeds
and diagnostics, verified both edits, restored conversation, final bytes,
session identity, SQLite quick_check, row counts and sizes, generation
increments, no false complete scan, no remaining index lock and clean exits.

Four separate traced pairs put median initial flush at 41.28 vs 38.56 ms.
The connection itself took longer (25.6 vs 31.0 ms) but overlapped more
of the save. At turn end, reopening took 0.60 ms on the candidate, already
overlapped by the append sync. Generation, append sync and index commit took
4.03, 3.81 and 4.49 ms respectively, against 14.55 ms for saving turn
artifacts. These are medians, not additive totals. No durability barrier
was removed or shifted past the RPC acknowledgment.

### Separate direct RPC comparison

[Daily offline protocol](headless-rpc-benchmark.md), frozen TypeScript Pi
1.8.0, fresh caches, five seconds idle, one qualification, one discarded
warm-up and ten alternating measured pairs. All 48 clients passed the raw
event, edit, history, process identity and exit audit. Medians in ms:

| RPC wait | Rust | TypeScript |
| --- | ---: | ---: |
| Ready | 40.5 | 1547.7 |
| Prompt to first read | 48.2 | 27.5 |
| Edit to idle | 87.5 | 50.4 |
| Restart to restored history | 36.4 | 279.7 |
| Resumed prompt to first text | 22.3 | 23.5 |
| Resumed prompt to idle | 37.1 | 25.3 |

Rust returned resumed text sooner but reached idle later on both turns in
all ten pairs. Do not compare absolute times across the two series to infer
a patch effect. The frozen TS writer does not request equivalent disk syncs.
This is not live inference, an Orca measurement or a crash-equivalence test.

Private evidence: `~/orca/archives/pi_agent_rust/saved-turn-uFbauPOa/`
(`compile.py`, `candidate`, `paired.py`, `trial`, `cross.py`, `cross`).

## Saved RPC: long-history appends — bd-4uxk6

**Resumed turns with 2,000 extra text messages reached idle about 24 ms
sooner. Short sessions showed no consistent change.** Each resumed turn
saves twice: once for the prompt and again for the assistant response.
The old path yielded to the scheduler for every row and fed individual JSON
punctuation and fields into the digest. The new path checks a 250 µs budget
between rows, still yields before admitting the writer, and uses a 1 KiB
buffer per active fingerprint. A single large row can exceed that budget.

Both sides still fingerprint the full native payload and validate the disk
history under lock. Ordered parent links prove acyclicity once IDs are
unique; forward links still use the general graph check. Histories with
IDs skip the legacy collision set. Only a complete in-order reuse receipt
can transfer the existing vector unchanged. No sync, commit or acknowledgment
moved, and no index lock spans a provider call.

### Offline optimized Rust pairs

Same arm64 Mac and build flags as bd-6vdag, using that candidate as baseline
(SHA-256 `366e1e1a7a40a87e4df6b94940a87adf941af07d67aa65564acece7937257090`).
New binary `d10016d616d47b11b5accfc083cae4e944a6698e727f3ef34316a979d4d58e7e`.
Production source changes: `src/session.rs` and `src/session/attachments.rs`.
A concurrent change to test-only `src/agent_tests.rs` invalidated the initial
source snapshot; the repeated build passed the before/after identity check.

The [offline RPC workflow](headless-rpc-benchmark.md) populated a fresh
index with a read and two edits. Between processes the driver appended and
synced 0, 500 or 2,000 alternating short user/assistant messages to the
synthetic JSONL. Thus the first resumed flush also refreshed an out-of-date
index row. The loopback endpoint admitted up to 1 MiB and checked the extra
messages on the wire. Clients synchronized before prompts; four-writer runs
used separate sessions on one index, not concurrent edits to one file.

Untraced resumed prompt to observed idle, ms. Alternating order, median per
arm and median of paired differences. Four-writer observations are wave
medians. These are local replay times, not live inference or terminal latency.

| Extra messages | Writers | Before | After | Paired change | After lower |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 0 | 1 | 34.84 | 35.60 | +0.16 | 5/10 |
| 500 | 1 | 50.51 | 44.84 | −5.75 | 8/8 |
| 2,000 | 1 | 99.05 | 74.62 | −23.12 | 12/12 |
| 0 | 4 | 104.84 | 99.35 | −10.94 | 2/4 |
| 2,000 | 4 | 155.47 | 130.56 | −23.39 | 6/6 |

With 2,000 added messages and one writer, first text took 60.83 vs 48.21 ms.
First text to agent end took 37.23 vs 25.51 ms. CPU through the resumed
process's 0.6 s idle sample fell from 167.01 to 109.35 ms.

Four separate traced pairs on that workload put the final save at 38.85 vs
27.55 ms. Subtracting generation, file sync and index commit **per sample**
left 25.35 vs 13.97 ms, including scheduling and lock waits. Time outside
the blocking append fell from 14.10 to 4.47 ms; this includes both preparation
and receipt acceptance. Opening and validating the JSONL still took 4.94 ms.
This remains a full-history operation, not constant-time persistence.

All 188 paired workflows (including traced controls) verified edits, restored
history, session identity, clean exits, SQLite quick_check, row counts and
sizes, generation increments and index lock release. Extended sessions also
preserved the seeded byte prefix and parent chain. Not a power-loss test.
Private harness, binaries and raw evidence:
`~/orca/archives/pi_agent_rust/long-save-zf01e1TV/` (`measure_long.py`,
`checked`, `paired`); baseline in `saved-turn-uFbauPOa/candidate`.

## Saved RPC: entry count versus tool output size — bd-1rc7h

**Reopening and validating the JSONL took 9.1 ms per resumed turn at 2,000
extra messages and 88.6 ms at 20,000.** At a fixed 24 tool calls, growing
the saved results from 6 KiB to 1 MiB added only 1.2 ms to that step, even
though the whole turn took 24 ms longer. These are measurements of the
existing implementation, not speedups from an incremental validator.

### Untraced replay

Medians of five single-writer runs per case, in ms except RSS. Ready and
history start at process launch; history includes the driver's decoding and
canonicalization of the `get_messages` response. First text and idle start
at the resumed prompt, **after** history verification. CPU is the resumed
Rust process through the 0.6 s post-turn idle sample. Peak RSS is macOS
`wait4` maximum resident size for that process, not the Python driver.

| Added history | Ready | History | First text | Idle | CPU | Peak RSS (MiB) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 2,000 messages | 45.1 | 57.0 | 48.6 | 74.7 | 110.9 | 66.3 |
| 5,000 messages | 47.5 | 76.6 | 91.2 | 137.4 | 194.5 | 90.9 |
| 10,000 messages | 52.1 | 112.9 | 161.0 | 236.6 | 338.9 | 125.2 |
| 20,000 messages | 70.3 | 189.7 | 300.9 | 437.1 | 624.6 | 208.8 |
| 6 KiB tool results | 46.2 | 47.0 | 21.8 | 36.1 | 56.0 | 57.3 |
| 256 KiB tool results | 44.7 | 47.1 | 27.2 | 43.1 | 60.2 | 60.3 |
| 1 MiB tool results | 44.5 | 50.3 | 40.2 | 60.2 | 77.6 | 65.0 |

### What could incremental validation save?

Three separate traced runs per case. Medians in ms; sum both saves within
each run before taking the median. Share is the median of that run's combined
`jsonl_append_open_validate` divided by its own prompt-to-idle time. The
fingerprint column is separate in-memory work (`jsonl_append_fingerprint`).

| Added history | Prompt validation | Reply validation | Combined validation | Share | Fingerprints |
| --- | ---: | ---: | ---: | ---: | ---: |
| 2,000 messages | 4.58 | 4.56 | 9.14 | 12.1% | 5.65 |
| 5,000 messages | 11.29 | 10.96 | 22.31 | 16.2% | 14.01 |
| 10,000 messages | 22.46 | 22.49 | 44.97 | 18.6% | 27.83 |
| 20,000 messages | 44.45 | 44.16 | 88.64 | 20.1% | 55.82 |
| 6 KiB tool results | 0.27 | 0.27 | 0.54 | 1.4% | 0.28 |
| 256 KiB tool results | 0.51 | 0.43 | 0.95 | 2.1% | 1.52 |
| 1 MiB tool results | 0.92 | 0.88 | 1.79 | 3.0% | 5.15 |

The combined column is an upper bound for eliminating **only that span**.
A fast path that establishes its baseline on the prompt save can benefit
only the reply save on this first resumed turn. It still needs to detect
changes under lock, including same-size edits, and handle independent writers
and attachment changes. File length and modification time alone are not proof.
This would not remove in-memory comparisons, graph checks, syncs, provider
serialization or the initial restore. At 20,000 messages the combined validation
range was 87.89–88.74 ms; the untraced turn range was 435.36–438.29 ms.

### Scope and checks

Same optimized `d10016d6…` binary, Mac and offline edit/restart workflow as
bd-4uxk6. Each fresh session received either alternating short text messages
or 50 messages: one user request, 24 assistant call/result pairs (eight each
of `read`, `grep` and `bash`) and a final assistant answer. Byte counts cover
the synthetic result text only. This measures **replay**, not tool execution.

Both 20,000 messages and 1 MiB triggered automatic compaction in preliminary
128,000-token fixture probes. Those probes are excluded. All measured cases
used a simulated 2,000,000-token context to isolate intact history, with
8 MiB loopback request and 16/32 MiB RPC line/total driver limits. This is
not a claim about typical model capacity, compacted sessions or live latency.
The driver shuffles case order each round and verifies the full seeded history
on disk, over RPC and on the provider wire. All 56 measured workflows passed
the edit, identity, prefix, parent, exit and index checks from bd-4uxk6.
Private archive: `~/orca/archives/pi_agent_rust/scale-tools-iKYujTql/`
(`replay.py`, `measured/`, `series.log`; rerun from the checkout with
`WIDE=1 python3 -IB ~/orca/archives/pi_agent_rust/scale-tools-iKYujTql/replay.py NEW_OUTPUT_NAME`).

## Saved RPC: verified JSONL appends — bd-0ogcc

**At 20,000 extra messages the resumed turn reached idle in 387 ms instead
of 730 ms.** This is a paired offline comparison, not a comparison against
the previous section's 437 ms. The identical control executable ran slower
in this series. No model inference, tool execution during the resumed turn,
or automatic compaction is included.

### What the writer checks

A clean v3 JSONL load hashes the bytes being parsed, including the header and
line endings. A subsequent linear message append checks the exact byte count
and SHA-256 of the current file **under the existing persistence lock**.
Size alone cannot authorize an append. A match lets the writer skip decoding
and fingerprinting historical messages. New IDs must be unique and fresh,
and the new parent chain must start at the old tip. An encoded suffix must
round-trip to the same native payload before the proof can be extended.

The proof belongs to the rows, not a path or an allocation. The public Rust
field `Session.entries` is now `SessionEntries`, which serializes as the same
array. Use `rows.into()` to assign a vector and `entries.into_vec()` to
consume it. Mutable vector access invalidates the proof. Appending a message
preserves the prefix; the suffix is checked separately. No file format change.

A miss writes nothing before full reconciliation, including retry after a lost
receipt, equal-length edits and other writers. Partial views, unterminated
files, attachment-bearing histories and folds cannot use this shortcut.
Both paths share generation, sidecar invalidation, write, sync and indexing.
The optimization does **not** make saves constant-time: reading existing
bytes, checking IDs and rebuilding session caches still scale with history.

### Paired results

Medians of six untraced single-writer runs per arm. Times in ms; RSS in MiB.
First text and idle start at the resumed prompt, after history verification.
All 24 message-scaling pairs and all six 1 MiB pairs reached idle sooner.
The short control was essentially unchanged.

| Added history | First text, old → new | Idle, old → new | CPU through idle, old → new | Peak RSS, old → new |
| --- | ---: | ---: | ---: | ---: |
| None | 24.6 → 24.6 | 39.2 → 39.3 | 66.2 → 64.1 | 57.5 → 57.3 |
| 2,000 messages | 74.0 → 56.2 | 111.1 → 75.3 | 169.6 → 134.2 | 66.3 → 66.9 |
| 5,000 messages | 145.9 → 103.3 | 214.9 → 129.2 | 313.2 → 231.0 | 90.4 → 89.2 |
| 10,000 messages | 267.2 → 180.4 | 387.0 → 215.6 | 569.2 → 398.8 | 124.9 → 122.0 |
| 20,000 messages | 504.4 → 331.6 | 729.9 → 387.1 | 1058.1 → 714.4 | 208.0 → 189.1 |
| 6 KiB tool results | 27.4 → 26.4 | 43.0 → 41.0 | 68.5 → 66.8 | 57.7 → 57.6 |
| 256 KiB tool results | 34.6 → 31.3 | 53.1 → 46.6 | 79.4 → 73.5 | 60.5 → 60.2 |
| 1 MiB tool results | 57.3 → 48.6 | 83.9 → 65.3 | 112.9 → 94.6 | 65.0 → 65.1 |

There is an up-front cost. At 20,000 messages launch-to-ready rose from
116.1 to 120.9 ms and launch-to-history from 316.3 to 318.9 ms. Ready
was slower in all six pairs at each of 5,000, 10,000 and 20,000 messages.

Three separately traced pairs per case, summed across both saves before
taking medians. Save spans are manual flush plus turn artifacts. They include
work outside the writer; validation and fingerprinting are not additive to
that total. All 24 traced controls fingerprinted the whole history twice;
no traced candidate did. At 20,000 messages the combined generation, sync
and commit spans remained 29.4 ms in both arms.

| Added history | Open/validate, old → new | History fingerprints, old → new | Save spans, old → new |
| --- | ---: | ---: | ---: |
| 2,000 messages | 15.80 → 1.06 | 9.74 → 0 | 72.8 → 37.1 |
| 5,000 messages | 38.29 → 2.44 | 23.81 → 0 | 133.9 → 46.0 |
| 10,000 messages | 75.59 → 4.68 | 47.52 → 0 | 229.3 → 59.9 |
| 20,000 messages | 149.46 → 9.07 | 95.06 → 0 | 424.7 → 83.4 |
| 1 MiB tool results | 3.00 → 1.60 | 8.60 → 0 | 54.3 → 34.8 |

### Remaining work

In 15 additional candidate runs, the loopback handler recorded when it
received request headers, before reading or validating the body. Prompt
to headers **minus the manual flush span** took 7.3 ms with no extra rows,
34.8 ms at 2,000, 142.8 ms at 10,000 and 275.3 ms at 20,000 (three-run
medians). The 1 MiB tool case took 27.5 ms despite a similar request size
(1.08 MB vs 1.37 MB at 20,000). At 20,000 the replay server separately
spent 7.0 ms reading/decoding and 3.4 ms checking/sending. Client RSS was
already 186.2 MiB at headers against 187.7 MiB peak.

The pre-header interval includes history projection, request creation,
transport and scheduling, **not just serialization**. Profile the owned
context copy in `Agent::stream_assistant_attempt` and the Chat provider's
intermediate JSON value before deciding which allocations to remove.
Separately, 41.3 ms of the two save spans at 20,000 remained outside the
blocking writers. Cache rebuilds are a candidate, not an attributed cost.

### Evidence

Same seeded workload and checks as bd-1rc7h, shuffled cases and alternating
arm order, 144 distinct measured sessions. Optimized macOS binaries
`d10016d6…` and `d2a91e63…`; the latter includes the session changes on
`4da85e44c`. The first draft failed its performance check: an unnecessarily
mutable ID rebuild dropped the proof. Those runs are excluded. Private archive:
`~/orca/archives/pi_agent_rust/incremental-QLdJowtK/` (`validated/`,
`results/all.json`, `repeat.log`, `boundary/`, `boundary.log`). From the checkout
run `python3 -IB "$archive/pairs.py" validated NEW_PAIR_DIR` and
`python3 -IB "$archive/boundaries.py" NEW_BOUNDARY_DIR` with that directory
as `archive` and fresh output names.

## Resumed RPC: history checks and request preparation — bd-i0156

**With 20,000 extra messages, median prompt-to-first-text fell from 327 to
125 ms.** These are local saved RPC turns using an offline Chat replay, not
model inference or time to open a session. Compare the two builds in this
section, not medians across runs.

### Where the time went

Temporary timers in a separate optimized control build located the main
costs. At 20,000 messages the first RPC transcript comparison took 49 ms,
request-wide secret screening took 77 ms (including 26 ms discovery), and
the Chat request build, JSON value conversion and encoding took about 9 ms
combined. The context copy took under 1 ms. There was another comparison at
shutdown, **outside** prompt-to-idle. These are three-run diagnostic medians,
not additive components of the paired results. Instrumentation was removed
before comparison. The Chat serializer and request hooks were left alone.

- RPC now proves equality directly for matching text turns. All other cases
  still use the original JSON comparison, including synthetic timestamps.
  Delivery matching ignores entries before the earliest lease baseline and
  does no history work when no deliveries are pending.
- Outbound discovery still scans the entire screenable request. Only when
  the staged vault is empty can unsigned user and assistant text skip the
  second scan and rewrite. Signed, structured and remembered-secret cases
  retain the normal checks, including signature removal on provider changes.
- Before saving, check the incremental ID map, membership, parent chain,
  tip, message count and name against the public rows. Rebuild on mismatch.
  An exact linear JSONL append without a header leaf override keeps these
  indexes. Validation still scales with history; disk locking, byte checks,
  sync, reconciliation and index publication are unchanged.

### Matched results

Medians of six untraced runs per build per case, in ms except peak RSS in
MiB. Headers, first text and idle start at the resumed prompt. The new build
reached idle sooner in all 24 long-history pairs, three of six short pairs
and four of six tool-result pairs. The latter two are not consistent wins.

| Added history | Headers | First text | Idle | CPU through idle | Peak RSS |
| --- | ---: | ---: | ---: | ---: | ---: |
| None | 21.7 → 21.3 | 22.4 → 22.1 | 36.8 → 36.2 | 63.6 → 63.4 | 57.3 → 57.2 |
| 2,000 messages | 51.9 → 31.6 | 53.9 → 33.6 | 72.2 → 49.0 | 133.1 → 108.7 | 67.0 → 65.6 |
| 5,000 messages | 95.9 → 44.8 | 99.6 → 48.4 | 123.1 → 66.1 | 224.7 → 163.9 | 87.6 → 87.1 |
| 10,000 messages | 169.6 → 66.5 | 176.1 → 74.7 | 209.3 → 95.0 | 385.3 → 270.3 | 121.4 → 119.6 |
| 20,000 messages | 313.8 → 111.3 | 326.7 → 124.8 | 377.8 → 151.7 | 700.5 → 468.2 | 188.0 → 185.6 |
| 1 MiB tool results | 42.8 → 39.5 | 45.6 → 42.3 | 60.9 → 57.3 | 92.9 → 89.8 | 65.0 → 65.0 |

At 20,000 messages launch-to-ready was 116.9 → 114.6 ms and launch-to-history
312.8 → 311.1 ms. Opening and reporting history is still expensive. In three
additional traced pairs per case, prompt-to-headers excluding the manual save
fell from 272.6 to 88.0 ms at 20,000. The two save spans together fell from
78.4 to 44.8 ms, including a drop from 40.7 to 7.1 ms outside the writers.

### Evidence

Same seeded, uncompacted workload and history, edit, identity, durability and
index checks as bd-0ogcc. All 108 paired workflows used unique sessions. The
resumed request body matched byte-for-byte within each case after replacing
the working directory, call ID prefix, session ID and unique prompt sentinel.
Shuffled cases, alternating build order. Optimized macOS binaries `d2a91e63…`
and `c384fcb3…`; diagnostic binary `f2c30c71…` (18 additional workflows).
Private archive: `~/orca/archives/pi_agent_rust/request-perf-5vuLawaV/`
(`spans/report.json`, `pairs/report.json`, `candidate/`, `replay_turn.py`).
With that directory as `archive`, run from the checkout with a fresh name:
`python3 -IB "$archive/replay_turn.py" NEW_OUTPUT_NAME candidate`.
