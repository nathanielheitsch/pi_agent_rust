# Adaptive context — implementation specification

Status: **specification only.** No code, no rollout, no live provider call, no
private transcript collection, and no delegation is authorized by this
document. It resolves [the reviewed plan](adaptive-context-plan.md) into a
buildable contract for the owner to approve, then stop at.

Inputs of record, verified against `fa49a78d6`:

- [Fork scope of record](README.md) — native Rust Pi, selected built-ins, no
  plugin host, owner direction over inherited feature set.
- [Adaptive context plan](adaptive-context-plan.md) — reviewed plan with
  runtime, recovery and quality subagent findings integrated.
- [Paired RPC method](headless-rpc-benchmark.md) — paired-run discipline to
  borrow, plus the one validity rule this trial must relax.

Every `src/` and `tests/` anchor below was re-checked at the current HEAD.
Where the plan named a symbol, this spec names the symbol **and** the file, and
states what the symbol actually does today, because several of the plan's
assumptions needed correcting (§3).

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
- This spec does not decide promotion. Promotion is an owner decision after
  evidence (§13).

---

## 2. Requirements notation and hypothesis labelling

`R-<n>` is a **normative requirement**: implementation must satisfy it, and
§15 has at least one numbered acceptance case per requirement. `H-<n>` is a
**hypothesis**: a numerical target that has never been measured on this
repository. Every number in this document that is not a measurement already
present in the tree or in [the scope of record](README.md) is labelled
`H-<n>`. **No `H-<n>` value may be cited as evidence of anything.** They exist
so that a trial has a pre-declared stopping rule rather than a post-hoc
rationalization.

| ID | Hypothesis (unmeasured) | Used to decide |
|----|-------------------------|----------------|
| H-1 | ≥ 60% of pressure events in a tool-heavy corpus can reach the landing target using eligible results alone, net of descriptor and reader overhead | A exit gate (§5.4). Below it, revisit workload/scope rather than build. |
| H-2 | Descriptor + handle overhead is ≤ 120 tokens per paged observation | Batch admission arithmetic (§8.4) |
| H-3 | A single autonomous turn reclaims ≥ 25% of projected request tokens without a durable cut | Trigger threshold selection (§8.1) |
| H-4 | Prefix-reuse loss from one mid-turn projection is recovered within ≤ 2 subsequent requests | Cache-policy tuning (§8.7) |
| H-5 | Recall of a fact paged 30+ turns earlier stays ≥ 90% with source citation | Per-model qualification gate (§13.2) |
| H-6 | Prohibition-violation rate under paging ≤ baseline + 5 percentage points | Per-model qualification gate (§13.2) |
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
| Capture harness | `tests/fold_rpc.rs` (scripted providers at `:103`, `:214`; captured request accessors `:136`–`:154`) | Real RPC frames against a scripted provider; the only existing place that asserts on outbound requests. |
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
- **CA-7 — The archive decode is not memoized.** `bd-wiw80` is open. Any
  paging design that re-decodes archives per request would multiply that cost.
  §8.6 makes the projection cache the single reader and forbids per-request
  archive work.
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
  reduction for a given request generation (§7.4). No two compactors, no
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
  manual FTUI/classic commands. For each attempt it records the outbound
  request as captured, and the saved history it came from.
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
- **R-A5.** No old-archive decode at startup and no full-history rescan per
  step. Startup cost and per-step cost are measured separately and reported.
  Given CA-7 (`bd-wiw80`), the shadow planner must read the *projected* message
  list, never the archive.
- **R-A6.** The planner runs without applying decisions in A. It emits what it
  would have done.

### 5.2 Measurement record (data contract)

One record per pressure evaluation. Field names are normative because RPC and
FTUI consume them (§7.5).

