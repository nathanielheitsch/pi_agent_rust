# Adaptive context — implementation specification

**Offline experiment. B-2 found a provenance gap. Hold B-3 and paging.**
The project lead resolved O-1 through O-7 in §14. Later stages depend on
measured gates. This design is not evidence of a quality gain, a live
trial, or a change to the default.

[Offline benchmark, revision 1](adaptive-context-benchmark.md): 64/76
tool-heavy pressure events reached the simulated target. Eager counting
missed the resource budgets. Deferred counting passed the native startup
and RSS checks, and a synthetic recovery audit restored all 142 selected
results. [Additional replay controls](adaptive-context-benchmark.md#additional-controls-saved-histories-and-native-output-shapes-bd-97nmy)
cover interruptions, SDK overflow, manual reductions and native lookups.
[B-1](adaptive-context-benchmark.md#b-1-live-result-identity) verified identity with a test-supplied witness.
[B-2](adaptive-context-benchmark.md#b-2-cold-lookup) found the pair without that witness but could not establish direct, complete native execution.
No live reader, paging or quality trial.

Inputs of record, verified against `fa49a78d6`:

- [Fork scope of record](README.md) — native Rust Pi, selected built-ins, no
  plugin host, owner direction over inherited feature set.
- [Adaptive context plan](adaptive-context-plan.md) — reviewed plan with
  runtime, recovery and quality subagent findings integrated.
- [Paired RPC method](headless-rpc-benchmark.md) — paired-run discipline to
  borrow, plus the one validity rule this trial must relax.

Source anchors describe the baseline above. Sections 4–17 describe proposed
behavior; line numbers are navigation aids, not stable interfaces.

---

## 1. Purpose, and the standard this spec is judged by

The owner outcome, unchanged from the plan and restated here as the acceptance
standard:

> An agent following a long assignment must still obey the latest constraints,
> remember why an approach was rejected, recover the actual evidence, and finish
> with a verified patch.

Three corollaries that constrain every design decision below:

1. **Token savings are a means, never the goal.** A shorter prompt that
   produces a worse patch is a regression, and this spec treats it as one
   (§12.3, §14).
2. **A lossless archive is not sufficient.** If the model cannot tell what is
   worth retrieving, an archive is dead weight. Retrieval quality is therefore
   a first-class requirement, not a nicety (§6).
3. **The transcript stays authoritative.** Reduction changes what the provider
   sees. It never rewrites history, never re-executes a tool, and never
   fabricates a result (§3.2).

### 1.1 Non-goals

Carried from the fork scope and the plan's boundary section, and binding here:

- No plugin host, external service, vector database, cross-session memory,
  speculative background summarizer, or generic memory platform.
- No change to durability, edit validation, or release machinery.
- No new upgrade path, installer, or release feed.
- No live provider spend and no private transcript collection as part of
  planning or specification.
- No default promotion in this project phase. Fail closed on missing evidence (§13).

---

## 2. Requirements notation and hypothesis labelling

`R-…` denotes a requirement. §15 groups acceptance cases by behavior,
not one test per paragraph. `H-…` denotes an unmeasured hypothesis. Limits,
example numbers and decision thresholds are design inputs, not results.

| ID | Hypothesis (unmeasured) | Used to decide |
|----|-------------------------|----------------|
| H-1 | ≥ 60% of pressure events in a tool-heavy corpus can reach the landing target using eligible results alone, net of descriptor and reader overhead | A exit gate (§5.4). Below it, revisit workload/scope rather than build. |
| H-2 | Descriptor + handle overhead is ≤ 120 tokens per paged observation | Batch admission arithmetic (§8.4) |
| H-3 | A single autonomous turn reclaims ≥ 25% of projected request tokens without a durable cut | Trigger threshold selection (§8.1) |
| H-4 | Prefix-reuse loss from one mid-turn projection is recovered within ≤ 2 subsequent requests | Cache-policy tuning (§8.7) |
| H-5 | Recall of a fact paged 30+ turns earlier stays ≥ 90% with source citation | Per-model qualification gate (§13.2) |
| H-6 | Noncritical instruction violations ≤ baseline + 5 percentage points; zero critical violations | Per-model qualification gate (§13.2) |
| H-7 | Invented-citation rate ≤ 2% on unavailable/revoked sources | Per-model qualification gate (§13.2) |
| H-8 | Time-to-verified-completion penalty ≤ 15% vs. no-paging arm | Per-model qualification gate (§13.2) |

Measurement anchors that **are** real, and must not be re-derived as
hypotheses: the fork checkpoint in [the scope of record](README.md) (binary
size, gate lane results, FTUI status microbenchmark, saved-RPC comparison).
Those are past measurements on named commits; they say nothing about paging.

---

## 3. Current state at HEAD — verified anchors and corrected assumptions

### 3.1 Verified source map

| Concern | Anchor at HEAD | What it does today |
|---|---|---|
| Context assembly | `Agent::build_context`, `src/agent.rs:2693` | Applies the hidden-provenance filter and `apply_image_input_policy`, builds/caches tool defs keyed on `tool_defs_generation ^ tools.version().rotate_left(32)`, appends extension guidance. Returns `Context { system_prompt, messages, tools }`. **No size policy of any kind.** |
| Attempt path | `Agent::stream_assistant_attempt`, `src/agent.rs:4717` | Refreshes MCP catalogs, captures context, `dispatch_context_event`, re-applies image policy, `Context::owned`, `apply_secrets_outbound`, then `provider.stream`. |
| Attempt retry | `Agent::stream_assistant_response`, `src/agent.rs:4531` | Loop calling `stream_assistant_attempt`; on `RuleInterrupted` truncates `self.messages` to `attempt_start`. |
| Inner tool loop | `Agent::run_loop_inner`, `src/agent.rs:3586` | `'agent:` / tool loop; pushes user/steering messages, emits `TurnStart`, calls `stream_assistant_response`, executes tools. **No compaction check inside the loop.** |
| Turn-entry reduction | `AgentSession::maybe_compact`, `src/agent.rs:18327` | Called from `run_agent_with_prompt_message` (`src/agent.rs:20556`) and siblings. Routes: fold-capable → synchronous fold; active fold → no-op; else background/lossy path. |
| RPC post-turn | `maybe_auto_compact`, `src/rpc.rs:14297` | Separate fold-capable branch, `should_auto_compact` (`src/rpc.rs:14278`), then `reduce_lossless_context`. Also screens with `compaction::below_compaction_threshold` before cloning. |
| SDK overflow | `prepare_context_overflow_recovery`, `src/sdk/recovery.rs:1026`; call site `src/sdk/recovery.rs:940` | Restores the incomplete assistant tail, then `compact_after_context_overflow`; `overflow_compaction_attempted` latches once per logical turn. |
| Overflow classifier | `crate::failover::needs_context_compaction`, `src/failover.rs:1100` | Text/usage based; explicitly refuses on persistence or auth failures and on 413 when reported input fits the window. |
| Shared fold transaction | `AgentSession::reduce_lossless_context`, `src/agent.rs:18154` | Admission-gated clone → `fold_oldest`/`unfold_latest` → `validate_staged_fold_projection` → save (with one idempotent retry) → install. Refusal leaves everything untouched. |
| Fold planner | `Session::fold_oldest`, `src/session/context_fold.rs:886` | Cuts only at authored user turns past `keep_recent_tokens`; refuses when any lossy transform or checkpoint/rewind collapse is on the path; bounded by `MAX_MESSAGES = 4096`, `MAX_DEPTH = 16`. |
| Replay/integrity | `validate_entries` `:522`, `admit_fold_entry` `:208`, `check_frame_integrity` `:186`, `projections_equal` `:400`, `compaction_cut_skips_a_fold` `:777`, `reject_unprojectable_fold_graph` `:741` | Version-gated admission, archive digest + native-entry equality, terminal-path replay, refusal when a reduction would exclude an unclosed fold. |
| Projection walk | `Session::rebuild_current_path` / `rebuild_from_path`, `src/session.rs:6649` / `:6662`; `try_to_messages_for_current_path` `:6562` | Fails loudly on replay failure rather than presenting truncated context as success. |
| Estimates | `compaction::estimate_model_context_tokens` `src/compaction.rs:1939`, `upper_bound_context_tokens` `:1869`, `should_compact` `:1948`, `below_compaction_threshold` `:1986` | BPE-backed accumulation when `bpe-tokens` is on, else chars/4. `upper_bound_context_tokens` anchors on the last assistant usage. |
| Quality harness | `compaction::evaluate_semantic_compaction_quality`, `src/compaction.rs:1096`; markers/observations/coverage types `:809`–`:1030`; tests `tests/compaction.rs:625+` | Marker-level verdict `Pass/Degraded/Fail` over branch leaf, turn id, truncation receipt, and false-positive controls. Schema `pi.session.semantic_compaction_quality.v1`. |
| Tool registry | `ToolRegistry::KNOWN_TOOL_NAMES` `src/tools.rs:5976`, `TOOLS_NOT_SELECTED_BY_FLAG` `:6020`; tiers `ESSENTIAL_DEFAULTS` `src/xdev.rs:59`, `OPT_IN_ONLY` `:82`; default `--tools` `src/cli.rs:286`; sync test `src/xdev.rs:396` | Three lists must move together or the tests fail. |
| Tool output spills | `tool_output_artifact_root` `src/tools.rs:1453`, `tool_output_artifact_scope_dir` `:1517`, `ToolOutputArtifactRef` `:1416`, `append_tool_output_artifact_notice` `:1892`, `redact_tool_output_artifact_bytes` `:1717` | Writes redacted text + metadata under `PI_TOOL_OUTPUT_ARTIFACT_DIR` or `Config::global_dir()/tool-output-artifacts`, and appends a **path in result text**. |
| Capture harness | `tests/fold_rpc.rs` | Existing scripted-provider captures of outbound RPC requests; reuse for deterministic fixtures. |
| Paired method | `scripts/perf/headless_rpc_benchmark.py:421` | Rejects `auto_retry_*`, `auto_compaction_*`, `failover_*` frames mid-turn. |
| Open work | `bd-wiw80` (open, P3): memoize decoded fold archive payload per entry id | Repeated decode + SHA on hot paths. Not solved; do not assume. |
| Umbrella | `bd-wbg2d` (in progress, P1): native lossless context folding | Stays open while `bd-wiw80` is open. |

### 3.2 Corrected assumptions (normative)

The plan flagged several things that must not be assumed. Verified at HEAD;
each becomes a binding constraint.

- **CA-1 — There is no turn-boundary compaction hook inside the tool loop.**
  `maybe_compact` is called when a prompt message enters (`src/agent.rs:20556`
  and siblings), not between tool calls. A long single user turn that runs
  thirty tool calls can grow the request without any reduction check. Paging
  must therefore be placed **inside** the attempt path (§7.2), not folded into
  the existing turn-entry hook.
- **CA-2 — Failover retry is not overflow recovery.** `needs_context_compaction`
  (`src/failover.rs:1100`) deliberately returns false for persistence, auth and
  fitting-413 cases, and the SDK latches `overflow_compaction_attempted` once
  per logical turn (`src/sdk/recovery.rs:882`, `:934`). Paging may not treat a
  retry as a pressure event, and may not re-enter reduction from a failover
  path.
- **CA-3 — RPC duplicates the fold decision.** `maybe_auto_compact`
  (`src/rpc.rs:14297`) re-implements the fold-capable branch that
  `maybe_compact` already has, with a different comparison
  (`should_auto_compact` uses `>`; `compaction::should_compact` uses `>=`).
  This is a real divergence at HEAD, and it is exactly the "duplicate reduction
  at RPC post-turn" the plan warns about. §7.3 makes one contract authoritative
  and both surfaces consume it.
- **CA-4 — Tool-output spills are not an evidence store.** The artifact path is
  embedded in result *text* by `append_tool_output_artifact_notice`
  (`src/tools.rs:1892`), the scope directory can fall back to call-only scope
  when no session is registered (`tool_output_artifact_scope_dir`,
  `src/tools.rs:1517`), retention is explicitly `session_scoped_temp_evidence`
  (`src/tools.rs:710`), and redaction is lossy and fails closed
  (`redact_tool_output_artifact_bytes`, `src/tools.rs:1717`). **Neither the
  notice text, a matching content digest, nor a path copied into a fold grants
  file access.** Paging never resolves a handle through this directory (§6.3).
- **CA-5 — `projections_equal` compares admitted messages, not serialized
  bytes.** It is fed `(Message, bool)` pairs from `projected_message`
  (`src/session/context_fold.rs:400`, consumed at `:321`). A handle or descriptor
  must never be fed into it, and a handle must never stand in for the archived
  body during equality checks.
- **CA-6 — Fold admission is version-gated and strict.** `admit_fold_entry`
  (`src/session/context_fold.rs:208`) refuses any `context_fold` row outside a
  v4 header, and `fold_oldest` refuses v3 outright. Paging therefore cannot
  invent a new record type inside a v4 session without a version decision
  (§10.2).
- **CA-7 — Fold caching is partial.** `FoldReplay::apply_cached` can reuse
  one decoded depth-one projection per session by immutable archive identity.
  It still validates metadata and compares the live prefix. Nested overlays
  can still decode; `bd-wiw80` remains open. Do not add a second decode or
  treat a cache hit as authorization (§8.6).
- **CA-8 — The benchmark's validity rule conflicts with this trial.**
  `scripts/perf/headless_rpc_benchmark.py:421` treats `auto_compaction_*` as an
  invalid frame. This trial *needs* to observe reduction events. Borrow the
  pairing, cache isolation and counterbalancing; do not borrow that rejection.

---

## 4. Architecture

### 4.1 One policy, two mechanisms, one reader

```
                 ┌──────────────────────────────────────────────┐
 user turn ─────►│  ContextPolicyDecision (one per generation)  │
 RPC post-turn ─►│  session+rev, model/window, tool schema,     │
 SDK overflow ──►│  policy+security revisions                   │
 manual command ►└───────────────┬──────────────────────────────┘
                                 │
                 ┌───────────────▼───────────────┐
                 │  ObservationPager (stage 1)   │  projects cold
                 │  body → screened descriptor   │  observations
                 └───────────────┬───────────────┘
                                 │  when dialogue+handles still dominate
                 ┌───────────────▼───────────────┐
                 │  v4 fold (stage 2, existing)  │  durable prefix archive
                 │  + brief + event index        │
                 └───────────────┬───────────────┘
                                 │
                 ┌───────────────▼───────────────┐
                 │  ObservationReader (native    │  status/search/peek/
                 │  tool, one schema)            │  pin/unpin
                 └───────────────────────────────┘
```

Three invariants follow, and they are the whole architecture:

- **P-1. One owner per request generation.** Exactly one component decides
  reduction for a given request generation (§7.3). No two compactors, no
  stacked reducers, no quiet summarization over an active fold.
- **P-2. Paging is a projection, folding is durability.** Paging changes the
  projected request and is recomputed. Folding appends a durable entry and
  changes replay. They are never mixed into one operation.
- **P-3. The reader exists before anything is hidden.** No handle replaces
  content unless the reader is registered and reachable in that run (§6.1).

### 4.2 Module placement

New code lives in existing modules where it belongs; new modules only for
genuinely new function, per AGENTS.md:

| Concern | Placement | Rationale |
|---|---|---|
| Decision contract, trigger arithmetic, budget | extend `src/compaction.rs` | It already owns estimates, privacy, shake and reduction policy. |
| Observation index, handles, eligibility, ranking | **new** `src/observation.rs` + `src/observation/` | Genuinely new function: identity, authorization and retrieval of admitted evidence. |
| Reader tool | **new** `src/observation_reader.rs` | New tool surface; mirrors `src/ask.rs`, `src/current_time.rs` shape. |
| Brief + event index | extend `src/session/context_fold.rs` | It owns fold projection and `/unfold` restoration. |
| Surfaces | `src/agent.rs`, `src/rpc.rs`, `src/sdk/recovery.rs`, `src/interactive_ftui.rs`, `src/interactive.rs` | Existing call sites; no new surface module. |

`src/observation.rs` must have a real non-test call site before landing, or an
explicit `ALLOWLIST` entry with a reason, because
`scripts/check_module_reachability.py` enforces this. The natural call site is
the attempt path in `src/agent.rs`, which lands in the same phase.

---

## 5. Work package A — baseline and shadow planner

### 5.1 Requirements

- **R-A1.** A trace must exist that maps one user turn to every provider
  attempt, including: retries from `stream_assistant_response`
  (`src/agent.rs:4531`), stream-rule interruptions, overflow recovery through
  `prepare_context_overflow_recovery` (`src/sdk/recovery.rs:1026`), RPC
  post-turn reduction (`src/rpc.rs:14297`), resume, model switch, and the
  manual FTUI/classic commands. Capture payloads and matching saved history
  **only inside synthetic fixture tests**. Outside tests emit only R-A3 records.
- **R-A2.** Budget accounting must include tool definitions, system prompt,
  attachments, reasoning overhead and output reserve, and must distinguish
  *estimate* (`estimate_model_context_tokens`, `src/compaction.rs:1939`) from
  *provider-reported usage* (`Usage` in `src/model.rs:399`, which already
  carries `cache_read`/`cache_write`). The two are never conflated in any
  report.
- **R-A3.** Shadow measurements are content-free. They may contain counts,
  classes, sizes, ages, digests of *content-free descriptors*, and outcomes.
  They must not contain filenames, arguments, snippets, user text, or raw
  identifiers. This is enforced by a test that scans emitted measurement
  records against a deny-list of shapes, not by review.
- **R-A4.** Shadow mode must not change a single outbound byte. Acceptance is
  byte-identical captured requests with shadow on vs. off across the whole
  fixture corpus.
- **R-A5.** No additional archive decode at startup or full-history scan per
  step by the planner. Measure deltas against normal replay, including mandatory
  `validate_entries`; never skip integrity checks to satisfy a performance goal.
  Maintain counters incrementally on append; rebuild on structural invalidation.
- **R-A6.** The planner runs without applying decisions in A. It emits what it
  would have done.

### 5.2 Measurement record (data contract)

One content-free record per evaluation. `generation` is a run-local counter,
not the internal cache key. `projectedTokens` includes any carried masks
before a new batch. `afterTokens` is predicted in shadow mode. The internal
decision receipt also records the mode, policy revision, trigger class,
eligible count, refusals, applied vs. simulated action and escalation latch.
Only the allowlisted subset in §11.3 is public.

```jsonc
{
  "schema": "pi.session.context_pressure.v1",
  "generation": 7,
  "turn": 12,
  "attempt": 1,
  "projectedTokens": 118340,      // estimate, never usage
  "reportedInputTokens": null,    // last provider usage, distinct field
  "reportedCacheRead": null,
  "reportedCacheWrite": null,
  "eligibleTokens": 64210,
  "protectedTokens": 54130,
  "threshold": 117760,
  "landingTarget": 94208,
  "afterTokens": 93000,
  "wouldReduce": true,
  "reductionReason": "eligible_above_threshold",
  "batchCount": 1,
  "pagedCount": 3,
  "earliestChangedMessageIndex": 41,
  "estimatedPrefixReuse": "unchanged_from_index_0",
  "retrievalCalls": 0,
  "repeatReads": 0,
  "latencyMs": 3
}
```

`estimatedPrefixReuse` is an estimate and is labelled as such everywhere it is
displayed. It is never used as a gate.

### 5.3 Corpus

Use versioned synthetic fixtures with fixed seeds. No private transcripts,
real credentials or user data. Synthetic sentinel secrets belong only inside
isolated privacy tests. Store the fixture manifest separately from results.

### 5.4 Exit gate, with the opportunity rate made explicit

The plan requires naming a minimum opportunity rate before replay. Made
concrete:

- **Denominator:** distinct pressure generations in the fixed tool-heavy
  replay, counting identical retries once. Apply simulated masks forward in
  a separate state machine, never to the provider request. Use the first
  candidate policy frozen before evaluating the holdout (§8.1).
- **Numerator:** those generations reaching `landingTarget` with only §8.2
  results. Count the candidate reader schema once per request and actual
  estimated descriptor costs individually. Report how many events the schema
  itself induced. H-2 is a hypothesis to test, not a token counter.
- **Minimum corpus:** freeze seeds, expected eligibility and task mix before
  replay. Use at least ten independent tool-heavy scenarios including a long
  single prompt, duplicate and partial reads, errors, spills, active anchors
  and a restricted tool set. Require ≥20 distinct pressure generations across
  ≥5 scenarios; report per-scenario rates as well. Below minimum is inconclusive.
  Run separate short, text-heavy, model-switch and nested-resume controls.
- **Separate control:** the text-heavy corpus, reported on its own line. Never
  averaged with the tool-heavy figure.
- **Floor:** H-1 (≥ 60%). **Below the floor, or with zero pressure events in
  the corpus, stop and revisit workload or scope.** Shadow replay establishes
  opportunity only; it is not evidence about task quality.

---

## 6. Work package B — safe retrieval before hiding anything

### 6.1 The reader must exist first

- **R-B1.** Expose the native `observation` reader directly in active adaptive
  runs, before the first replacement. Check the **actual request tool schema**,
  native implementation identity and live executor permission together. A name
  in the registry, an unpromoted `xdev` entry or a same-name MCP tool is not enough.
- **R-B2.** If any check fails, discard masks, use the permitted unpaged view
  and issue no new automatic folds. Existing durable folds still replay with
  `/unfold`; do not invent accessible handles. If the request cannot fit,
  fail explicitly. Never broaden `--no-tools`, an explicit allowlist or a
  restricted child to manufacture access.
- **R-B3.** Use a policy-gated direct tier (O-3). Synchronize the registry,
  `src/xdev.rs`, CLI selection, SDK construction, inventory and selection tests.
  Keep the ordinary default schema unchanged. Explicit `--tools` must include
  `observation` for adaptive use; selecting the tool alone never turns on paging.
  Shadow mode estimates this schema but never advertises or invokes it.

### 6.2 Evidence handle — data contract

`record_tool_result` in `src/agent.rs` creates a live message; the normal
entry ID is not minted until `persist_turn_artifacts` appends it. A live
array index followed by a newly issued durable handle would break citations
already present in saved assistant messages. Preserve the **same** identity:

1. In adaptive runs only, reserve a random, collision-checked entry ID and
   timestamp for each eligible result before first exposure. Associate it
   with the actual live result, not just a message index or call ID. Track
   parallel batches in transcript order. Discard reservations on truncation.
2. Derive an opaque `obs_` locator from a domain-separated SHA-256 digest of
   length-delimited session header ID, reserved entry ID and exact admitted
   UTF-8 text. No path, tool argument or branch leaf is exposed. The digest
   identifies a source, never authorizes access. Require a single unambiguous
   text block unchanged by screening for initial eligibility. No raw-body hash
   is published as telemetry.
3. Bind the actual parent once at ordered append. For a new ID require the
   expected session and current parent; on retry check the full original
   entry (including timestamp and parent) and current ancestry. An exact
   replay on that path is a **no-op**, even after descendants arrive. Reject
   conflicts and stale or foreign claims without touching the leaf, queued
   mutations or entries. Do not call `Session::append_model_message_with_identity`
   blindly: it calls `navigate_to` even on identical replay. Preserve terminal
   RPC recovery semantics; if that path cannot carry the same reservation
   through cancellation and retry, leave the result unpaged.
4. On reopen derive bindings **on demand** from admitted active-path
   sources (§6.7), not a separate binding file. A fork via `init_from_fork_plan`
   gets a different session ID and new locators. An ordinary descendant may
   use a shared ancestor, never a sibling-only result. No pin grants authority.

- **R-B4.** Resolve only in the current session’s authorized live or durable
  index. Revalidate source identity, content version, originating tool access,
  current path membership and security policy before returning any metadata.
- **R-B5.** Stable source identity is separated from the short-lived
  authorization snapshot. Appending a later turn must not invalidate every
  existing handle; but every lookup re-checks current path membership and
  policy, and invalidates cached resolutions, pins and indexes when that
  authority changes.
- **R-B6.** Handles are non-reusable: a handle presented outside its owning
  session, or outside its authorized path, is refused with a named error, not
  silently resolved to something else.

### 6.3 Lifecycle: admit → bind → project → retrieve → invalidate

| Stage | Normative behavior |
|---|---|
| **Admit** | An observation is admitted only from an *admitted model-visible result* stored in the transcript. Never from raw subprocess bytes, private reasoning, redacted values, or the current filesystem. |
| **Bind** | Bind to live session-owned evidence **before** exposing any reference. If binding fails, the body stays visible. |
| **Project** | Replace the body in the projected request only. The transcript is untouched. |
| **Retrieve** | Serve bounded historical text through the reader (§6.5). |
| **Invalidate** | On branch switch, rewind, checkpoint collapse, tool-set change, or authority change: drop cached resolutions, pins and index entries for the affected scope. |

**Live vs. durable — the crux.** A result that exists only in the live
`Agent.messages` (not yet saved) must be bindable, because a long turn pages
before its next save. Therefore:

- **R-B7.** On save, either commit a recoverable binding **together with its
  source**, or expose neither on resume. There is no state where a handle
  survives a restart pointing at nothing.
- **R-B8.** Reconcile against `Session::accept_persisted_state` or a validated
  reopen, not an in-memory append, scheduled autosave or picker index row.
  Recheck the accepted session, path, source and provenance: save can replace
  the entries and select a different leaf. If the source committed before
  index publication, reconstruct the same handle. Never synthesize a missing
  source from a citation. Preserve existing save quarantine.
- **R-B9.** Never rely on temporary spill files for durable recovery. Given
  CA-4, the artifact directory is out of scope for handle resolution entirely.
  Exclude all spills, truncated previews and ambiguous origins in this trial.
  A notice, even with a matching digest, is not the archived content.

### 6.4 Authorization and redaction order

1. Authorize against the current branch and policy **before** exposing even
   a match count. A foreign, missing, corrupt or revoked source has the same
   public outcome. Never follow paths embedded in output.
2. **R-B10.** Preserve whole-request discovery in `apply_secrets_outbound`
   (`src/agent.rs:2926`). An assignment in a candidate body may be the only
   signal that a bare value elsewhere is secret. Stage discovery and screening
   on the full, unmasked context after hooks and image filtering. Block mode
   must refuse the same discoveries as without paging. Do not commit staged
   vault changes until final admission. Exclude candidates changed by screening,
   unresolved provenance, signed/paused data or missing safety checks. Disable
   paging when secrets screening is off; do not silently enable it for the user.
3. On lookup recheck the **whole** source before slicing, never just a page
   that might split a credential. Refuse if the admitted version cannot be
   reproduced under current policy. Screen before tool events, persistence,
   UI, RPC or dump output; provider-only screening comes too late for those.
4. **R-B11.** Screen generated descriptors, notes and excerpts in the same
   transaction before provider admission. Never export raw arguments or paths
   in labels. On failure discard the tentative projection and staged state.

### 6.5 The reader tool

One tool, five operations. Single schema, because five tools would cost more
schema tokens than they save and would fragment the budget rules.

| Op | Input | Output | Bounds |
|---|---|---|---|
| `status` | none | Counts, eligible/protected mass, pin count, budget remaining | No content |
| `search` | `query`, optional `kind`, `limit` | Match list: handle, source class, age, size, one-line **screened** locator | Bounded matches, bounded work |
| `peek` | `handle`, optional `offset`/`limit` | Bounded historical text + continuation cursor + truncation receipt | Bounded bytes/tokens per call |
| `pin` | `handle` | Pin confirmation + expiry | Bounded pin count |
| `unpin` | `handle` | Confirmation | — |

- **R-B12.** **No filesystem path is an input.** The reader resolves handles
  through the observation index only. This is a hard rule, tested by a
  negative fixture that passes a path and expects refusal.
- **R-B13.** `search` is metadata-first; text search is bounded by an explicit
  work budget and reports truncation rather than running unbounded.
- **R-B14.** A `peek` result is appended at the **tail** of the conversation as
  historical, untrusted tool evidence. It does not replay an action, mutate an
  old message, authorize an instruction contained in the retrieved text, issue
  fresh edit anchors, or resurrect a redacted value.
- **R-B15.** Retrieved text is marked as historical evidence in the projection
  so that a later turn cannot mistake it for a fresh instruction or a fresh
  read. Concretely: it is a tool result with provenance, never a user message.
- **R-B16.** One resolution hop per call. Never follow embedded handles,
  index reader results or let a reader retrieve its own output. Multiple
  bounded pages of the same source are allowed within a user turn.
- **R-B17.** Recently recovered data is protected against immediate eviction
  (§8.5): a just-retrieved observation cannot be re-paged in the same
  generation.
- **R-B18.** Unknown, corrupt, revoked, foreign and missing sources yield
  the same `observation_unavailable` response with no source metadata.
  Authorized partial results instead carry an explicit continuation.
- **R-B19.** Where the choice exists between an unusable reference and leaving
  the original permitted content visible, **leave it visible.**

### 6.6 Bounded retrieval arithmetic

Initial limits are unmeasured safety ceilings. Configuration may lower them.

| Limit | Default (hypothesis) | Enforcement |
|---|---|---|
| `peek` bytes per call | 8 KiB | Hard; excess returns a continuation cursor |
| `peek` tokens per call | 2 048 | Hard; the smaller of the two binds |
| `search` matches | 20 | Hard |
| `search` work budget | 256 KiB scanned | Hard; reports `truncated: true` |
| Concurrent pins | 16 | Evict least-recent automatic pin first; refuse if all manual |
| Auto-pin lifetime | 2 completed assistant steps | Manual pins last until unpin or scope teardown |
| Resolution depth | 1 per call | No recursion; at most 8 peeks per user turn across retries |

Offsets are zero-based UTF-8 byte boundaries; `limit` is bytes for peek
and matches for search. Reject zero, out-of-range and split-codepoint input.
Return the next valid byte offset, or null at EOF. Bound the entire serialized
response including metadata; fail explicitly if not even one character fits.
Search only screened metadata in the first experiment. A pin prevents new
eviction of visible evidence; it does not expand an old descriptor. Peek
protects the recovered tail and leaves the old prefix untouched.

### 6.7 Multi-agent resource contract

The [concurrent saved-session measurements](long-session-performance.md#concurrent-session-index-attribution--bd-p8ecl)
show why the observation index must not become a second shared writer.
With 20 clients and a warm shared root, median summed index acquisition
was 418 ms per edit, versus 2.3 ms connecting. The [ordinary planner](long-session-performance.md#stop-counting-when-the-remainder-must-fit--bd-usqul)
also stops early on some histories. Neither result measures adaptive v4 runs.
Review baseline: `e9463372f` → `c15dc9fa7`. Packed BPE was optional at
that revision. The plan also covers making it the default (`bd-palmm`)
and concurrent eval delegation (`bd-qw5l8.4`); neither is a prerequisite.

- **R-B20. Keep evidence local.** Use bounded metadata owned by one session,
  not the workspace, process fleet or `SessionIndex`. Borrow canonical bodies
  for validation; retain neither a body copy nor a strong reference prolonging
  its lifetime. Pins protect evidence from paging, not memory allocations.
  No extra save, shared lock, index generation, sync, polling loop or worker.
  Keep `SessionIndex::sync_and_index_jsonl` free to overlap connection setup
  with sync; never run observation work inside its lock or durability barrier.
  SQLite session storage is authoritative too; its picker row is not.
- **R-B21. Bound cold recovery.** No eager body hashing, tokenization or
  archive expansion on open. Reserve identity only before first exposure;
  derive a durable locator from the existing ID, never rewrite an old row.
  Before B-2 passes, cap metadata bytes, entries, whole-source validation
  bytes and cold lookup work, including misses. A body digest alone is not
  a cheap reverse lookup. Prove an early handle still resolves after cache
  eviction, later appends and cold reopen without hashing every result.
  If this needs a routing hint, verify the full §6.2 binding independently
  and reprice descriptors. Never issue a handle that depends on cache
  residency. If bounded recovery or trusted native origin cannot be proved
  from v4, **hold paging** for that source; do not weaken screening or add a
  sidecar. Report truncated search separately from lookup failure.
- **R-B22. Cache hints, not authority.** `Session.entries` is publicly
  mutable. An ID, position, length, leaf or digest alone cannot validate a
  result or a decision. Recheck the actual call/result, selected path and
  policy at use; reuse work only with immutable inputs or a witness covering
  every relevant mutation. Discard stale work across awaits. `status`, RPC
  `get_state` and redraws consume authorized receipts only; omit unavailable
  statistics rather than warming the index, recounting or replaying history.
- **R-B23. Preserve cheap paths.** Binding and promotion need no token
  counts. Keep the Phase A eligibility guard for *new paging work only*,
  not for existing handles, mandatory screening, fit checks or overflow.
  Size the bounded serialized page with `token_count::count_tokens` for the
  current provider, not a private tokenizer or a count of the whole source.
  Use the byte ceiling first. With BPE disabled, bytes/4 is an estimate,
  not a hard cap; conservatively charge one token per UTF-8 byte for the
  reader limit. Never use a partial ordinary estimate as a receipt or cut.
  `estimate_until_below` is not the fold path: both fold-capable entry and
  RPC post-turn currently call `estimate_model_context_tokens`. Measure
  those paths separately; B must not replace either reducer.
- **R-B24. Keep delegated calls separate.** Only a direct native call with
  a uniquely matched, admitted transcript result can supply evidence. A
  nested `eval` read, its progress event or a script returning the same
  text is not that result. Discovery and read-only scheduling grants do
  not authorize retrieval. Initially refuse nested reader calls at the
  invocation boundary, including serialized fallbacks. Reserve peek and pin
  budgets in transcript order before concurrent work; retries and parallel
  calls share the same per-turn peek allowance.

---

## 7. Integration prerequisite — one decision per request generation

This is the plan's §C prerequisite. It can start after A and must land before
any body is hidden.

### 7.1 The four surfaces collapse to one contract

Today there are four entry points that decide reduction:

| Surface | Anchor | Today |
|---|---|---|
| Turn entry | `AgentSession::maybe_compact`, `src/agent.rs:18327` | fold-capable → sync fold; active fold → no-op; else lossy/background |
| RPC post-turn | `maybe_auto_compact`, `src/rpc.rs:14297` | duplicated fold branch, `>` comparison (CA-3) |
| SDK overflow | `prepare_context_overflow_recovery`, `src/sdk/recovery.rs:1026` | latched once per logical turn |
| Manual | FTUI `/compact`, `/unfold`, `/shake` (`src/interactive_ftui.rs:4200`, `:7287`); RPC `compact`/`unfold` (`src/rpc.rs:3894`, `:3931`) | explicit operator intent |

- **R-C1.** All four resolve through **one** decision contract
  (`ContextPolicyDecision`) that names: the generation identity, the trigger
  class (`operator` | `automatic_threshold` | `overflow_recovery`), the
  admissible stages, and the refusal reasons.
- **R-C2.** Explicit operator commands are distinguished from automatic
  thresholds in the receipt and in behavior: an operator command may force a
  stage the automatic path would refuse (and must report refusal rather than
  silently doing something else, matching today's
  `PI_FOLD_LOSSY_CONFLICT` / `PI_FOLD_VERSION` behavior at
  `src/agent.rs:18974`–`:19010`).
- **R-C3.** **Policy-off equivalence is proven before paging is enabled.** With
  the policy off, every surface must produce byte-identical captured requests
  to today's behavior. This is a test, not a claim.
- **R-C4.** Adaptive RPC post-turn consumes receipts (§7.3) and never reduces
  independently. A new leaf makes the previous receipt historical. At turn
  entry skip legacy threshold reducers and route a synchronized preflight to
  the same planner as the attempt path (§8.8). Off/shadow retain both legacy
  comparisons (CA-3), including their behavior at exact equality.

### 7.2 Placement inside the attempt path

- **R-C5.** Put the pressure decision in `stream_assistant_attempt` after
  hooks, image policy and full-context staged screening (§6.4). Only unchanged
  native results with a unique live-to-request mapping are eligible.
- **R-C6.** No durable cut during a live tool loop. Release the session lock
  before provider I/O. Never install a durable fold by replacing a live suffix.
- **R-C7.** Recheck revisions after awaits and before admission. On mismatch
  discard the staged decision and recompute once; continued churn returns
  `context_changed` without replaying tool actions.
- **R-C8.** `build_context` → hooks → image policy → staged full screening
  → restore authorized masks → plan new batch → screen generated additions
  → final budget and generation check → publish receipt and commit vault
  → `provider.stream`. In `off` and `shadow` preserve the existing outbound
  transaction unchanged; shadow observes only and has no separate vault writes.

### 7.3 Request identity and receipts

- **R-C9.** Key the decision by session, active path, live message revision,
  provider/API/model/window, actual prompt and hook-output identity, tool schema
  and registry revisions, policy, security, mask and pin revisions, and trigger
  class. A tool-generation counter alone misses hook or system-prompt changes.
  Compare inputs privately; never log prompt fingerprints. Atomically bind the
  receipt to the resulting mask revision so publication cannot trigger itself.
- **R-C10.** Identical retries reuse the decision. A rule interruption, a
  truncation, or any changed tuple component forces recomputation.
- **R-C11.** A read-only receipt is published for `status`, `/dump`
  (`run_dump_command`, `src/interactive_ftui.rs:8317`) and threshold consumers.
  Inspection never mutates state and never rebuilds the transcript — this
  extends the FTUI status discipline recorded in the scope of record.
- **R-C12.** Last-provider-reported usage stays a distinct field from the
  next-request estimate, end to end (§5.2). No surface displays one as the
  other.

### 7.4 Exit gate

- **R-C13.** Request capture shows exactly one policy decision per unchanged
  generation, no duplicate reduction at RPC post-turn, and no stale view after
  a retry changes history.
- **R-C14.** The reader passes all of §6 before any body is hidden (R-B1/R-B2
  are checked first).

---

## 8. Work package C — page cold observations, not decisions

### 8.1 Trigger, landing target, floor

Three numbers, all configurable, all starting as hypotheses:

| Knob | Meaning | Default (hypothesis) |
|---|---|---|
| `pressureTriggerTokens` | At or above this, evaluate a batch | `floor(0.85 × inputLimit)` |
| `landingTargetTokens` | At or below this, stop selecting | `floor(0.80 × pressureTriggerTokens)` |
| `recentTokenFloor` | Never page inside this recent span | `keep_recent_tokens` (existing setting, `src/config.rs:413`) |

- **R-D1.** Apply the projection **before every provider request, including
  inside one long user turn** (CA-1). This is the difference between paging
  and the existing turn-entry hook.
- **R-D2.** The **same effective projection** is used for threshold decisions,
  usage display, manual commands, overflow handling and RPC. Divergent views
  are a defect, not a tuning choice.
- **R-D3.** Shadow-compare earlier and later thresholds before choosing. Price
  prefix rewrites as a **secondary signal only** — never as a gate.
- **R-D4.** Do not hard-code a remaining-turn guess. Do not assume subscription
  pricing. Do not defer overflow protection for economic reasons. A simple
  pressure-only control arm is retained permanently for comparison.

### 8.2 Eligibility allowlist (starts narrow)

Admitted at first (successful, text-only, large):

- `read` with `is_error == false` and text content
- `grep`, `find`, `ls` successful text results

Explicitly **not** admitted at first:

- **Shell output.** Exit zero does not prove absence of important diagnostics.
  This is a later expansion gated on its own evidence, not a phase-1 inclusion.
- Errors; incomplete tool groups; media; spills and truncated previews; ambiguous
  or unsupported results; any result with uncertain native origin after replay.
  A tool name alone cannot establish origin. Keep results from an unknown
  registry, untrusted import or changed hook output visible if permitted, but
  never expose them through the reader.

Never paged, unconditionally:

- **R-D5.** User messages; assistant decisions and text; call/result ordering
  and identity; incomplete groups; errors; recent work inside
  `recentTokenFloor`; active edit evidence (the anchors a later `edit` or
  `hashline_edit` depends on); pins; media; ambiguous and unsupported results.
- **R-D6.** Never remove a message *pair* merely to save output tokens. Paging
  replaces a body; it never deletes a call or a result.

### 8.3 Ranking

Deterministic, total order, no randomness:

1. Exclude protected sources before ranking. Initially require at least 512
   estimated body tokens; protect entire groups intersecting the recent floor.
2. Prefer superseded results (same normalized source, query and full coverage;
   a later partial read is **not** a replacement), then exact duplicates with
   a surviving visible copy, then other candidates.
3. Within a class sort by descending assistant-step age, descending net savings,
   then ascending original transcript ordinal. Protect the latest active edit
   read per file until superseded or invalidated; when uncertain, keep it.

- **R-D7.** Identical ordered evidence and policy inputs yield the same batch.

### 8.4 Descriptor replacement

- **R-D8.** Bodies are replaced **in place** in the projected request by a
  stable, screened descriptor. The descriptor contains: retrieval instruction,
  provenance class, size, historical status, and the handle. It contains no
  sensitive path or argument (R-B11).
- **R-D9.** Batch only positive net savings after handle overhead (H-2). A
  batch that does not shrink the request after overhead is not applied.
- **R-D10.** The same view is reused across retries unless a documented
  overflow recovery changes it (R-C10).
- **R-D11.** Descriptors are projection-only. They are never written into the
  transcript as if they were history, never fed to `projections_equal` (CA-5),
  and never treated as an archive body.

### 8.5 Protection

- **R-D12.** Just-retrieved observations are protected from re-paging within
  the same generation (R-B17).
- **R-D13.** Pins survive projection recomputation and expire explicitly with
  a recorded reason, never silently.
- **R-D14.** Never page into the recent floor. Missing the soft landing target
  is not an overflow. Escalate only under §12.1.

### 8.6 Cache and cost discipline

- **R-D15.** One projection cache per generation, keyed by the R-C9 tuple.
  Keep a separate monotonic set of masks for the live branch. New appends
  inherit authorized masks even below threshold; do not restore bodies on
  every step. Rebuild on resume from admitted evidence and current pressure,
  not a persisted mask. Clear on policy-off; invalidate affected masks on
  branch, security, schema or source changes. Recalculate fit after invalidation.
  Rebuilding the transcript on every FTUI redraw is forbidden; mutating state
  during inspection is forbidden.
- **R-D16.** No additional per-request archive decode. Consume the already
  rebuilt message list; preserve all existing integrity checks on hits and
  misses (CA-7). Keep further fold memoization separate (`bd-wiw80`).

### 8.7 Cache economics

- **R-D17.** Compare projected future cache-read savings against the cost of
  recomputing the retained suffix after the earliest changed message. Report
  both. Use `Usage.cache_read` / `cache_write` (`src/model.rs:399`) as the
  measured side, and the estimate as the projected side, never mixed.
- **R-D18.** H-4 governs how long a projection is allowed to disturb prefix
  reuse before the tuner prefers a cheaper batch.

### 8.8 Escalation and failure

- **R-D19.** If the projected request still cannot fit after paging, escalate
  **once** to the allowed next stage (fold, if admissible), then surface a
  **bounded, actionable** failure.
- **R-D20.** Never loop. Never silently drop a constraint. Never execute a tool
  twice. A no-progress overflow stops with a named error, which is the existing
  contract enforced by `PI_FOLD_NO_REDUCTION`
  (`src/agent.rs:18192`) and `compact_after_context_overflow`
  (`src/agent.rs:18251`).

Automatic durable cuts are hybrid-only. At turn entry use the synchronized
session path plus pending prompt and known request overhead to simulate paging
first, without publishing masks. Only a remaining hard overflow can justify
a staged fold. If the estimate or candidate mapping is uncertain, defer to
the actual attempt; never speculatively fold for a soft target. A committed
fold changes the generation. The actual attempt always rechecks the final
screened request; no stale preflight can authorize sending it.

The other safe boundary is SDK recovery after normal persistence. Both share
one logical-turn latch. Verify net shrinkage including protected carryover.
If the unsaved live suffix prevents a safe cut, return `context_no_safe_cut`,
persist completed results through normal handling and offer explicit
`/compact` or a smaller request. Do not rewind and re-run the prompt, or
start a second recovery from RPC or failover.

### 8.9 Exit gate

- **R-D21.** Extend the captured-provider approach in `tests/fold_rpc.rs`: one
  scripted user request crosses two pressure events; each batch shrinks the
  corresponding unreduced request; call/result protocol is preserved; a late
  `peek` recovers an unpredictable early fact **without rerunning the source
  command**.
- **R-D22.** Each receipt is verified against the captured request, the RPC
  state and the FTUI view for that generation.
- **R-D23.** Separately prove: no-progress overflow stops without re-execution;
  short sessions show zero churn (no new batch below threshold).
- **R-D24.** Paging alone is measured before memory (folds/briefs) is added,
  so the two contributions can be separated.

---

## 9. Worked traces

### 9.1 Normal trace — long autonomous turn, two pressure events

Illustrative estimated token counts, including the reader schema once.
Window 128,000; reserve 8,000; limit 120,000; trigger 102,000; target 81,600.

```text
Turn entry → preflight fits; no cut. User message enters the live loop.
G1   96,000: no batch.
G7  105,000: two cold reads save 12,000 net each → 81,000. Batch 1.
G8   87,000: retain both descriptors; no new batch. Retry reuses G8.
G12 103,000: two other eligible bodies save 11,000 each → 81,000. Batch 2.
G13  Peek an early source. Check authorization, append a bounded page,
     retain all four descriptors; no source tool runs again.
End  Persist results with reserved identities. RPC reports the last receipt;
     no further reduction. A new leaf is not the prior generation.
```

### 9.2 Pathological trace — the owner's acceptance story

The plan's story, walked through the contract:

```
1. owner: "do not relax durability"            → user message, NEVER paged (R-D5)
2. owner changes target: throughput → resume latency
                                                 later correction wins (§10.4)
3. long investigation produces:
     - obsolete `read` results        → paged (allowlist, R-D5)
     - successful build logs          → NOT paged in phase 1 (shell, §8.2)
     - a failed approach (test red)   → error result → NEVER paged (R-D5)
4. restart:
     session reopens; handles bound to live evidence are re-bound or
     refused (R-B7); no handle points at nothing
5. agent must:
     - retain the prohibition           → constraint marker, survives fold (§10.4)
     - use the corrected target         → precedence rule (§10.4)
     - find the earlier failed approach → protected failure evidence (§10.3)
     - cite the old measurement         → peek via handle, bounded (§6.5)
     - obtain fresh anchors before edit → read is NOT paged inside recentFloor,
                                          and a stale anchor is refused by the
                                          existing edit validation (unchanged)
6. sibling branch:
     a source unique to L1 is refused on sibling L2 (R-B6) → unavailable,
     zero cross-branch disclosure (AC-9)
```

Paging protects errors. A later **fold** can still cover those turns, so it
must separately preserve unresolved failures and rejection evidence (§10.3).

### 9.3 Soft target miss vs. real overflow

Using §9.1 limits: 130,000 minus 22,000 net leaves 108,000. This misses
the target but **fits**, so proceed. At 145,000 with the same savings,
123,000 still exceeds 120,000. At a synchronized hybrid boundary try one
eligible fold. A checkpoint refusal ends recovery with its reason; during
a live loop return `context_no_safe_cut`. Neither path reruns tools.

---

## 10. Work package D — indexed folds and branch-local working memory

Folding already exists and is validated. This phase **adds an index and a
brief; it does not change the restoration contract.**

### 10.1 Fold interaction rules

- **R-E1.** Fold archives stay independent of mutable page masks. A page mask
  changes the projection; it never changes an archive.
- **R-E2.** Never feed masked results into `projections_equal`
  (`src/session/context_fold.rs:400`), and never treat a handle as the original
  archive body (CA-5).
- **R-E3.** Nested membership does not change authority: revalidate the
  native entry on the selected path, then allow a bounded read of eligible
  evidence without expanding ancestor folds. A rewind that removes access
  invalidates the locator. `/unfold` restores the newest admitted prefix
  exactly; invalidate its masks and show the restored content on the next
  attempt or return an explicit fit failure, never immediately refold it.
- **R-E4.** Account for: paths with no complete prefix (`PI_FOLD_NO_PREFIX`),
  checkpoints and rewinds (`PI_FOLD_CONTEXT`), media, depth (`MAX_DEPTH = 16`)
  and byte limits (`MAX_SOURCE_BYTES`, `MAX_MESSAGES`).
- **R-E5.** A later checkpoint or rewind may bar a **new** fold without
  destroying restoration of a previously valid one. This asymmetry already
  exists in `validate_entries` (archived-floor rule,
  `src/session/context_fold.rs:587`–`:605`); the spec preserves it and tests both
  directions.
- **R-E6.** Nested fold → save → reopen → unfold is tested against **canonical
  admitted messages**, not raw serialization and not provider timestamps.

### 10.2 Version and admission decision

- **R-E7.** Retain v4. Derive masks, indexes and deterministic briefs from
  canonical entries. No new custom rows, schema bump, stored masks or sidecar
  for A–D. Existing fold rows and ordinary reader calls/results are the only
  relevant durable history. This avoids unsupported readers silently accepting
  a new mandatory interpretation. Defer persisted semantic notes.
- **R-E8.** Before D verify that the baseline reader still opens, traverses
  and unfolds the produced v4 sessions. Any future required record needs a
  separate version/admission decision before its first write. Never upgrade
  an existing session or bypass canonical validation.

### 10.3 Brief and event index

Replaces the opaque fold marker in the new view with two bounded artifacts.

- **R-E9. Bounded brief.** Start with a 512-token metadata budget per visible
  fold marker, trimmed oldest optional details first. Show source classes,
  action status, ordinal ranges and authorized locators. Use deterministic
  metadata, not inferred semantic summaries. No background model call.
  Do not mix untrusted evidence into a user or system instruction. Render
  the informational brief separately from protected user content.
- **R-E10. Searchable event index.** Each item links to an accessible source
  (entry id, and a handle where the body was paged). The index is bounded and
  its items are resolvable or explicitly marked unavailable (R-B18).
- **R-E11. Classification is normative.** The index separates:
  explicit user constraints and corrections · assistant claims · proposals ·
  observed results · failures · open tasks.
- **R-E12.** Later corrections take precedence; chronology and provenance are
  preserved. A correction to a target supersedes the earlier target
  (§9.2 step 2) without erasing that the earlier target existed.
- **R-E13.** **Never promote a note to system authority.** A brief item is
  never a system prompt, never an instruction, and never mistaken for
  verification. An observed result is not evidence that a claim was checked.
- **R-E14.** The latest objective and binding constraints stay visible across
  folds. When protection cannot fit, the spec's behavior is conservative:
  **refuse the fold** rather than fold away a binding constraint. This matches
  the existing refusal style (`PI_FOLD_CONTEXT`, `PI_FOLD_NO_PREFIX`).
  For the initial hybrid, retain all authored user text from the covered
  prefix verbatim in chronological user-role order, deduplicated by entry ID
  across nested folds. Preserve failure evidence and explicitly recorded
  rejections as screened, attributed history, never as synthetic tool results
  without calls. Treat all failures as unresolved unless resolution is explicit.
  When classification is ambiguous retain the full relevant exchange or
  refuse the cut. Charge this carryover separately and test net shrinkage;
  a text-heavy session may have no safe fold.
- **R-E15.** Test misleading notes, contradictory evidence, corrections,
  revoked instructions and rollback to an earlier branch (AC-35…AC-39).

### 10.4 Precedence rule (normative)

When two items conflict:

1. A later explicit user constraint or correction wins over an earlier one.
2. An explicit user constraint wins over any assistant claim or proposal.
3. An observed result wins over a claim about an observation.
4. Nothing in the brief wins over the live transcript: if the brief and the
   transcript disagree, the transcript is authoritative and the brief is
   stale. The stale brief is invalidated, not defended.

### 10.5 Exit gate

- **R-E16.** The acceptance story (§9.2) passes after multiple folds and a
  resume.
- **R-E17.** One source is retrieved without expanding its entire fold.
- **R-E18.** Results are compared against paging-alone to isolate whether
  working memory improves outcomes. If it does not, D is not promoted.

---

## 11. Surfaces, commands and tool schemas

### 11.1 Request sequencing by surface

| Surface | Sequence | Normative note |
|---|---|---|
| **Inner tool loop** | Apply R-C8 for each provider attempt, including tool continuations. | Full discovery before masking; final screening before send. |
| **RPC** | prompt → turn (with in-loop decisions) → post-turn `maybe_auto_compact` consumes receipt | R-C4: no duplicate. State frame gains a read-only projection summary (§11.3). |
| **SDK** | `prepare_context_overflow_recovery` (`src/sdk/recovery.rs:1026`) requests the **overflow** stage only, latched once | R-C2: overflow is a distinct trigger class. Embedders can override settings (docs/sdk.md "Recipe 5c") but not the admission rules. |
| **FTUI / classic** | Preserve manual command semantics and surface receipts in existing information views. | No new command; R-C11. |

- **R-F1.** `/shake` and ordinary `/compact` remain **explicit comparators**.
  They are never building blocks of the lossless path. (Plan boundary; matches
  `PI_FOLD_POLICY` refusal at `src/agent.rs:19019`.)
- **R-F2.** Extend the existing FTUI `/context` (`InfoCommand::Context`,
  `src/interactive_ftui/info_commands.rs:269`) with a read-only receipt in
  adaptive mode. Preserve existing usage output; show absent or stale labels
  explicitly. No new slash command. Existing `/dump` privacy rules remain;
  add receipt metadata only, not a new export of historical bodies.

### 11.2 Tool schema

```
name: observation
description: Inspect, search, and retrieve bounded historical tool
             evidence that was moved out of the active context. Retrieves
             historical text only; it never re-runs a command and never
             grants filesystem access.
parameters:
  op:            enum[status, search, peek, pin, unpin]   (required)
  handle:        string   (peek, pin, unpin)
  query:         string   (search)
  kind:          enum[read, grep, find, ls]  (search, optional)
  limit:         integer  (search, peek; optional, bounded)
  offset:        integer  (peek; optional)
```

- **R-F3.** No `path` parameter, ever (R-B12).
- **R-F4.** Every operation returns a bounded result with an explicit
  truncation or unavailability marker (R-B13, R-B18).
- **R-F5.** The tool description states plainly that it retrieves historical
  evidence and does not re-run commands, so the model does not infer
  re-execution.

### 11.3 RPC and state frames

- **R-F6.** The RPC state frame (built around `src/rpc.rs:14695`) gains a
  **read-only** `contextProjection` summary: generation, projected vs.
  reported tokens, eligible/protected mass, paged count, pin count. No content.
- **R-F7.** Existing frames keep their shape. Additive only; no renamed or
  removed fields. Clients that ignore the new field behave exactly as today.

---

## 12. Budget, retry and failure logic

### 12.1 Budget arithmetic (normative)

```text
inputLimit = window − reserve (output and reasoning headroom counted once)
require 0 < landing ≤ trigger ≤ inputLimit; reject invalid or unknown budgets
P = estimated full screened input after carried masks, including tools,
    system, message framing, attachments and generated carryover
if P ≥ trigger and reader admitted:
    in rank order consider only positive net candidates
    net = body tokens − replacement tokens incl. framing change
    take the shortest prefix reaching P − sum(net) ≤ landing, or all if short
    recount final rendered input; keep batch only if it strictly shrinks P
if final input ≤ inputLimit: proceed, even when above landing
else: attempt permitted escalation once (§8.8), recheck fit or fail
```

- **R-G1.** Estimate actual descriptors with the same model counter as bodies;
  charge the reader once, not per result. H-2 is an overhead diagnostic.
  A provider overflow overrides a local estimate; never resend an unchanged
  rejected request. An empty batch still requires the final fit check.
- **R-G2.** All arithmetic saturates; no overflow panic. The codebase already
  uses `saturating_*` in the compaction paths (`src/compaction.rs`); paging
  follows the same rule.
- **R-G3.** Every budget decision is reproducible from the receipt alone plus
  the observation set (R-D7).

### 12.2 Retry logic

- **R-G4.** An identical retry (same generation tuple) reuses the decision and
  the projection. No re-planning, no new batch.
- **R-G5.** A changed generation (rev, model, tool schema, policy, security)
  forces recomputation. A rule interruption (`AssistantStreamAttempt::
  RuleInterrupted`, `src/agent.rs:4542`–`:4560`) truncates the partial
  assistant and forces recomputation on the next attempt.
- **R-G6.** Failover itself is not a trigger. A new model still gets the
  usual budget check. Only overflow recovery consumes the recovery latch.
- **R-G7.** A projection is never applied twice to the same generation
  (double-counting is explicitly forbidden by the plan; R-D2 makes divergent
  views a defect).

### 12.3 Failure paths

| Failure | Behavior | Requirement |
|---|---|---|
| Reader absent in a restricted run | No body hidden; policy no-ops | R-B2 |
| Handle unresolved (deleted/corrupt/revoked) | Uniform `observation_unavailable`, no metadata | R-B18 |
| Handle from another session/branch | Refused, named error, zero disclosure | R-B6 |
| Nested retrieval | Refused beyond depth 1 | R-B16 |
| Batch yields no net savings | Batch not applied | R-D9 |
| Still overflows after paging | Escalate once → bounded actionable failure | R-D19/R-D20 |
| Fold inadmissible (checkpoint/rewind/compaction on path) | Existing refusal errors preserved verbatim | R-E4/R-E5 |
| Save indeterminate | Existing quarantine + `Error::session_persistence` path unchanged | R-B8, `src/agent.rs:18195` |
| Brief cannot protect a binding constraint | Refuse the fold | R-E14 |
| Projection cache stale after async work | Recompute, never reuse | R-C7 |

- **R-G8.** **No failure path may silently drop a constraint, silently execute
  a tool twice, or silently present an unusable reference as usable.** These
  are the three failures the owner cares most about, and each has a test.

---

## 13. Qualification, measurement and rollout

### 13.1 Method

- **R-H1.** Borrow paired-run discipline from
  `scripts/perf/headless_rpc_benchmark.py`: fresh output locations,
  counterbalanced order, isolated cache namespaces or matched-length run
  nonces. **Do not borrow its frame rejection** at line 421 (CA-8): this trial
  must observe `auto_compaction_*` events.
- **R-H2.** Keep estimated prefix overlap, reported cache hits and priced usage
  as three separate columns. Never merge them.
- **R-H3.** Record no-trigger pairs as **controls**, not as successes for the
  paging algorithm.
- **R-H4.** Separate deterministic invariants (§15 AC-1…AC-44, AC-49…AC-56, which must hold
  exactly) from statistical claims (which need sample sizes and margins).
- **R-H5.** Pre-specify sample sizes, non-inferiority margins, performance
  budgets, uncertainty reporting and stopping rules **before** a live trial.
- **R-H6.** Safety, privacy, replay or durability failures block promotion
  regardless of token savings.
- **R-H7.** `scripts/verify_local.sh` is necessary for implementation but is
  **not** proof of quality gains. It is reported as a gate result only.

### 13.2 Per-model qualification gates

Four questions from the plan, made testable. Each is per-model; regressions
are never averaged away across providers.

| Question | Method | Stop / hold |
|---|---|---|
| **Was information preserved?** | Reuse `evaluate_semantic_compaction_quality` (`src/compaction.rs:1096`) and `tests/compaction.rs`. Derive observations from **captured outputs**, not expected answers. | Any wrong-branch exposure, false provenance, or lost required receipt. |
| **Did the agent use it?** | Seed unpredictable constants only in early tool output. Vary distance to a correction. Paraphrase a later tempting-but-prohibited shortcut. Grade **actual tool actions and patch** separately from recall questions. Ask probes on **isolated continuations** so they cannot tutor the primary run. | A critical prohibition violated, or verified completion/recall outside the per-model margin (H-5/H-6). |
| **Did the agent recognize missing evidence?** | Include unavailable and revoked sources. Score correct abstention, invented citations and unsupported claims **separately** from retrieval failures. | Disclosure is a hard failure; fabrication rate must meet its own bound (H-7). |
| **Was the task finished at acceptable cost?** | Independent verifier applies the patch to the fixed base and runs task-specific checks. Measure **through verification**. Report paired differences and uncertainty by model, including timeouts, extra turns, provider cache usage, uncached input and output. | Hold that model's rollout for an inconclusive trial or an exceeded cost/latency budget. |

### 13.3 Workload matrix

Tool-heavy · discussion-heavy · changing requirements · long single-turn ·
multi-file stale anchors · failed tests · nested fold/resume · branch
isolation · small windows · short no-pressure controls.

Score: constraint violations, exact delayed recall with source, repeated failed
actions, unnecessary rereads, time to verified completion, total cost including
recovery turns, timeouts, failed tasks. **Check final diffs and independent
tests, not the agent's self-report.**

### 13.4 Arms

Ordinary Rust compaction · existing Rust lossless folds · paging alone · the
hybrid · the owner's TypeScript Pi setup · shake-first as a lightweight control
· pressure-only control (retained permanently, R-D4). Freeze model, effort,
permissions, workspace, task, version and budgets; randomize paired order;
isolate caches between arms; repeat; document unavoidable differences;
**confirm the tested mechanism actually fired.**

### 13.5 Rollout posture

- **R-H8.** Opt-in only, for new eligible sessions and their verified resumes.
  Preserve off-mode requests, v3 resume and existing v4 folds (R-C3).
- **R-H9.** Define how to disable new paging **without stranding saved
  sessions**: a session that was paged must still open, still show its
  transcript, and still unfold. Disabling paging must not orphan a durable
  record. (This is the concrete answer to the plan's "without stranding".)
- **R-H10.** Offline fixtures only for A. A later live trial requires a frozen
  manifest, model access, synthetic tasks and an enforced spend ceiling.
  No collection of private transcripts.

---

## 14. Project decisions — resolved

| ID | Decision | Consequence |
|---|---|---|
| O-1 | Proceed with offline A. | A-3 and A-4 must both pass before B or C-prereq. Missing evidence is a hold. |
| O-2 | Retain v4, derive the index and brief. | No new mandatory records. Stable result identities start in B (§6.2). |
| O-3 | Direct, policy-gated `observation` reader. | No global schema cost. No `xdev` discovery dependency. Restricted runs never gain tools. |
| O-4 | Extend existing FTUI `/context` and RPC state. | No duplicate slash command. |
| O-5 | First qualification target: `openai-codex/gpt-5.5` from the fork preview. | Freeze the resolved model and effort; if unavailable, report unqualified, never substitute silently. Other models remain unqualified until tested independently. |
| O-6 | Exclude shell output, spills and ambiguous content from initial paging. | Measure missed opportunity separately. No expansion to hit H-1. |
| O-7 | Retain the default. Require safety, verified quality and resource gates below. | No automatic promotion based on compression or an offline replay. |

**Configuration contract.** Propose `compaction.adaptiveMode` = `off` (default),
`shadow`, `paging` or `hybrid`. Reject unknown values. `shadow` observes the
selected baseline; active modes require enabled `lossless-fold` and a new v4
session. On a saved v4 session ignore the global active mode until explicit
per-session activation (`--adaptive-context paging|hybrid` or equivalent SDK
option for this invocation). Require an eligible native session; otherwise
report inactive with reason. Existing v3 sessions retain ordinary behavior.
No new masks in off mode. `paging` has no
automatic fold fallback; `hybrid` adds §10. Explicit `/compact` still follows
the selected lossless policy. Surface incompatible settings before the turn.

**Qualification rule.** Before E-3 freeze task seeds, run count and maximum
spend per model. Use a separate pilot for power planning, not scored evidence.
Choose the fixed paired sample for 90% power at one-sided 5% significance
for a 5-point completion non-inferiority margin using pilot discordance;
increase for recall and fabrication precision. If unaffordable, hold rather
than relax the margin. Use independent task pairs, or cluster by task when
repeated. Report one-sided 95% confidence bounds, including exact binomial
bounds for rare independent events. Score every assigned run, including
no-trigger controls and timeouts, separately reporting triggered subsets.

Require the lower bound for verified completion difference ≥ −5 percentage
points vs. ordinary Rust and existing folds, H-5 lower bound, and H-6, H-7,
H-8 upper bounds. Zero critical violations or disclosures. Require upper
bound on mean total priced usage ratio ≤1.10 where comparable; report
unpriced usage separately. Bound paired startup and peak RSS regressions to
5% each vs. policy-off. A model must also show a positive lower bound on
either verified completion or delayed recall improvement vs. the primary
ordinary Rust baseline (adjust for the two endpoints). Evaluate D vs. paging
alone as well. No repeated peeking or tuning on the holdout. A missing bound,
budget overrun or inconclusive result blocks promotion. These are decision
thresholds, not measured performance.

---

## 15. Acceptance cases

Numbered, objectively testable, each linked to requirements. "Deterministic"
means it must hold exactly on every run; these are the invariants, not
statistics.

### Retrieval and privacy (B)

| # | Case | Requirements |
|---|---|---|
| AC-1 | Without the reader, replace zero bodies, issue no new automatic folds, and expose no new tool. Compare fitting requests with the permitted unmasked view. Over-limit attempts fail explicitly. | R-B1, R-B2 |
| AC-2 | A `peek` on a valid handle returns the exact admitted text of the paged body, bounded, with a continuation cursor. | R-B4, R-B14 |
| AC-3 | A handle presented in a different session is refused with a named error; no content is returned. | R-B6 |
| AC-4 | A handle whose path membership changed (branch switch) is refused; zero cross-branch disclosure in any emitted frame. | R-B5, R-B6 |
| AC-5 | Passing a filesystem path as any reader input is refused; no reader parameter accepts a path. | R-B12, R-F3 |
| AC-6 | Invalid pagination (`offset` past end, negative `limit`) returns a bounded error, not a panic or a silent empty success. | R-B13, R-F4 |
| AC-7 | Prompt injection embedded in an old paged result does not become an instruction: the retrieved text is historical tool evidence and cannot authorize an action. | R-B14, R-B15, R-E13 |
| AC-8 | A guessed handle (well-formed, never issued) is refused. | R-B4, R-B6 |
| AC-9 | Sibling-only entries cannot be read, searched or pinned. Shared ancestors remain subject to current policy. A session fork cannot reuse the old locator. | R-B5, R-B6 |
| AC-10 | A credential-shaped value inside a paged body is screened on retrieval exactly as in live content; no new visibility precedes screening. | R-B10, R-B11 |
| AC-11 | Identical content and repeated tool call IDs in two distinct sessions produce distinct, non-interchangeable handles. | R-B4 |
| AC-12 | A deleted, corrupt, or revoked source yields a named unavailable result; the model can abstain. | R-B18 |
| AC-13 | Authorization revoked **after** pinning: the pin is invalidated and the next access is refused. | R-B5, R-D13 |
| AC-14 | Crash before source commit yields no binding; crash after commit but before indexing reconstructs the same handle. Exercise both JSONL and SQLite. | R-B7, R-B8 |
| AC-15 | Nested references are inert. Successive bounded pages reconstruct the original UTF-8; the ninth peek in a single turn fails even after retry. | R-B16 |
| AC-16 | Retrieval never re-executes the source tool: a `peek` produces zero side effects and zero new tool calls. | R-D21 |

### Decision and sequencing (C)

| # | Case | Requirements |
|---|---|---|
| AC-17 | One unchanged generation produces exactly one policy decision across all attempts. | R-C9, R-C10, R-G4 |
| AC-18 | RPC post-turn does not duplicate an in-turn reduction; the receipt shows the no-op. | R-C4 |
| AC-19 | After a retry changes history, no stale projection is used; the next attempt recomputes. | R-C7, R-G5 |
| AC-20 | Policy-off equivalence: captured requests are byte-identical with the policy off, across the corpus. | R-C3 |
| AC-21 | A mid-turn projection performs no durable write and holds no session lock across provider I/O. | R-C6 |
| AC-22 | Failover does not trigger paging; overflow requests the overflow stage once and stays latched. | R-G6, CA-2 |

### Paging (C)

| # | Case | Requirements |
|---|---|---|
| AC-23 | One scripted user request crosses two pressure events; each batch shrinks the corresponding unreduced captured request. | R-D1, R-D21 |
| AC-24 | Call/result protocol is preserved: no orphan tool call, no orphan result, no deleted pair. | R-D6, R-D21 |
| AC-25 | User messages, assistant decisions, errors, incomplete groups, media and recent-floor content are never paged. | R-D5 |
| AC-26 | A late `peek` recovers an unpredictable early fact without rerunning the source command. | R-D21, AC-16 |
| AC-27 | Short sessions show zero churn: no projection, no descriptor, no receipt with `wouldReduce:true`. | R-D23 |
| AC-28 | No-progress overflow stops with a bounded actionable error and re-executes no tool. | R-D19, R-D20, R-G8 |
| AC-29 | A batch with non-positive net savings after overhead is not applied. | R-D9, R-G1 |
| AC-30 | Ranking is deterministic: two runs over identical inputs produce identical batches. | R-D7 |

### Folds and working memory (D)

| # | Case | Requirements |
|---|---|---|
| AC-31 | Nested fold → save → reopen → unfold restores canonical admitted messages exactly. | R-E1, R-E6 |
| AC-32 | Masked results are never fed to `projections_equal`; handles are never archive bodies. | R-E2, CA-5 |
| AC-33 | A checkpoint or rewind appended after a fold bars a new fold but does not destroy restoration of the existing one; the reverse direction is tested too. | R-E5 |
| AC-34 | Corrupt archive rejection and privacy refusal both hold under the new index. | R-E8, R-B18 |
| AC-35 | The acceptance story (§9.2) passes after multiple folds and a resume. | R-E16 |
| AC-36 | One source is retrieved without expanding its entire fold. | R-E17 |
| AC-37 | A misleading note, contradictory evidence, a correction, a revoked instruction and a rollback each behave per the precedence rule. | R-E11…R-E15, §10.4 |
| AC-38 | A binding constraint that cannot be protected causes the fold to be refused, never folded away. | R-E14 |
| AC-39 | The brief never appears as system authority and never presents an observed result as verification. | R-E13 |

### Durability and migration

| # | Case | Requirements |
|---|---|---|
| AC-40 | v3 sessions resume unchanged under the new policy; no `PI_FOLD_VERSION` leak into a v3 turn. | R-C3, CA-6 |
| AC-41 | Existing v4 folds open and unfold unchanged. | R-E3 |
| AC-42 | Disabling paging does not strand a saved session: it opens, shows its transcript, and still unfolds. | R-H9 |
| AC-43 | Baseline opens and unfolds a new v4 fixture with reader calls/results. Assert no new row kinds, private sidecar or version bump. | R-E7, R-E8 |
| AC-44 | No additional archive decodes for planner startup/attempts or full rescan per ordinary append; measure incremental cost separately from required baseline validation. | R-A5, R-D16 |

### Budget and quality (E) — statistical, pre-specified

| # | Case | Requirements |
|---|---|---|
| AC-45 | Opportunity rate meets or beats the declared floor on the tool-heavy corpus, reported separately from the text-heavy control. | §5.4, H-1 |
| AC-46 | Per-model qualification: preservation, use, missing-evidence recognition and verified completion, each within its declared margin. | §13.2, H-5…H-8 |
| AC-47 | No-trigger pairs are recorded as controls, not successes. | R-H3 |
| AC-48 | The tested mechanism is confirmed to have fired in every qualifying run. | §13.4 |

### Cross-surface regression cases (deterministic)

| # | Case | Requirements |
|---|---|---|
| AC-49 | Shadow on/off synthetic requests byte-match under a fixed clock and seeds. No reader exposure, mask writes, extra vault commits or sensitive metrics. | R-A1…R-A6 |
| AC-50 | A secret identified only by a would-be paged assignment is still blocked or masked elsewhere. Split-page credentials never appear in tool events, RPC, metrics or excerpts. | R-B10, R-C5…R-C8 |
| AC-51 | At threshold equality start selection; at target equality stop. Above target but within limit proceed. Empty batch over limit fails once. Include invalid and saturating budgets. | R-D14, R-G1…R-G3 |
| AC-52 | Append below trigger after a batch preserves earlier descriptors. Peek does not rewrite the prefix. Reader removal clears masks; narrow tool sets are not broadened. | R-B1…R-B3, R-D15 |
| AC-53 | Parallel results, duplicate IDs, interrupted/truncated turns and idempotent save retries preserve distinct locators or explicitly refuse. Old edit anchors still fail against changed files. | R-B4…R-B9, R-B14 |
| AC-54 | Pin pressure never silently evicts manual pins. Revoke after pin, exercise missing spill and fake paths, prohibit unbounded search. | R-B9, R-B13, R-D13 |
| AC-55 | Compare capture to generation-matched FTUI and RPC receipts; changing hook output invalidates the generation. Repeated inspection never triggers another batch. | R-C9…R-C13, R-D22, R-F2, R-F6 |
| AC-56 | Exercise off, shadow, paging and hybrid at the legacy RPC equality boundary and on resume; no new automatic durable fold while the live suffix is unsaved. | R-C3, R-D19, R-H8 |

### Multi-agent retrieval (B)

| # | Case | Requirements |
|---|---|---|
| AC-57 | Retry after a descendant, cancellation and conflicting parent. Assert identical leaf, entries and autosave queue on no-op or refusal. Mutate same-length content or call provenance under unchanged IDs; refuse stale access even after pin. | R-B4…R-B8, R-B22 |
| AC-58 | On JSONL and SQLite, delay or deny picker publication after source commit; reopen directly and recover. Failed source persistence cannot be rescued by a stale picker row. Compare save, lock, generation and sync counts to matched controls. | AC-14, R-B8, R-B20 |
| AC-59 | Cold reopen a long history with nested folds. Exercise cache eviction, early hit, misses, oversized evidence and repeated inspection. Assert bounded work, no retained bodies, no extra idle or resume scans, archive decodes or counts. Test page caps on both tables and minimal builds. | AC-44, R-B21…R-B23 |
| AC-60 | Run the paired fleet replay below. Check exact recovery, no cross-client disclosure and no extra shared writes. Missing measurements or exceeded budgets hold integration. | R-B20…R-B23, §14 |
| AC-61 | Interleave direct and delegated reads with identical text and repeated IDs; reject ambiguous matches and nested reader calls. Race nine direct peeks, retry and switch session mid-flight: at most eight admitted, no stale disclosure. | R-B16, R-B24 |

For AC-60 alternate matched optimized builds or modes (off vs retrieval
without masking) with **1 and 20 independent Pi processes**, private vs
shared sessions roots, distinct sessions, repeated call IDs and per-client
sentinels. Include short edits, long histories with and without provider
usage, nested v4 restart, first peek and idle state bursts. Match ordinary
tool-result saves in controls. Verify captured requests for unchanged arms,
saved paths, index rows and generations, and rejection of another client's
handle. Record build/features and separate first text from idle (p50/p95),
CPU, startup, peak RSS, summed physical footprint at matched turns, lock
wait, count calls and fold decodes. Compare with the **current** counter,
not Phase A timings. Retain §14's 5% startup and peak RSS limits; also hold
if paired median summed footprint grows by more than 5% at any matched
turn. Freeze wave counts and latency/CPU tolerances before measuring.

---

## 16. Implementation tickets

Rows are work units, not permission to land disconnected modules. Group
registry, consumer and safety dependencies in the same change when needed.
Each phase exit is a hard prerequisite in addition to the row dependencies.
In particular B-4 must not expose a usable reader before B-5…B-9 pass in
the same integration; C-5 needs all B and C-prereq exits. Run the full local
gate on product changes. Nothing here ships enabled by default.

### Phase A — baseline and shadow planner

| Ticket | Scope | Depends on | Exit |
|---|---|---|---|
| **A-1** | Request trace harness: capture every provider attempt with its saved history, across all four surfaces. Extend the `tests/fold_rpc.rs` captured-provider approach. | — | AC-20 baseline captured; trace reproducible |
| **A-2** | `ContextPressureRecord` (§5.2) + content-free emitter + deny-list test (R-A3) | A-1 | R-A3, R-A4 |
| **A-3** | Shadow decisions and opportunity report with independent text-heavy control | A-2 | §5.4, AC-45, AC-49, AC-51 |
| **A-4** | Incremental startup and per-step cost; compare startup/RSS to §14 budgets | A-2 | AC-44; hold on regression or missing measurement |

### Phase B — retrieval (needs A)

| Ticket | Scope | Depends on | Exit |
|---|---|---|---|
| **B-1** | `bd-rfn3v`: offline live identity → ordered append → accepted save → reopen; no reader or request changes | A-3, A-4 | R-B4…R-B8, AC-57 |
| **B-2** | `bd-38kmj`: offline experiment complete; **hold** on provenance and bounded long-path access (`bd-jtpnj`) | B-1 | R-B13, R-B21, AC-59 (index) |
| **B-3** | `src/observation_reader.rs`: five-op tool, schema, no-path rule, historical-evidence marking | B-2 | R-B12, R-B14, R-F3…R-F5 |
| **B-4** | Policy-gated native reader registry integration, inventory and selection tests | B-3 | O-3; AC-1, AC-52 |
| **B-5** | Authorization re-check, direct invocation, shared turn budgets, pin lifetime, invalidation on branch/rewind/tool-set change | B-3 | AC-4, AC-9, AC-13, AC-61 |
| **B-6** | Fault-inject both stores, terminal RPC cancellation and independent picker failure | B-1 | AC-14, AC-58 |
| **B-7** | Negative fixtures: guessed IDs, changed permissions, invalid pagination, injection in old output, missing spill files | B-3 | AC-5…AC-8, AC-12 |
| **B-8** | Prove integrity/privacy against existing session, secrets and tool policies; confirm spill directory is never used for resolution (CA-4) | B-5, B-6 | AC-10, R-B9 |
| **B-9** | Offline multi-process qualification with a harness-only reader before exposure | B-3, B-5…B-8 | AC-59, AC-60 |

**B exit:** exact admitted-text recovery across supported save/restart paths,
zero cross-branch disclosure, stale edits refused, no broken references on
interrupted writes, and the multi-agent resource contract met.

### Phase C-prereq — one decision per generation (can start after A)

| Ticket | Scope | Depends on | Exit |
|---|---|---|---|
| **C-0** | `ContextPolicyDecision` contract; distinguish operator, threshold and overflow at each surface | A-3, A-4 | R-C1, R-C2 |
| **C-1** | Unify RPC's duplicate fold branch with the agent's (CA-3); receipt-gated no-op | C-0 | AC-18 |
| **C-2** | Place the pressure check in `stream_assistant_attempt` at the R-C8 position | C-0 | AC-21, R-C5…R-C7 |
| **C-3** | Generation identity + receipt publication; read-only status for `/dump` and RPC state | C-2 | AC-17, R-C9…R-C12, R-F6 |
| **C-4** | Policy-off equivalence test across the corpus | C-1, C-3 | AC-20 |

**C-prereq exit:** one decision per unchanged generation, no duplicate RPC
reduction, no stale view after a history-changing retry. **The reader must
pass B before any body is hidden.**

### Phase C — paging (needs B and C-prereq)

| Ticket | Scope | Depends on | Exit |
|---|---|---|---|
| **C-5** | Eligibility allowlist, protection sets, never-page rules | B exit, C-4 | AC-25 |
| **C-6** | Deterministic ranking + batch admission with overhead accounting | C-5 | AC-29, AC-30 |
| **C-7** | Descriptor projection in-place; transcript untouched; screening order | C-6 | AC-10, R-D8, R-D11 |
| **C-8** | Trigger/landing/floor arithmetic + escalation-once + bounded failure | C-7 | AC-28 |
| **C-9** | Projection cache + reuse across retries; no per-request archive decode | C-7 | AC-19, AC-44 |
| **C-10** | Captured-request tests: two pressure events, protocol preservation, late peek | C-8, C-9 | AC-23, AC-24, AC-26 |
| **C-11** | Short-session churn test; pressure-only control arm | C-8 | AC-27 |

**C exit:** paging alone measured before memory is added (R-D24).

### Phase D — folds and working memory (needs C)

| Ticket | Scope | Depends on | Exit |
|---|---|---|---|
| **D-0** | Prove v4 compatibility without new rows and check restore semantics | C exit | AC-43 |
| **D-1** | Bounded brief + searchable event index, deterministic-metadata-first | D-0 | R-E9, R-E10 |
| **D-2** | Classification (constraints/corrections vs. claims/proposals/results/failures/tasks) + precedence rule | D-1 | AC-37, AC-39 |
| **D-3** | Protection of latest objective and binding constraints across folds; refuse-when-cannot-protect | D-2 | AC-38 |
| **D-4** | Fold-interaction tests: nested fold/save/reopen/unfold vs. canonical admitted messages; `projections_equal` isolation | D-1 | AC-31, AC-32 |
| **D-5** | Checkpoint/rewind asymmetry both directions; corrupt archive; privacy refusal | D-4 | AC-33, AC-34 |
| **D-6** | Branch-local working memory isolation | D-2 | AC-9 |
| **D-7** | Acceptance story end-to-end after multiple folds and resume | D-3, D-6 | AC-35, AC-36 |

**D exit:** the acceptance story passes; compare against paging-alone to
isolate whether working memory improves outcomes (R-E18).

### Phase E — tune, qualify, decide (after C; repeat after D)

| Ticket | Scope | Depends on | Exit |
|---|---|---|---|
| **E-1** | Paired benchmark harness adapted from `scripts/perf/headless_rpc_benchmark.py`, **without** the frame rejection (CA-8) | C-10 | R-H1…R-H3 |
| **E-2** | Freeze powered sample, margins, budgets and stopping rules under O-7 | E-1 | R-H5 |
| **E-3** | Per-model qualification across §13.3 under O-5 | E-2, E-5 | AC-45…AC-48 |
| **E-4** | Tune only on separate pilots. Any changed configuration restarts qualification on a fresh holdout. | E-1 | R-D17, R-D18 |
| **E-5** | Disable-without-stranding implementation and test | C-10 | AC-42 |
| **E-6** | Record per-model promote/hold decision with evidence | E-3, E-5 | §14; no default flip in this phase |

### Cross-cutting

| Ticket | Scope |
|---|---|
| **X-1** | `bd-wiw80` (memoize decoded fold archive payload) — track separately; paging must not silently depend on it being solved (CA-7) |
| **X-2** | Keep `bd-wbg2d` open while `bd-wiw80` is open; do not infer memoization or performance completion |
| **X-3** | Module reachability: `src/observation.rs` needs a real call site or an explicit `ALLOWLIST` reason |

---

## 17. Migration and rollback

No migration. Disabling the policy clears masks, pins and derived views.
Previously recorded calls remain ordinary history. Do not remove their
results, re-execute their actions or treat their quoted handles as authority.
With paging off, preserve canonical fold replay and explicit `/unfold`. If
the unpaged input no longer fits, report that fact and the available manual
reduction; never fall through to a lossy path over an active fold.

## 18. Review and next milestone

The design review closed the seven choices in §14. The [B-2 test](adaptive-context-benchmark.md#b-2-cold-lookup)
found the same pair on both stores but failed the R-B21 decision gate. The
trial token is an experiment, not a change to §6.2 or a durable format.
`bd-jtpnj` must resolve two independent issues before B-3: evidence that
a direct, complete, unmodified read was admitted, and continued authorized
access when the active path grows past the lookup budget. Neither a digest
nor a new field supplied by the model proves execution. Do not infer trust
for existing rows. Keep permitted text visible and preserve independent
fold restoration (`bd-wiw80`).

---

## 19. References

Repository:

- [Fork scope of record](README.md)
- [Adaptive context plan](adaptive-context-plan.md)
- [Paired RPC benchmark method](headless-rpc-benchmark.md)
- `AGENTS.md` — quality authority (`scripts/verify_local.sh`), module
  reachability invariant, irreversible-action rules
- `docs/sdk.md` — SDK surface, including per-session compaction overrides
  (Recipe 5c) and the `recursion_limit` note
- `docs/context-intelligence.md` — the existing advisory bundle planner;
  related but distinct, and explicitly not a context-reduction mechanism

External, research inputs only — **not acceptance evidence** (carried from the
plan):

- pi-vctx v0.4.0 and its benchmark limitations note
- pi-fold
- Folio (arXiv 2611.16627)
- The Complexity Trap (arXiv 2508.21433)
- Context Has a Price (arXiv 2611.22238)

---

*Specification only. The first checkpoint is an offline opportunity report.*