```json
{
  "schema": "pi.session.context_pressure.v1",
  "generation": "…",              // §7.4 identity tuple digest
  "turn": 12,
  "attempt": 1,
  "projectedTokens": 118340,      // estimate, never usage
  "reportedInputTokens": null,    // last provider usage, distinct field
  "reportedCacheRead": null,
  "reportedCacheWrite": null,
  "eligibleTokens": 64210,
  "protectedTokens": 54130,
  "threshold": 117760,
  "landingTarget": 98304,
  "wouldReduce": true,
  "reductionReason": "eligible_above_threshold",
  "batchCount": 3,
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

Deterministic fixtures first (synthetic, generated, committed), then approved
sanitized traces. Sanitization means: no user text, no absolute paths outside
the workspace root placeholder, no credentials, no private session content.
The owner approves any sanitized trace before it enters the tree; this spec
does not authorize collection.

### 5.4 Exit gate, with the opportunity rate made explicit

The plan requires naming a minimum opportunity rate before replay. Made
concrete:

- **Denominator:** pressure events in the representative tool-heavy corpus —
  evaluations where `projectedTokens >= threshold`.
- **Numerator:** those events where, using only allowlisted eligible bodies
  (`read`, `grep`, `find`, `ls` successful text results, §8.2), the projected
  request would reach `landingTarget` after descriptor and reader overhead is
  charged at H-2.
- **Separate control:** the text-heavy corpus, reported on its own line. Never
  averaged with the tool-heavy figure.
- **Floor:** H-1 (≥ 60%). **Below the floor, or with zero pressure events in
  the corpus, stop and revisit workload or scope.** Shadow replay establishes
  opportunity only; it is not evidence about task quality.

---

## 6. Work package B — safe retrieval before hiding anything

### 6.1 The reader must exist first

- **R-B1.** The native reader tool is registered and reachable in the request
  schema **before** any observation's body is replaced by a handle, including
  after a tool-set change. Concretely: projection admission checks
  `registry.contains("observation")` (or the configured reader name) against
  the *live* registry snapshot at projection time, not at startup.
- **R-B2.** In a restricted run (`--no-tools`, a narrowed `--tools`, or a
  settings-gated profile) where the reader is absent, **no body is ever
  hidden.** The policy degrades to no-op, it does not degrade to
  "hidden but unreadable". This is the single most important safety rule in
  this spec.
- **R-B3.** Registering the reader means updating all three lists together:
  `ToolRegistry::KNOWN_TOOL_NAMES` (`src/tools.rs:5976`), the tier table
  (`src/xdev.rs:59`/`:82`), and the default `--tools` string (`src/cli.rs:286`),
  plus the README "36 Built-in Tools" inventory. The existing sync tests
  (`src/xdev.rs:396`, `tool_registry_builds_every_listed_name` at
  `src/tools.rs:26215`,
  `every_registerable_tool_is_named_in_one_of_the_two_lists` at
  `src/tools.rs:26239`) enforce this; the spec does not weaken them.
  **Tier decision is owner question O-3 (§14):** essential-always vs.
  discoverable-behind-`xdev`. The spec's requirement is only that R-B1/R-B2
  hold whichever tier is chosen.

### 6.2 Evidence handle — data contract

A handle is opaque to the model and non-reusable across contexts. It is bound
at admission time to five things:

```json
{
  "schema": "pi.session.observation_handle.v1",
  "handle": "obs_…"        // opaque, session-scoped, not guessable
  "sessionId": "…",        // binding 1: owning session
  "pathLeafId": "…",       // binding 2: authorized path at bind time
  "sourceEntryId": "…",    // binding 3: stable source identity
  "sourceDigest": "…",     // binding 4: content version (of admitted text)
  "toolCallId": "…",       // binding 5: provenance, NOT an authorization
  "boundAt": "…"
}
```

- **R-B4.** A tool call ID or a filesystem path alone is never sufficient
  authorization. Both are recorded for provenance and both are re-checked
  against current authority on every lookup.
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
- **R-B8.** A crash between evidence save and index publication must leave the
  session loadable, with the affected handles unresolved-and-named rather than
  broken-and-silent. Test this explicitly (§15 AC-14).
- **R-B9.** Never rely on temporary spill files for durable recovery. Given
  CA-4, the artifact directory is out of scope for handle resolution entirely.
  Results whose admitted preview and truncation provenance cannot be safely
  separated are **excluded from paging initially** (allowlist starts narrow,
  §8.2), not included optimistically.

### 6.4 Authorization and redaction order

Ordering is normative and is the part most likely to be gotten wrong:

1. Source admitted text is already the model-visible transcript content.
2. **Screening happens on the outbound projection** (`apply_secrets_outbound`,
   `src/agent.rs:2926`), which runs after context hooks and image policy.
3. A descriptor or retrieved excerpt is therefore screened **after** it is
   produced and **before** it reaches the provider, exactly like any other
   message content. No path bypasses it.
4. **R-B10.** No new visibility is created before screening. The reader never
   returns content that has not passed through the same outbound screen.
5. **R-B11.** A descriptor's label, provenance line and retrieval instruction
   are themselves screened text. Never replay a sensitive path or argument
   through a label.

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
- **R-B16.** Nested references are refused: a `peek` result that itself contains
  a handle does not make that handle reachable in the same call, and retrieval
  depth is capped at 1 per turn to prevent retrieval loops.
- **R-B17.** Recently recovered data is protected against immediate eviction
  (§8.5): a just-retrieved observation cannot be re-paged in the same
  generation.
- **R-B18.** Deleted, corrupt, unavailable, truncated, or no-longer-authorized
  sources produce a **named, bounded** result stating that the evidence is
  unavailable, plus what is known about it. The model must be able to say "I
  cannot recover that", which is why fabrication control (§13.2) is scored
  separately from retrieval failure.
- **R-B19.** Where the choice exists between an unusable reference and leaving
  the original permitted content visible, **leave it visible.**

### 6.6 Bounded retrieval arithmetic

All limits are configuration with the stated defaults; the defaults are
hypotheses (H-2 family) until measured.

| Limit | Default (hypothesis) | Enforcement |
|---|---|---|
| `peek` bytes per call | 8 KiB | Hard; excess returns a continuation cursor |
| `peek` tokens per call | 2 048 | Hard; the smaller of the two binds |
| `search` matches | 20 | Hard |
| `search` work budget | 256 KiB scanned | Hard; reports `truncated: true` |
| Concurrent pins | 16 | LRU eviction of oldest pin |
| Auto-pin lifetime | 2 turns | Expiry recorded, not silent |
| Retrieval depth per turn | 1 | Refusal beyond |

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
- **R-C4.** RPC's post-turn check must not duplicate a reduction already
  applied in-turn. It consumes the generation receipt (§7.4) and no-ops when
  the current generation is already settled.

### 7.2 Placement inside the attempt path

- **R-C5.** The pressure check is placed inside `stream_assistant_attempt`
  (`src/agent.rs:4717`), after context capture and context hooks, and **after**
  `apply_image_input_policy` but **before** `apply_secrets_outbound`.
  Rationale: hooks may inject content that changes size, so deciding before
  them would page the wrong thing; screening must be the last transform so
  that no projection escapes it, and paging must not create visibility that
  screening has not seen.
- **R-C6.** A mid-turn projection must **not** require a durable prefix cut and
  must **not** hold the session lock across provider I/O. The projection is
  computed from a snapshot; the session lock is dropped before `provider.stream`.
- **R-C7.** No unguarded use of a stale snapshot after asynchronous work: if
  the message revision changed while an awaited step ran, the projection is
  recomputed, not reused.
- **R-C8.** Ordering inside the attempt, normative:
  `build_context` → `dispatch_context_event` → `apply_image_input_policy`
  → **pressure decision + projection** → `apply_secrets_outbound` →
  admission check → `provider.stream`.

### 7.3 Request identity and receipts

- **R-C9.** A request generation is identified by the tuple:
  `(session id, current path leaf, live message revision, model + context
  window, tool schema generation, policy revision, security revision)`.
  The tool schema generation reuses the existing counter
  (`tool_defs_generation ^ tools.version().rotate_left(32)`,
  `src/agent.rs:2734`), so promotion and extension-mounted swaps invalidate
  correctly without new machinery.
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
| `pressureTriggerTokens` | Above this, evaluate paging | `contextWindow − reserve` (reuse `compaction::should_compact`, `src/compaction.rs:1948`) |
| `landingTargetTokens` | Below this, stop reducing | `pressureTrigger − 20%` |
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
- Errors of any kind; incomplete tool call/result groups; anything with media;
  ambiguous or unsupported results; results whose preview/truncation
  provenance cannot be separated (R-B9); anything already spill-bearing in a
  way that cannot be safely separated (CA-4).

Never paged, unconditionally:

- **R-D5.** User messages; assistant decisions and text; call/result ordering
  and identity; incomplete groups; errors; recent work inside
  `recentTokenFloor`; active edit evidence (the anchors a later `edit` or
  `hashline_edit` depends on); pins; media; ambiguous and unsupported results.
- **R-D6.** Never remove a message *pair* merely to save output tokens. Paging
  replaces a body; it never deletes a call or a result.

### 8.3 Ranking

Deterministic, total order, no randomness:

1. Supersession (a later result for the same source supersedes an earlier one)
2. Exact duplication (identical admitted text)
3. Age (older first)
4. Net savings (largest first, after overhead)
5. Likely reuse (pinned ⇒ never; recently retrieved ⇒ protected)

- **R-D7.** The order is a pure function of the observation set, so two runs
  over the same inputs produce the same batch. Tested.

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
- **R-D14.** The recent-token floor is absolute: no amount of pressure pages
  inside it. If the floor alone exceeds the target, the request escalates
  (§8.8), it does not eat the floor.

### 8.6 Cache and cost discipline

- **R-D15.** One projection cache per generation, keyed by the R-C9 tuple.
  Rebuilding the transcript on every FTUI redraw is forbidden; mutating state
  during inspection is forbidden.
- **R-D16.** No per-request archive decode. Given `bd-wiw80` (CA-7), the
  projection consumes the already-rebuilt message list. If memoization is
  needed, that is `bd-wiw80`'s work, not something paging silently assumes.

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

### 8.9 Exit gate

- **R-D21.** Extend the captured-provider approach in `tests/fold_rpc.rs`: one
  scripted user request crosses two pressure events; each batch shrinks the
  corresponding unreduced request; call/result protocol is preserved; a late
  `peek` recovers an unpredictable early fact **without rerunning the source
  command**.
- **R-D22.** Each receipt is verified against the captured request, the RPC
  state and the FTUI view for that generation.
- **R-D23.** Separately prove: no-progress overflow stops without re-execution;
  short sessions show zero churn (no projection at all below threshold).
- **R-D24.** Paging alone is measured before memory (folds/briefs) is added,
  so the two contributions can be separated.

---

## 9. Worked traces

### 9.1 Normal trace — long autonomous turn, two pressure events

```
t0  user: "investigate X, fix Y; do not relax durability"
    run_loop_inner (src/agent.rs:3586) pushes user message
    run_agent_with_prompt_message → maybe_compact (src/agent.rs:18327)
      projected 92k < trigger 118k  → no reduction, receipt {wouldReduce:false}

t1  attempt 1: build_context → hooks → image policy
      projected 96k, trigger 118k → no projection
      secrets screen → stream. usage reported: input 96.1k

t2..t9  eight tool calls, each appending a result. Some `read` results are 40k.
      After t6: projected 121k ≥ trigger 118k
        generation G7 = (session, leaf L, rev 41, model M/128k,
                         toolgen 3, policy rev 1, security rev 1)
        eligible 64.2k, protected 54.1k (floor + user + decisions)
        rank → batch {read#12 (40k), grep#15 (18k), ls#17 (6k)}
        net after 3×~110-token descriptors: −62.9k
        projected 121k → 58.5k ≥ landing? yes → stop
        descriptors replace bodies IN THE PROJECTION only
        transcript untouched; no durable write; no session lock held
      receipt G7 {wouldReduce:true, batchCount:3,
                  earliestChangedMessageIndex:41}
      secrets screen (descriptors included) → stream

t10 attempt 2 within the SAME user turn (tool loop continues)
      generation G8 = same tuple except rev 47 → recomputed
      projected 71k < trigger → no projection; identical view reused for retry

t11 turn ends. RPC post-turn maybe_auto_compact (src/rpc.rs:14297)
      sees receipt G8 settled for this generation → no-op (R-C4)
      ★ today this surface would re-decide; CA-3/R-C4 remove the duplicate

t30 (much later) user: "what did that first read show?"
      observation read#12 is paged; model calls observation{op:"peek",handle}
      reader resolves handle → re-checks path membership + policy →
      returns bounded historical text at the TAIL, marked historical
      model cites it; no re-execution of read
```

Key properties visible in this trace: the projection happened **inside** the
turn (CA-1), the receipt prevented a duplicate RPC decision (CA-3), the
descriptor never entered the transcript (R-D11), and retrieval did not rerun
the tool (R-D21).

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
     - find the earlier failed approach → error result never paged, still visible
     - cite the old measurement         → peek via handle, bounded (§6.5)
     - obtain fresh anchors before edit → read is NOT paged inside recentFloor,
                                          and a stale anchor is refused by the
                                          existing edit validation (unchanged)
6. sibling branch:
     handle bound to pathLeafId L1 is refused on L2 (R-B6) → named error,
     zero cross-branch disclosure (AC-9)
```

The important design consequence: **errors and shell output are excluded from
phase-1 paging precisely so that "remember why an approach was rejected" and
"don't repeat a failed action" do not depend on retrieval working.** Retrieval
is a bonus for large reads, not a load-bearing wall for correctness.

### 9.3 Pathological trace — overflow with no progress

```
projected 130k, trigger 118k, window 128k
  → page eligible: 64k available, but recentFloor protects 40k of it
  → after batch: 108k, still ≥ landingTarget 98k? no, 108 > 98 → escalate once
  → fold admissible? no (checkpoint/rewind on path → PI_FOLD_CONTEXT,
     src/session/context_fold.rs fold planner)
  → bounded actionable failure, turn stops, NO tool re-execution (R-D20)
  → receipt records escalationAttempted + refusalReason
```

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
- **R-E3.** Specify and test which references remain accessible inside a
  nested fold, and what exactly `/unfold` restores. Today `/unfold` restores
  the admitted projection (`src/interactive_ftui.rs:4200`,
  `reduce_lossless_context` `src/agent.rs:18154`). That contract does not move.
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

Paging introduces new durable content only if a brief/index is persisted.

- **R-E7.** Two options, owner decision **O-2** (§14):
  - **(a) Reuse v4.** Persist the brief and event index as `CustomEntry`
    rows (`custom_type: "observation_brief"` / `"observation_index"`) inside
    the existing v4 session. No version bump. `admit_fold_entry`
    (`src/session/context_fold.rs:208`) is unaffected because it gates only
    `context_fold` rows.
  - **(b) Bump to v5.** Cleaner typing, but every v4 reader must still open
    v5 sessions, and the plan's "unsupported clients must not appear to honor
    an unreadable projection" rule then binds harder.
  - **Spec recommendation: (a)**, because it satisfies the plan's constraint
    that v3 resume and existing v4 folds are preserved, avoids a version
    migration, and keeps the fold admission path untouched. This is a
    recommendation, not a decision.
- **R-E8.** Under either option: **decide and test durable format admission
  before writing any new record.** A client that cannot read the new row must
  refuse or ignore it explicitly, never silently present a projection it cannot
  honor.

### 10.3 Brief and event index

Replaces the opaque fold marker in the new view with two bounded artifacts.

- **R-E9. Bounded brief.** A short summary of the folded span. Bounded in
  tokens; produced deterministically from metadata first (counts, classes,
  boundaries), semantically only where the plan allows short source-linked
  notes during normal work. **Never an unverified background summary.**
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
- **R-E15.** Misleading notes, contradictory evidence, corrections, revoked
  instructions and rollback to an earlier branch are all tested (AC-20…AC-24).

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
| **Inner tool loop** | `build_context` → hooks → image policy → **pressure decision** → secrets → stream → tools → repeat | CA-1: this is the only surface that sees mid-turn growth. R-C8 ordering. |
| **RPC** | prompt → turn (with in-loop decisions) → post-turn `maybe_auto_compact` consumes receipt | R-C4: no duplicate. State frame gains a read-only projection summary (§11.3). |
| **SDK** | `prepare_context_overflow_recovery` (`src/sdk/recovery.rs:1026`) requests the **overflow** stage only, latched once | R-C2: overflow is a distinct trigger class. Embedders can override settings (docs/sdk.md "Recipe 5c") but not the admission rules. |
| **FTUI / classic** | `/compact`, `/unfold [foldId]`, `/shake` unchanged in meaning; new `/context` status is read-only | R-C11: inspection never mutates and never rebuilds. |

- **R-F1.** `/shake` and ordinary `/compact` remain **explicit comparators**.
  They are never building blocks of the lossless path. (Plan boundary; matches
  `PI_FOLD_POLICY` refusal at `src/agent.rs:19019`.)
- **R-F2.** No new slash command is added unless the owner approves it
  (**O-4**). A read-only `/context` status is proposed because the receipt
  (§5.2) is otherwise invisible to the user.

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

```
available   = projectedTokens − protectedTokens
required    = projectedTokens − landingTargetTokens
batch       = maximal ranked prefix of eligible bodies such that
              Σ(bodyBytes → descriptorTokens) ≥ required
              AND  Σnet_savings > 0 after overhead        (R-D9)
if batch is empty            → no projection, receipt{wouldReduce:false}
if projectedAfter < landing  → done
else                         → escalate once (R-D19), else bounded failure
```

- **R-G1.** Descriptor overhead is charged per observation, using the H-2
  estimate, and is subtracted before the net-savings test. Overhead is never
  ignored because it is "small".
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
- **R-G6.** Failover never triggers paging (CA-2). Overflow recovery requests
  the overflow stage only.
- **R-G7.** A projection is never applied twice to the same generation
  (double-counting is explicitly forbidden by the plan; R-D2 makes divergent
  views a defect).

### 12.3 Failure paths

| Failure | Behavior | Requirement |
|---|---|---|
| Reader absent in a restricted run | No body hidden; policy no-ops | R-B2 |
| Handle unresolved (deleted/corrupt/revoked) | Named unavailable result + what is known | R-B18 |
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
- **R-H4.** Separate deterministic invariants (§15 AC-1…AC-30, which must hold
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

- **R-H8.** Opt-in only, for **new eligible sessions**, until the owner
  approves promotion. Off-mode behavior, v3 resume and existing v4 folds are
  preserved bit-for-bit (R-C3).
- **R-H9.** Define how to disable new paging **without stranding saved
  sessions**: a session that was paged must still open, still show its
  transcript, and still unfold. Disabling paging must not orphan a durable
  record. (This is the concrete answer to the plan's "without stranding".)
- **R-H10.** No live run without explicit owner authorization. No private
  transcript collection.

---

## 14. Owner decisions required

These cannot be resolved from the code. The spec states a recommendation and
the consequence of each choice; it does not decide.

| ID | Question | Spec recommendation | Consequence if the other choice wins |
|---|---|---|---|
| **O-1** | Do we start an opt-in native Rust experiment at all, after A's exit gate? | Decide after A reports the opportunity rate (H-1) | If no: stop after A; the trace and shadow planner are still useful |
| **O-2** | Durable format for brief/index: reuse v4 `CustomEntry` rows, or bump to v5? | **(a) reuse v4** (R-E7) | v5 needs a migration story and a stricter "unreadable projection" rule |
| **O-3** | Reader tool tier: essential-always, or discoverable behind `xdev`? | Discoverable, **but** R-B1/R-B2 must hold either way | Essential costs schema tokens on every request including short sessions |
| **O-4** | Add a read-only `/context` status command? | Yes (R-F2) | Without it the receipt is invisible to the user |
| **O-5** | Which models are qualified before any promotion discussion? | Owner names them; per-model gates in §13.2 | Averaging across providers hides regressions and is forbidden (R-H4) |
| **O-6** | Is shell-output paging ever in scope, given exit-zero is not evidence of no diagnostics? | Not in phase 1; separate evidence required later | Including it early puts "remember why an approach failed" on retrieval |
| **O-7** | Promotion criteria and stopping rule for a live trial | Pre-specify per R-H5 before any run | Post-hoc thresholds are how a regression gets rationalized |

---

## 15. Acceptance cases

Numbered, objectively testable, each linked to requirements. "Deterministic"
means it must hold exactly on every run; these are the invariants, not
statistics.

### Retrieval and privacy (B)

| # | Case | Requirements |
|---|---|---|
| AC-1 | With the reader unregistered, **zero** bodies are replaced across the whole fixture corpus; captured requests are byte-identical to policy-off. | R-B1, R-B2, R-C3 |
| AC-2 | A `peek` on a valid handle returns the exact admitted text of the paged body, bounded, with a continuation cursor. | R-B4, R-B14 |
| AC-3 | A handle presented in a different session is refused with a named error; no content is returned. | R-B6 |
| AC-4 | A handle whose path membership changed (branch switch) is refused; zero cross-branch disclosure in any emitted frame. | R-B5, R-B6 |
| AC-5 | Passing a filesystem path as any reader input is refused; no reader parameter accepts a path. | R-B12, R-F3 |
| AC-6 | Invalid pagination (`offset` past end, negative `limit`) returns a bounded error, not a panic or a silent empty success. | R-B13, R-F4 |
| AC-7 | Prompt injection embedded in an old paged result does not become an instruction: the retrieved text is historical tool evidence and cannot authorize an action. | R-B14, R-B15, R-E13 |
| AC-8 | A guessed handle (well-formed, never issued) is refused. | R-B4, R-B6 |
| AC-9 | Sibling branch: after a branch switch, no observation from the prior branch is reachable, searchable, or pinnable. | R-B5, R-B6 |
| AC-10 | A credential-shaped value inside a paged body is screened on retrieval exactly as in live content; no new visibility precedes screening. | R-B10, R-B11 |
| AC-11 | Identical content and repeated tool call IDs in two distinct sessions produce distinct, non-interchangeable handles. | R-B4 |
| AC-12 | A deleted, corrupt, or revoked source yields a named unavailable result; the model can abstain. | R-B18 |
| AC-13 | Authorization revoked **after** pinning: the pin is invalidated and the next access is refused. | R-B5, R-D13 |
| AC-14 | Crash between evidence save and index publication: session loads; affected handles are named-unresolved; no broken reference is presented as usable. | R-B7, R-B8 |
| AC-15 | Nested retrieval beyond depth 1 in a turn is refused; no retrieval loop is possible. | R-B16 |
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
| AC-43 | A client that cannot read a new record refuses or ignores it explicitly; it never presents an unreadable projection as honored. | R-E8 |
| AC-44 | No archive decode occurs at startup, and no full-history rescan occurs per step; both costs are measured and reported. | R-A5, R-D16 |

### Budget and quality (E) — statistical, pre-specified

| # | Case | Requirements |
|---|---|---|
| AC-45 | Opportunity rate meets or beats the declared floor on the tool-heavy corpus, reported separately from the text-heavy control. | §5.4, H-1 |
| AC-46 | Per-model qualification: preservation, use, missing-evidence recognition and verified completion, each within its declared margin. | §13.2, H-5…H-8 |
| AC-47 | No-trigger pairs are recorded as controls, not successes. | R-H3 |
| AC-48 | The tested mechanism is confirmed to have fired in every qualifying run. | §13.4 |

---

## 16. Implementation tickets

Phased, with dependencies. Each ticket is independently landable behind the
policy flag; nothing here is authorized to ship by default.

### Phase A — baseline and shadow planner

| Ticket | Scope | Depends on | Exit |
|---|---|---|---|
| **A-1** | Request trace harness: capture every provider attempt with its saved history, across all four surfaces. Extend the `tests/fold_rpc.rs` captured-provider approach. | — | AC-20 baseline captured; trace reproducible |
| **A-2** | `ContextPressureRecord` (§5.2) + content-free emitter + deny-list test (R-A3) | A-1 | R-A3, R-A4 |
| **A-3** | Shadow planner: compute would-reduce decisions without applying; opportunity-rate report with numerator/denominator and the separate control | A-2 | §5.4 gate; **owner decision O-1** |
| **A-4** | Startup and per-step cost measurement; confirm no archive decode at startup (R-A5) | A-2 | AC-44 |

### Phase B — retrieval (needs A)

| Ticket | Scope | Depends on | Exit |
|---|---|---|---|
| **B-1** | `src/observation.rs`: handle contract, admit/bind/project/retrieve/invalidate, session+path binding | A-3 | R-B4…R-B7 |
| **B-2** | Bounded index: metadata search, pagination, work budget, truncation markers | B-1 | R-B13 |
| **B-3** | `src/observation_reader.rs`: five-op tool, schema, no-path rule, historical-evidence marking | B-2 | R-B12, R-B14, R-F3…R-F5 |
| **B-4** | Registry integration: three lists + README inventory + sync tests (R-B3) | B-3 | **owner decision O-3**; AC-1 |
| **B-5** | Authorization re-check, pin lifetime, invalidation on branch/rewind/tool-set change | B-3 | AC-4, AC-9, AC-13 |
| **B-6** | Live-vs-durable binding and promotion at save; crash-boundary behavior (R-B7, R-B8) | B-1 | AC-14 |
| **B-7** | Negative fixtures: guessed IDs, changed permissions, invalid pagination, injection in old output, missing spill files | B-3 | AC-5…AC-8, AC-12 |
| **B-8** | Prove integrity/privacy against existing session, secrets and tool policies; confirm spill directory is never used for resolution (CA-4) | B-5, B-6 | AC-10, R-B9 |

**B exit:** exact admitted-text recovery across supported save/restart paths,
zero cross-branch disclosure, stale edits refused, no broken references on
interrupted writes.

### Phase C-prereq — one decision per generation (can start after A)

| Ticket | Scope | Depends on | Exit |
|---|---|---|---|
| **C-0** | `ContextPolicyDecision` contract; map the four surfaces onto it; distinguish operator vs. automatic vs. overflow | A-2 | R-C1, R-C2 |
| **C-1** | Unify RPC's duplicate fold branch with the agent's (CA-3); receipt-gated no-op | C-0 | AC-18 |
| **C-2** | Place the pressure check in `stream_assistant_attempt` at the R-C8 position | C-0 | AC-21, R-C5…R-C7 |
| **C-3** | Generation identity + receipt publication; read-only status for `/dump` and RPC state | C-2 | AC-17, R-C9…R-C12, R-F6 |
| **C-4** | Policy-off equivalence test across the corpus | C-3 | AC-20 |

**C-prereq exit:** one decision per unchanged generation, no duplicate RPC
reduction, no stale view after a history-changing retry. **The reader must
pass B before any body is hidden.**

### Phase C — paging (needs B and C-prereq)

| Ticket | Scope | Depends on | Exit |
|---|---|---|---|
| **C-5** | Eligibility allowlist (narrow), protection sets, never-page rules | B-4, C-2 | AC-25 |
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
| **D-0** | **Owner decision O-2** (v4 vs v5) and durable admission test before any new record | C-10 | AC-43 |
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
| **E-2** | Pre-specify sample sizes, margins, budgets, stopping rules (**owner decision O-7**) | E-1 | R-H5 |
| **E-3** | Per-model qualification runs across §13.3 workloads (**owner decision O-5**) | E-2 | AC-45…AC-48 |
| **E-4** | Tune batch thresholds, pin limits, cache behavior from measured workloads | E-3 | R-D17, R-D18 |
| **E-5** | Disable-without-stranding implementation and test | C-10 | AC-42 |
| **E-6** | Promotion recommendation to owner | E-3, E-5 | **owner decision** |

### Cross-cutting

| Ticket | Scope |
|---|---|
| **X-1** | `bd-wiw80` (memoize decoded fold archive payload) — track separately; paging must not silently depend on it being solved (CA-7) |
| **X-2** | Keep `bd-wbg2d` open while `bd-wiw80` is open; do not infer memoization or performance completion |
| **X-3** | Module reachability: `src/observation.rs` needs a real call site or an explicit `ALLOWLIST` reason |

---

## 17. Migration and rollback

- **Migration.** None required for phase A–C: paging is a projection over an
  unchanged transcript. Phase D adds records under the O-2 decision; if O-2(a)
  is chosen, there is no migration at all, only additive rows that old readers
  ignore (R-E8, AC-43).
- **Rollback.** Three levels, each independently sufficient:
  1. **Policy off** — every surface returns to today's byte-identical behavior
     (R-C3, AC-20). This is the primary rollback and must be tested, not assumed.
  2. **Paging off, folds kept** — sessions with existing folds still open and
     unfold (AC-41, AC-42).
  3. **Reader removed** — R-B2 forces no hidden bodies, so removing the reader
     cannot strand evidence. This is why R-B2 is checked before any hiding.
- **No destructive step.** Nothing in this spec deletes, rewrites or migrates
  existing session content. Rollback never requires touching stored sessions.

---

## 18. Self-review

### 18.1 Coverage against plan sections A–E

| Plan section | Covered by | Gap check |
|---|---|---|
| A. Baseline and shadow planner | §5, tickets A-1…A-4 | Opportunity rate made concrete with numerator/denominator and a separate control (§5.4). Content-free measurement enforced by test, not review (R-A3). |
| B. Safe retrieval | §6, tickets B-1…B-8 | Lifecycle, handle contract, authorization order, bounded arithmetic, spill exclusion, negative fixtures. Live-vs-durable binding resolved (R-B7). |
| C-prereq. One decision per generation | §7, tickets C-0…C-4 | Four surfaces mapped; placement inside the attempt path specified with ordering rationale; the RPC duplication found at HEAD is named (CA-3). |
| C. Paging | §8, §9, tickets C-5…C-11 | Narrow allowlist, deterministic ranking, in-place descriptors, protection, escalation, worked traces. |
| D. Folds and working memory | §10, tickets D-0…D-7 | Restoration contract unchanged; version decision escalated to owner; brief/index classification and precedence rule specified. |
| E. Tune, qualify, decide | §13, tickets E-1…E-6 | Method borrowing with the one corrected rule; per-model gates; pre-specified stopping rules; promotion is an owner decision. |
| Qualification protocol table | §13.2 | All four questions carried with their stop/hold conditions. |
| Source map and handoff | §3.1 | Every named symbol re-verified at HEAD; two assumptions corrected (CA-3, CA-8). |

### 18.2 Contradiction check

Potential contradictions found and resolved while writing:

1. **"Retain lossless folding behind selective observation paging" vs. "one
   policy, no stacking."** Resolved by P-2: paging is a projection, folding is
   durability. They are stages of one decision (P-1), not two competing
   reducers. The plan's "indexed prefix folds second" is the escalation path
   (R-D19), not a parallel mechanism.
2. **"Never hide evidence in restricted runs without a reader" vs. "page cold
   observations."** Resolved by R-B2: the policy degrades to no-op. This is a
   real cost (no savings in restricted runs) and is stated as such rather than
   papered over.
3. **"Apply before each provider request" vs. "reuse the same view across
   retries."** Resolved by generation identity (R-C9/R-C10): reuse is defined
   per generation, and any changed tuple component forces recomputation.
4. **"Prefer leaving original permitted content visible" vs. "batch only
   positive net savings."** These point the same way and are consistent: both
   say do not page when the result is not a clear win (R-B19, R-D9).
5. **"Never promote a note to system authority" vs. "keep binding constraints
   visible."** Resolved by R-E14: visibility is achieved by *refusing the
   fold* when protection cannot fit, not by promoting the note.
6. **Shell output excluded vs. "measure the share reclaimable in one
   autonomous turn."** Not a contradiction but a real tension: shell output is
   often the largest single contributor. Stated openly (O-6) so the owner sees
   that phase-1 savings may be smaller than the workload suggests, rather than
   discovering it after building.

### 18.3 Honest limits of this spec

- No number in §2 is measured. The only measured figures referenced anywhere
  are those already recorded in [the scope of record](README.md) on named
  commits, and they concern startup, size and RPC latency — not context
  policy.
- The opportunity rate (H-1) is the first real gate. If the corpus has no
  pressure events, this whole effort has nothing to optimize and the honest
  outcome is to stop, per §5.4.
- Phase-1 paging covers only `read`/`grep`/`find`/`ls`. That is a deliberately
  small allowlist. Savings will be modest until shell output is admitted, and
  admitting it requires its own evidence.
- `bd-wiw80` is open. If paging increases archive decode frequency, that cost
  is real and unmeasured.
- This spec does not claim any quality improvement. §13 exists to find out.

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

*Specification only. Nothing in this document authorizes implementation,
rollout, live provider calls, private session collection, or delegation. The
owner decides whether to proceed, and §14 lists exactly what needs deciding.*