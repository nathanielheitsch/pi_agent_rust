# IMPLEMENTATION PLAN — current native milestone, then historical notes

> **Scope reset (2026-11-28; updated 2026-12-17).** The owner's direction of record is in
> `docs/fork/README.md`: a compiled Rust Pi that is measurably faster and lighter than
> the owner's TypeScript setup on equivalent daily workflows, with selected behaviors
> implemented natively and no generic third-party Pi plugin host in the executable.
> Independent library/SDK extension hosts are outside that executable milestone.
> The port-all-15 material below is historical reconnaissance, not a work order.
> Every completion claim requires its named source and evidence; a build is not a speedup.

## Performance maintenance and future priorities

**Decision: end the Pi-Bolt optimization push.** Keep the benchmarks for
regression checks. The next work is repository cleanup and rebranding, not
another round of profiling. Inventory removal candidates and check their
consumers before proposing deletions. Preserve the benchmarks, their fixtures
and the evidence needed to reproduce them.

### Why stop here?

In the [offline daily replay](long-session-performance.md#saved-workflow-refresh--bd-dc2o0),
Rust reached an editable prompt in 59 ms versus 295 ms for TypeScript Pi
1.8.0 and used 41 versus 147 MiB at idle. Rust still took longer to signal
idle over direct RPC. That acknowledgment is distinct from a visible reply.

The [resumed-turn measurements](long-session-performance.md#resumed-rpc-history-checks-and-request-preparation--bd-i0156)
showed 49 ms to idle with 2,000 extra messages. The 20,000-message case
used a simulated two-million-token window to avoid compaction. Treat it as
a stress test, not a typical conversation. Neither replay measures live
model latency.

### When to revisit performance

| Deferred work | Evidence that would justify another look |
| --- | --- |
| RPC history retrieval (`bd-ch0cj`) | A client frequently fetches full histories and users wait for them. Separate Rust work from transport and client decoding before changing code. |
| Session opening | Resuming a representative saved session noticeably delays the first usable prompt or visible history. |
| Memory use | Normal concurrent workloads cause sustained memory pressure. Measure the combined physical footprint, not just one process's peak RSS. |
| Persistence and serialization | A repeatable slowdown in ordinary edits or saves is traced to this code. Preserve durability, conflict detection, recovery and request contents. |

After changes likely to affect these paths, repeat the same read, two edits,
restart and resume workflow on matched optimized builds. Verify identical
outcomes, then compare visible waits, CPU and memory. For every new series,
use the [latest external Pi release](headless-rpc-benchmark.md#select-the-external-pi-release)
with the owner's settings. Versions below identify past runs, not future
baselines. Stop if the gain appears only in a microbenchmark or does not
justify extra caches or state tracking.

### Checkout cleanup — 2026-12-28

The Rust build now reads only the licensed catalog in `vendor/pi-models/`
(`bd-3e57p`). The handoff and HTML export tests use temporary directories.

- **Removed (`bd-tlx2j`):** the 626-file `legacy_pi_mono_code/` snapshot,
  139 malformed run artifacts under `tests/e2e_results/_legacy_malformed/`
  and the empty root file `bead`. The catalog and license match the originals
  byte for byte. Historical extension tests that expect the old checkout
  cannot run as-is and are not sources for new performance comparisons.
- **Capture retirement (`bd-9ndde`):** Cargo no longer builds or packages the
  TypeScript capture runner. The [offline trace viewer](../cargo-binary-classification.md)
  reads existing logs. The `dropin_slash_differential` test target now checks
  Rust command parsing, RPC mappings and normalization without launching a
  second runtime. Neither is evidence of cross-runtime parity.
- **Removed (`45a8c7094`):** the five collections excluded from the validated
  manifest. The entry scan was refreshed in the same commit. Steps 1–3 below
  record the original procedure, not pending work.
- **Keep:** native regression tests, fuzz seeds, the catalog and license,
  and versioned benchmark fixtures and results. Verify the post-removal tree
  with `scripts/verify_local.sh` without a local TypeScript installation.

### Extension fixture retirement plan (`bd-ermhq`)

The executable does not host generic Pi plugins. Keep meaningful SDK and
library tests without using third-party compatibility as a product goal.
This audit at `83683f25a` measures the checkout, not binary size, Git history
or runtime performance. No removal is authorized by this plan.

**1. Prepare and verify.** Keep the missing-file regression for both nested
`.env.example` and named `.env` files, plus the real tracked `npm/pi-super-curl`
control. The maintenance report should enumerate tracked environment fixtures
rather than require unrelated plugin trees. Use the same exclusion list in
the manifest generator and the snapshot library. Preserve historical reports
as dated observations, not proof for a new checkout.

**2. Remove only after approval.** Recheck tracked, modified, ignored and
untracked files in these directories under `tests/ext_conformance/artifacts/`:

| Directory | Tracked files | TS/TSX in entry scan |
| --- | ---: | ---: |
| `plugins-community` | 9,531 | 64 |
| `templates-davila7` | 5,352 | 33 |
| `agents-wshobson` | 485 | 0 |
| `plugins-official` | 189 | 0 |
| `plugins-ariff` | 127 | 0 |

Expected change: 15,684 of 18,294 files, about 128 MiB allocated locally
(89 MiB of file contents). Stage the authorized removal **before** generating
the scan: the completeness check compares disk with `git ls-files`, not HEAD.
Use `PI_GENERATE_EXT_ENTRY_SCAN=1 cargo test --locked --test ext_entry_scan
scan_extension_entry_points -- --exact` with the pinned toolchain and shared
cache coordination. Review `docs/extension-entry-scan.json` and commit it
**with** the removal. Expect 1,369 → 1,272 files, 392 → 382 entry points,
794 submodules, 93 non-extensions and 3 unknowns. No threshold changes.

**3. Validate the retained corpus.** Require an unchanged 227-entry validated
manifest, 208-directory provenance catalog and embedded metadata. Verify
the 430 entry/import files with `python3 scripts/vendor_ext_conformance_artifacts.py
--verify` and run `scripts/verify_local.sh`. Investigate any mismatch; do not
refresh unrelated digests to obtain a pass. Preserve `hello`, `pirate` and
`diff` for lifecycle tests and `base_fixtures`, `negative-denied-caps` and
`doom-overlay` for shape, policy and module-loading coverage.

**4. Trim the retained fixtures.** After `45a8c7094` removed the five
excluded collections, 2,610 files remained. Batch 1 (`bd-rhl0x`) removed
ten npm previews outside the directory digests and 27 files under
`agents-mikeastock/{skills,tests}` (9,046,557 bytes combined), preserving
the pinned `agents-mikeastock/extensions/` subtree.

Batch 2 (`bd-xwzmi`) removed 17,924,400 bytes: the `pi-notify` GIF and MP4,
the `pi-web-access` banner and MP4, and the `pi-shadow-git` test workspace
log `output/run.log`. The two READMEs no longer embed missing images. The
three updated directory checksums identify these local fixtures, not the
original npm archives. No source versions or retrieval dates changed. The
retained corpus has 2,568 files.

The default `tests/e2e_auto_repair.rs` iterates the manifest even without
`ext-conformance`. All 17 remaining npm PNG/GIF/MP4/SVG assets are covered
by directory digests. Distinguish previews from required icons and installer
inputs before proposing further removals. Keep community and third-party
trees intact until behavior, provenance and licensing have been reviewed.

Batch 3 (`bd-95ljc`): temporary packages in
`tests/ext_conformance_artifacts.rs` exercise nested `exports["./pi"].import`
with competing entry points and a missing target. `tests/e2e_auto_repair.rs`
distinguishes clean loads and skipped files from blocking errors for an
undefined `module` and a missing `dist/package.json`. These tests preserve
the failure cases, not the upstream bundle or its command registrations.

Removed `npm/agentsbox` (14 files, 12,385,111 bytes) and its loader and
conformance exceptions. The retained corpus contains 2,554 files, with
226 validated entries and 429 pinned entry/import files. The historical npm
sums, 208-directory provenance catalog and TypeScript scan are unchanged.

**5. Replace by behavior, not by package.** For each remaining consumer, name
the failure it detects, add a minimal local fixture and demonstrate the same
positive and negative cases. Prioritize permission denial, module resolution,
provider and tool registration, and failure recovery. Preserve SDK behavior,
native skill loading and workflow benchmarks. Retire obsolete differential
tests and reporting only after checking their callers; do not add a plugin
host or fetch old Pi to make them pass. Review each batch independently,
including any changes to manifest generation, checksums and embedded index
data. Run the full local gate on each resulting tree.

### Product work to consider after cleanup

Choose one recurring problem from daily use. Compare equivalent completed
tasks, not just individual operations. These are candidates, not commitments.

| Area | What would count as a useful improvement? |
| --- | --- |
| Context efficiency | Send fewer input tokens per successful task without losing access to relevant evidence. |
| Agent effectiveness | Reach a correct, tested edit with fewer redundant reads, searches and tool calls. |
| Concurrent agents | Finish the same parallel workload with less contention and fewer stalled sessions, keeping orchestration outside the CLI. |
| Interactive experience | Make typing, scrolling, navigation and cancellation responsive while output streams. |
| Reliability | Recover from interruptions and provider failures without lost work, duplicate actions or manual session repair. |

**Long conversations:** [adaptive paging was retired](adaptive-context-benchmark.md)
(`bd-jtpnj`). Keep native lossless folding. Measure whether an agent still
follows corrections, avoids rejected approaches and verifies the right patch
after a fold and restart before adding fold briefs, task state or inspection.

## Historical checkpoint — 2026-12-23

The [December 23 preview](README.md#previous-development-checkpoint--2026-12-23)
passed the full gate. The FTUI picker honors `--session-dir` and otherwise
follows the index root inferred by the active session. In five local traces,
commit was the largest part of a repeat index update (5.40 ms of 12.71 ms);
schema setup took 1.08 ms and the row write 0.67 ms. A fresh driver open
still took 27.87 ms. The last Rust/TypeScript comparison was on `f3ec910ea`,
not this build. No save speedup is claimed.

1. FTUI status now avoids building a discarded transcript. A synthetic test
   measured the calculation only. With owner authorization, check the
   opt-in Orca Codex path on a real turn, including a host selection change
   between requests. Do not assume a per-chat quota switch changes the host.
   Keep full sync, generation ordering, immediate index visibility and
   strict multi-process checks.
2. Recheck interactive edit/resume and picker latency after sustained writes
   when authorized. Include attached workspaces, `/new` and deletion. The
   simulator and filtered index queries do not measure the rendered picker.
3. Evaluate bounded fold archive reuse (`bd-wiw80`) on a fold-heavy fixture.
   The short edit workflow does not exercise it. Keep `bd-wbg2d` open.

## Historical checkpoint — 2026-12-17

- `fda44f88c` commits native defaults, shared settings, per-model compaction,
  native model-store discovery, standard Pi theme mapping and quiet startup.
  The owner has tried the preview; isolated startup and all 11 themes passed.
- The earlier native-defaults build completed offline read/edit/edit/resume
  qualification and ten alternating paired measurements against TypeScript Pi
  1.8.0 with 11 extensions. Rust won startup, RSS and CPU on that fixture but
  lost edit-turn and resumed-reply latency. This is not a result for the later
  shared-configuration build or a general workflow-speedup claim.
- Evidence:
  `/Users/nathanielheitsch/orca/archives/pi_agent_rust/native-defaults-20261217T132359Z-BmrNm4/RESULTS.md`
  and
  `/Users/nathanielheitsch/orca/archives/pi_agent_rust/config-startup-8rzRmi6b/RESULTS.md`.

Plan at that checkpoint (superseded):

1. Resolve the full local quality hold before claiming a green checkpoint.
   Latest run captured a since-corrected Clippy needless borrow and timed out
   in `lsp::jsonrpc::outbound::tests::broken_real_pipe_fails_pending_requests_and_retires_transport`.
   New configuration tests passed; the all-target run is still in progress.
2. In parallel, use owner preview feedback to select practical correctness gaps
   and investigate the measured FTUI edit/reply latency. Do not blame a timer
   without instrumented evidence or recreate plugin-host compatibility work.
3. After a validated relevant change, qualify and measure a source-matched pair
   again. Preserve old results; no new provider, probe or publication scope is
   implied by this plan. Folding memoization remains separately unfinished.

## Historical checkpoint — 2026-12-15

The following records describe the state at their dates. Their blocked-client,
unrun-preview and primary-index warnings are not the current state. In particular,
do not repair the index or repeat consumed probes from these old instructions.

| Lane | Accepted evidence | Remaining work |
| --- | --- | --- |
| Native executable boundary and fresh anchors | Landed `7ce2a6b69`; seven-lane local gate passed, 45,282 tests passed, zero failed. Separate trusted native MCP probe passed 1/1. `bd-t0nur`, `bd-t2xdz`, and `bd-s9d4g` are closed. | No more plugin-host compatibility work or duplicate imports from old worktrees. |
| Native lossless folds | v4 implementation and functional follow-ups passed the same full gate. | Keep `bd-wbg2d` open for `bd-wiw80`; functional acceptance is not archive-memoization or performance completion. |
| Compiled artifact | Same-source default-feature release rebuild: arm64, 43,623,488 bytes, local symbols stripped with a build-only LLVM loader setting. | Packaging issue `bd-q2o1e` remains open; two build-script warnings remain. The app has not been run. |
| Daily comparison | Approved fixture, committed runner/validator, synthetic checks only. Finite canaries stopped at the Python selector; the direct-Python submission stopped before helper GO. | `bd-oz1sb` still blocks real clients; `bd-99sqz` has no live equivalence or timing evidence. Replay-schema and Auth/HTTP Rust corrections remain archived/unmerged. |

Evidence paths and exact artifact hashes are in the fork README and the two OpenSpec
changes linked below. Later documentation commits do not change the validated runtime source.

### Successor review hold — 2026-12-14

Run `run_0f8bfc59fdea` found and corrected a replay schema admission defect in an
isolated draft. Exact-hash independent review and synthetic diagnostics passed,
but the authoritative gate was cancelled/incomplete (exit 143) after the unit test
`auth::tests::test_self_contained_refresh_rejects_oversized_response` stopped progressing.
A separately bounded same-binary diagnostic passed 1/1; that is not full-suite
acceptance or cause attribution. `bd-h5dcd` records the hold and blocks `bd-99sqz`.
Do not weaken the test or blindly retry the full gate.

The draft is **not on Main**: local archival commit `ac66f9c7a36655926cac7d69adb21a4e47153ed9`
on `nathanielheitsch/replay-schema-bound`, also retained as a bundle, full source,
patch, and hash-verified evidence under
`/Users/nathanielheitsch/orca/archives/pi_agent_rust/successor-20261214T180600Z/`.
All successor workers are released and its one finished child was removed through
Orca; independent Git and Orca inventories show Main only. Branch, evidence, shared
cache, release artifact, and Main's five pre-existing working changes were preserved.
No new runtime code, live replay, isolation, or performance acceptance is claimed.

The owner prefers a native macOS sandbox; a VM is **not** a prerequisite. One
unchanged-policy `/usr/bin/true` diagnostic on 2026-12-14 again returned SIGABRT
before child entry was demonstrated. Immediate and delayed PID/time-scoped
info/debug log queries exposed no attributable record; no cause or isolation
success is established. No supported profile reporting modifier was found.
Do not guess broader grants or widen diagnostics without authorization.

The owner approved one unchanged synthetic probe from native Terminal. On
2026-12-15 at 01:20:41 UTC, the helper's observed ancestry was Python → login →
Terminal → launchd, with no Orca ancestor in that chain. The same policy, argv,
working directory and five-key child environment still returned SIGABRT (-6;
supervised status 134), with empty streams and no timeout or signals sent.
Process groups drained and the shared lease was released. A same-shape exact-PID/
time log query returned only its header. Terminal lineage is not proof of the OS
responsible-audit/security context; neither root cause nor normal child main entry
is established.
Independent raw-evidence review confirms this failed launch, not isolation or
performance acceptance. No further probe, grants change or real-client launch is
authorized by that one approval. The finished probe window was closed safely;
all workers are released and no child worktree was created. Evidence and review:
`/Users/nathanielheitsch/orca/archives/pi_agent_rust/native-terminal-probe-20261215T011148Z/`.

Read-only investigation subsequently recovered the exact-PID two-object crash
report and matched its arm64e dyld UUID to the installed image. Bounded static
disassembly shows `open("/", 0x20100000)` taking the failure path immediately
before the libignition halt. Independent review confirms the installed SDK flags
are `O_RDONLY | O_DIRECTORY | O_NOFOLLOW_ANY`, **not** `O_SEARCH`. Actual errno,
the controlling SBPL operation, the minimum permission and underlying cause
remain unknown; termination reason code 2 is not evidence of errno 2. The visible
shared-cache path is already lexically covered by `/System` grants. A further
authorized exact-PID/time kernel/sandboxd/subsystem log query exited 0 with no
qualifying records; that does not rule out a denial. No new launch or grant was
made, and literal-root data access is not an accepted fix. `bd-oz1sb` remains open
pending an explicit environment/diagnostic decision and full confinement canaries.
All investigation workers are released; Git and Orca show Main only. Evidence:
`/Users/nathanielheitsch/orca/archives/pi_agent_rust/sandbox-investigation-20261215T013921Z/REPORT.md`.

The owner then authorized one literal-root data-read diagnostic contrast. At
2026-12-15 03:47:35–37 UTC, the unchanged baseline `/usr/bin/true` returned native
-6/SIGABRT (separate wrapper status 134); the candidate returned native 0. Candidate
policy `22a75f14…` differs only by `(allow file-read-data (literal "/"))`; the
profile pathname differs, while helper, CWD, five-key environment and other argv
match. Both groups/captures drained without timeout, signals or errors; the sole
canonical lease was held through drain and released. Independent raw-outcome
review approved this exact factual record, not confinement, causality or a win.
An earlier controller KeyError stopped before every marker or submission; it
was preserved and schema-repaired/reviewed before the one actual launch request.
No started attempt was retried. The owned window was closed and the pre-existing
window preserved. No benchmark client or further probe ran. `bd-oz1sb` stays open
for reviewed positive/negative file, port and environment canaries; the finite
next proposal requires separate authorization. Raw evidence and reviews:
`/Users/nathanielheitsch/orca/archives/pi_agent_rust/root-read-contrast-20261215T022349Z/REPORT.md`.

Expanded auth review confirmed incomplete fixture request draining, unobserved
server-thread outcomes, unbounded accept, and disabled test HTTP deadlines; none
was proven to cause the full-suite stall. A separately reviewed test-only trace
then compiled successfully and passed one bounded named calibration. Its exact
source/artifact and raw results are retained below; this is not full-gate acceptance.

The completed source audit (`bd-ll9he`) found `fuzz/` is about 300 KiB and feeds
maintained regression tests. At that checkpoint `build.rs` still read the
model catalog from the 11 MiB snapshot. That dependency was removed in
`5ef6bc717`; the snapshot was never the installed TypeScript 1.8.0 payload.
No source directory was deleted. Reports and raw evidence:
`/Users/nathanielheitsch/orca/archives/pi_agent_rust/native-sandbox-reviews-20261214T190000Z/`.

Those review workers are released. Fold memoization remains specification-only:
complete mutable-entry identity and enforceable decoded-allocation accounting
need decisions before coding.

### Auth calibration and bounded correction — 2026-12-14

The trace consumed **132 header bytes but none of the 93-byte request body**
(225 bytes total), then observed response flush, HTTP 200, a generic body-read
error and fixture completion. Independent source/trace review also found that
the old invalid-JSON oversized payload and generic error assertion admit unrelated
read/parse failures. `bd-a2kvg` tracks a bounded fixture/size-oracle correction and
blocks `bd-h5dcd`; neither finding proves the historical stall's cause.

The diagnostic checkout is fully preserved under
`/Users/nathanielheitsch/orca/archives/pi_agent_rust/auth-trace-20261214T211354Z/`:
30,601 source entries, patch, staged metadata and raw evidence. All its sessions
were released and normal Orca removal succeeded; independent Git and Orca
inventories confirm its absence. No force, branch/cache deletion or Main source
integration occurred. A staged UBS scan stopped with exit 2 on an incomplete
`open_redirect` analyzer; no partial-scan bypass or archival commit was used.

The bounded Auth/HTTP correction passed all seven authoritative local-gate lanes
on base `7a51d8cb727eca481d61d3299582876c74513ce9`, frozen patch
`533bf18a7ff5584c2cb93d84df39eea65f2970114df29a46678dcfe87d9b44ad`.
The 3,116-second retake had no timeout or TERM, stable source and drained process
groups; all five Auth and four HTTP cases passed in the maintained all-target log.
The earlier red gate remains recorded: its eight new Auth Clippy findings were
corrected without suppressions. Independent raw-evidence review approved the retake.

**Rust remains unmerged.** Real UBS scans of the baseline and diagnostic candidate
exit 2 with incomplete analysis; `bd-t5r9y` tracks the maintainer-update hold.
One read-only tracer localized the installed parser failure to baseline
`auth.rs:1799`, a `match` inside a chained `if let`.
The mistaken if-body-opening explanation is source-grounded inference; the minimal
maintainer repro is explicitly unexecuted. No shared-tool repair or partial-scan
bypass occurred, and the historical full-suite stall cause remains unknown.

The independent Python guard fix (`bd-sx117`) rejects incomplete scans before
findings filtering or waivers; it does not repair UBS. Its exact checker hash is
`c1d4c271b49f62b2711eabfdeaac5719e0d51a61f6a19992afb8d921b7abd0ae`.
Main component self-tests and eleven synthetic old/new main-entry controls passed:
seven newly rejected incomplete/fatal outcomes, zero new admissions; completed
scan behavior is preserved. Fatal summaries with parseable totals at exit 0/1
are now explicitly tested before waiver filtering. These are synthetic controls,
not real scanner passes or a full-gate claim about Main's mixed working tree.

The full unmerged checkout, source/patch/index snapshots, green and red gate logs,
control results and independent reviews are preserved under
`/Users/nathanielheitsch/orca/archives/pi_agent_rust/auth-fixture-gated-20261215T002612Z/`.
All 35,028 source entries (283,202,072 regular-file bytes) were reverified after a
non-overwriting same-filesystem move. Normal Orca removal succeeded; both Git and
Orca now show Main only for this repository, with zero active workers. The branch,
shared target/release artifact, test evidence and five unrelated Main edits remain.
`CLEANUP_COMPLETE.md` and its receipts record authorization, commands and inventory.
The replay-schema draft stays archived and the accepted runtime remains unchanged.

### Finite confinement attempt — 2026-12-15

The owner-authorized package was submitted once at 15:52:44–46 UTC, against
Main `265e59444caccb8156529cf11355df7c3fae386c`, frozen manifest
`26a082af91f16345a48c7533b1fce3a8aaa72f5a2df94d8f503f9079133d545d`
and unchanged candidate policy `22a75f14…`. Only target 01 spawned: native exit 1,
empty stdout, and `xcode-select` reporting EPERM reading
`/var/select/developer_dir`. Python emitted no JSON or requested-operation record;
this is launcher failure, not allowed-read or confinement evidence. Eight targets
were skipped and no listeners started. Controller exit 0 is reporting only.

Independent raw review confirms **HOLD**. Both streams had separate EOF and
pipe/sink closure proof, the owned group drained, and the canonical lease exited.
Source/index identities matched before/after. The owned idle Terminal window was
closed with identity/history/process guards; all workers are released and both
Git and Orca show Main only. Fixtures, captures and caches remain preserved.

Evidence and source-matched reviews are retained under
`/Users/nathanielheitsch/orca/archives/pi_agent_rust/confinement-canaries-20261215T133324Z/`:
`native-outcome-review/report.md`, `launcher-readonly-diagnosis/report.md`, and
`capture-fd-acceptance/native-evidence-inventory.json`. The helper's EOF-versus-FD
closure correction passed 13 mock checks and independent source review; those
are not full-matrix or native fault-injection proof.

The one-shot authorization is consumed. A direct invocation of the already-pinned
Xcode Python 3.9 executable, without changing policy or the five-key environment,
remains untested and requires fresh owner authorization and frozen-source review.
No retry, runtime substitution, extra grant, real client or timing is authorized.
`bd-oz1sb` remains open; daily-workflow equivalence and performance remain blocked.

Read-only packaging review also matched both existing `rust-objcopy` SIGABRT
warnings to `@rpath/libLLVM.dylib` loader failures in build-script diagnostics.
Whether those warnings were live or replayed from Cargo cache remains unknown.
`toolchain-packaging-readonly/report.md` in the same archive retains exact log
hashes and limits. No shared toolchain repair or new build was performed;
`bd-q2o1e` stays open. Documentation/tracking is not a runtime or speedup claim.

### Direct-Python delivery hold — 2026-12-15

The owner then approved one eight-second-bounded direct-Python allowed-read attempt.
At 18:26:37–58 UTC, Main `82fafbca4842bba4cc212231de49d6904c9bb3f1`, frozen
manifest `7f9a117a235bea9f8f5b4293985c22f7de78494a67cccfdcdd31147c4af087e2`,
the sole Terminal submission returned controller/AppleScript 0 but no matching
helper start or GO. **Zero targets were admitted; no Python result exists.**
The 20-second helper-start observation was not the target's eight-second timeout.

Captured history supports the Oh My Zsh startup update question consuming the
command's leading slash: the shell tried `bin/sh` rather than `/bin/sh` and failed.
Independent raw review confirms **HOLD**, not Python failure or isolation evidence.
No retry, updater, extra grant, real client or timing followed. No lease release
is claimed. The exact owned idle window `12202` was guardedly closed, prior
`11937` preserved; all reviewers are released and Git/Orca show Main only.

Six executor/28 host pins, seven Main inputs/index and the 15-byte fixture matched
afterward. The manifest-binding correction passed 20 in-memory selected-definition
checks and exact-source rereviews, not native or full-gate acceptance. Raw receipts,
rejected input snapshots, reviews and cleanup proof remain in
`/Users/nathanielheitsch/orca/archives/pi_agent_rust/direct-python-positive-20261215T174833Z/`
(`REPORT.md`, `outcome-review/report.md`, `startup-readiness-design/report.md`).

Authorization/namespace are consumed. `busy=false` is demonstrably not shell
readiness; no supported automatic positive criterion was established. The smallest
next proposal needs fresh approval: prepare/identify a dedicated native window,
pause for owner confirmation of its ordinary prompt bound to exact ID/TTY/manifest/
history, then one newly reviewed direct-Python read. No automated updater response,
blind prefix, shared settings change or VM prerequisite. `bd-oz1sb` stays open;
untimed equivalence and performance remain blocked. No Rust code was integrated.

### Historical execution proposal — superseded by the 2026-12-17 plan

1. **Finish operational closeout.** All 13 child worktrees' source and diagnostics are
   preserved with verified manifests under
   `/Users/nathanielheitsch/orca/archives/pi_agent_rust/cleanup-20261214T153927Z/`.
   The stale dispatch was stopped and retained worker sessions released. Git and Orca
   independently show Main only: all 13 child worktrees are removed and no workers are active.
   All three private `target/` directories, including the 52 GiB legacy cache, were
   preserved by atomic rename under the archive's `retained-target-caches/`, not pruned.
   See `CLEANUP_COMPLETE.md` in that archive for actual commands, receipts, and the
   first removal runner's timeout versus independently confirmed completed removals.
   Preserve Main's working files, shared target, and evidence. The empty staging index
   was backed up and rebuilt from HEAD without restoring or overwriting working files.
   The currently anomalous primary index must remain byte-for-byte unchanged;
   successor documentation checkpoints use scoped private indexes, not index repair.
2. **Prove isolation (`bd-oz1sb`).** Select an explicitly approved, supported isolated
   macOS environment. Do not keep guessing sandbox grants or launch either real client
   without proof. Verify allowed fixture access and denied outside-file/other-port access
   with synthetic positive and negative canaries and an allowlisted environment.
   First obtain fresh approval for the native-window human readiness gate above;
   prior consumed submissions do not authorize another command or late GO.
3. **Qualify untimed replay (`bd-99sqz`).** The original plan selected installed
   Pi 1.8.0. For new runs use the latest external release with usual plugins.
   Compare it with the source-matched default-feature Rust release artifact in disposable
   profiles/workspaces. Use actual advertised schemas and returned anchors for both edits;
   prove exact final bytes and matching calls/results after resume before any timing.
4. **Measure and independently review.** Run both clients in the same paired invocation
   on the same quiet approved host. Retain time-to-editable-prompt, five-second idle RSS,
   sampled aggregate peak RSS, and launch/resume CPU with honest descendant-accounting
   limits. Publish wins, losses, and unknowns—not an inferred overall speedup.
5. **Then choose the next native lever.** Specify bounded decoded-archive memoization
   (`bd-wiw80`) against immutable entry identity, invalidation, corruption detection,
   privacy, and memory limits before coding. Re-run the authoritative local gate after
   substantive changes. Keep isolated microbench maintenance distinct from a TypeScript win.
6. **Owner beta/distribution decision.** Address the pinned-tool packaging defect without
   unilateral shared-toolchain edits. Homebrew distribution is maintained outside this
   repository; no installer, release pipeline, tags, signing, or publication is authorized.

## Historical integration status — 2026-12-12

> The following candidate states and failures are retained history, superseded by the
> current checkpoint above. They do not reopen already accepted executable or anchor work.

Scope is in [the fork README](README.md#fork-scope-of-record); acceptance is in
[plugin-free runtime](../../openspec/changes/plugin-free-runtime/) and
[daily workflow baseline](../../openspec/changes/daily-workflow-baseline/). Beads tracks
ownership and blockers. A worker report, a focused test, and a full local gate are different evidence.

| Lane | Current evidence | Next decision |
| --- | --- | --- |
| Plugin-free executable (`bd-t0nur`) | Specs and fixture landed (`929be819e`, `648fe5725`, `9f089745b`); runtime changes are still isolated. Frozen full candidate passed formatting, all-target compile and Clippy but failed 29 test targets. Subsequent targeted repairs passed 210 CLI E2E tests, 87 CLI unit tests, conformance, failover, resolver and FTUI dispatcher checks. | Correct and execute the feature-enabled MCP test, investigate the control build inconsistency, then rerun the authoritative full gate. No runtime merge or complete executable-boundary claim. |
| Fresh hashline anchors (`bd-t2xdz`) | Corrected patch passes 34 focused tests. The original full gate failed in 22 targets; it predates the correction and is not a verified baseline. | Finish failure attribution, then run the authoritative gate on the exact corrected patch before merging. |
| Lossless folding | Session v4 implementation and follow-ups landed (`c66998b90` through `4b70ac8bc`). | Keep acceptance open until the evidence listed below is complete. |
| Paired workflow (`bd-99sqz`) | Fixture is approved; replay capture and PTY/provider probes are synthetic only. Restricted macOS sandbox probes stopped before isolation canaries. No real-client replay or measurement. | Review the runner and validator, prove isolation and untimed edit/resume equivalence for both clients, then measure. |

The isolated candidate now retires marketplace `search`/`info`/`update-index`, the redundant
`--no-extensions` flag, and generic `install`/`update`, and makes `list` a settings-only inventory.
The most recent fast check was red on stale test references and a new lint
(`/tmp/pi-plugin-package-fast.AeMed1/`); those findings were addressed and need a gate rerun.
Focused diagnostics passed the FTUI inert-marker test, named package-command rejection, all eight
package/config cases including settings-only list canaries, and 42 CLI parser/fixture checks.
`remove` retirement is integrated in the candidate and its no-side-effect regression passed.
The cross-surface fixture passed its focused rerun after waiting for RPC turn completion
(`/tmp/pi-rpc-proof-retest.Rf5lfP/parity.log`). The latest fast check passed compilation
and repo checks but found one Clippy documentation warning (`/tmp/pi-native-after-parity-fast.8UeJ15/`);
the next full snapshot passed Clippy. Executable doctor and native `config`/`review` trust are now
integrated in the candidate; focused doctor and binary native-trust tests passed. The frozen full
gate (`/tmp/pi-plugin-full-retake.qHeiAl/`) passed formatting, compilation, and Clippy, but the
all-target test lane exited 101 with 29 failed targets. The complete Cargo log is retained as
`test-lane.full.log`. A test file changed after its target had run, so this is diagnostic of the
built snapshot, not acceptance of the current worktree. Eleven reviewed patches were applied
after exit, including the ACP startup test, FTUI alias retirement, and targeted repairs. The
exact patch and focused results are under `/tmp/pi-cutover-integrated.EiLCnW/`. A subsequent
retake passed all 210 CLI E2E cases, including trusted ACP startup/session creation and the
three tmux cases (`/tmp/pi-acp-tui-diagnostic.PxN7p7/native-cli.log`). No new full pass is
claimed. The next targeted run (`/tmp/pi-cutover-blocker-retest.vLb0qB/`) passed 87 CLI unit,
three resolver, five FTUI dispatcher, CLI conformance, and failover tests. Its feature-enabled
native MCP test first failed on a duplicated `/v1` provider URL. After that correction, only
the trusted context wrapper was advertised, not the fixture tools; `bd-s9d4g` tracks the
unresolved catalog blocker. The next retake preserves stderr and both provider bodies and
still requires the exact native tools, schema, and successful real echo result.
The first clean hashline control (`/tmp/pi-hashline-clean-control.qgiCgH/`) was interrupted.
The retry (`/tmp/pi-hashline-control-retry.bOpg49/`) exited 1: its test lane could not compile
`pi_debug` because the linked CLI type lacked fields present in the committed control source.
The verbose repeat (`/tmp/pi-baseline-extern-probe.Yhkck1/`) recorded the exact cached
candidate library linked into the clean control. Advancing only the control source mtime
(checksum unchanged, no cache deletion) forces a local-crate rebuild. The unchanged full gate
is running at `/tmp/pi-hashline-rebuilt-control.XzxDLq/`; no runtime baseline verdict yet.
The native in-process RPC folding suite passed 134 tests (`/tmp/pi-native-fold-rpc-proof.cfHyrN/`).
An executable-level fold/reopen/unfold control is being prepared; ACP has no fold API and is
not being expanded for parity. Fixture-only Git signing isolation also passed maintained
semantic graph (49) and readiness (84) tests (`/tmp/pi-fixture-signing-proof.03B5R8/`), not a full
gate under load; `bd-b4f3z` remains open.
The runner and validator are together in the `paired-replay-adapter` worktree. Their synthetic
interop check accepts both producer outputs structurally and rejects them in captured-evidence
mode (`/tmp/pi-synthetic-interop-proof.JPuUJb/`). Neither real benchmark client has run.

Local evidence: `/tmp/pi-plugin-next-fast.kx6XE8/verify.log` (exact patch and base alongside it),
`/tmp/pi-hashline-gate.hSZwRI/verify.log`, and `/tmp/pi-hashline-focused.RxWFTj/test.log`.
The corrected hashline gate at `/tmp/pi-hashline-corrected-full.wXsG86/verify.log` passed
formatting, all-target compile, and Clippy, but its full test lane exited 101 with 21 failed
targets. That is a red gate, not evidence that the remaining failures are baseline.

Integrate only reviewed patches, one Cargo validation at a time. After a patch passes
`scripts/verify_local.sh` and lands, verify it is on the remote, preserve unique drafts and logs,
release settled Orca agents, and remove clean worktrees without forcing. Keep active and
unmerged worktrees until their contents are integrated or explicitly archived.

### Historical browser-fix handoff — `bd-l4mjt` (2026-12-04; not current staging status)

A completed, byte-count-verified empty browser download currently fails publication.
A proposed fix is **staged but not committed** on `main` in
`src/artifact_output.rs`, `src/browser/download.rs`, and `tests/browser_downloads.rs`.
It routes only verified browser downloads through an explicit empty-capable publisher;
ordinary artifact publication still refuses empty content. On platforms without
descriptor-confined publication, verified empty downloads fail closed. A fresh
critical rereview approved the fail-closed behavior. No product documentation
should describe this as shipped until the code is landed.

Focused diagnostics passed: the exact regression (1 test), browser tests (22),
artifact tests (19), formatting, and staged/unstaged diff checks. The full
`scripts/verify_local.sh` gate has **not** passed for this patch. Staged UBS
changed-line check (`python3 scripts/check_ubs_staged_delta.py`) exits 1:
its first three reported changed-line findings are ordinary assertions inside
`#[cfg(test)]` in `src/artifact_output.rs` (critical 0; see
`/tmp/pi-empty-result-test-ubs.GQqTan`). An independent read-only audit confirmed
the scanner samples only three assertion sites and treats test assertions as
warnings. Rewriting just the sampled assertions to move findings onto unchanged
lines is prohibited gate evasion; no waiver or exception has been authorized.

**When resuming this patch:** inspect the staged diff and `br show bd-l4mjt`; decide with the
owner whether to preserve clear assertions with an explicit UBS exception or
use a fully equivalent, comprehensive test rewrite. Do not call UBS green,
commit the staged code, close the bead, or push it without resolving that hold
and completing required validation. Keep unrelated dirty Beads, handoff files,
and other agents' changes untouched.

## Scope reset — what this plan now does

### Priority order at the scope reset

For current status, see the [fork scope of record](README.md#near-term-priorities).

1. **Workflow benchmark** — compare optimized Rust Pi with the owner's TypeScript setup on
   equivalent work. Use the workload and metrics in [Near-term priorities](README.md#near-term-priorities);
   do not claim a win from historical numbers or a Rust-only run.
2. **No plugin host** — the executable cutover landed (`bd-t0nur`, `bd-s9d4g`).
   Neither discovery nor an explicit CLI option loads third-party Pi extensions.
   This restriction does not apply to separately instantiated Rust SDK sessions.
3. **Anchored edits** — native already; validate against the real anchored read→edit→
   chained-anchor workflow rather than adding new machinery.
4. **Lossless fold acceptance** — implementation landed: Session-format v4 fold work in
   `c66998b90` plus follow-up coverage/recovery and ACP/handoff commits through
   `4b70ac8bc`. The recovery and UI follow-ups `bd-fnr9n`, `bd-ypckp`, `bd-3ndcr`
   and `bd-8ke1x` closed. Keep `bd-wbg2d` open while `bd-wiw80` remains unresolved.
5. **Freeze/retire generic plugin hosting** — a scope declaration plus beads, not deletion.
   Rule 1 requires written permission for any file removal, so this lane starts by freezing
   new work in `src/extensions*`, `src/extension_*`, `src/hostcall_*`, `src/pi_wasm.rs`,
   extension discovery in `src/resources.rs`/`src/package_manager.rs`, and the marketplace
   subcommands in `src/cli.rs`. `src/mcp*`, skill/prompt/theme roots, and
   `src/eval` are explicitly **not** part of this lane.
6. **Retire embedded jq/SQLite reads** — landed in `fc1e1cb3a` (`bd-9hsvm`).
7. **Record accepted losses** — see the [scope decisions](README.md#out-of-scope)
   for what was deliberately left out (`bd-irs7t`).

### Embedded jq/SQLite reads — retired

Lineage: authored upstream by another author (`8d385764c` bounded native jq queries, `184b01548`
SQLite snapshots), unrelated to hashline-edit/fold/ast-grep/MCP/subagents. The owner approved
retirement, not a weaker sandbox or a new launcher. The integrated source removes query
execution, automatic SQLite query rendering, and the hidden internal JSON/SQLite worker
dispatch. Explicit former query/selector inputs are rejected rather than silently returning
a successful ordinary read.

After dispatch and the `jaq-*` dependencies were retired, `bd-986v9` removed
the two uncompiled workers (`src/tools/structured_json.rs` and
`src/tools/structured_sqlite.rs`) and their inline fixtures. `fsqlite` remains
in use for SQLite sessions and other native consumers.

Plain files, JSON/JSONL as text, hash-anchored reads/edits and SSH reads remain supported.
`tests/tools_conformance.rs` checks that query selectors return `READ_QUERY_RETIRED`
without modifying the source. The landing commit `fc1e1cb3a` records a seven-lane
local gate pass on the reviewed working tree, not a performance result.

**Do not** relax the former `RLIMIT_AS` guard or build a replacement launcher to resurrect
this retired capability.

### Deferred from this plan (no work order)

The prior checkpoint recorded `bd-50f9n` (worker discovery) as fixed and landed. Query-platform
follow-ups, including `bd-ryy6r` (macOS `RLIMIT_AS`), now belong to the approved retirement and
must not drive independent query-worker fixes. `bd-p52gx` (`e2e_cli` harness leaks
inherited `PI_*`) and `bd-c1d37` (VCR mismatch diagnostics cannot show an asymmetric-redaction
diff) stay open as real, scoped defects.

---

# [Superseded history — not a live assignment] IMPLEMENTATION PLAN — port all 15 TS pi extensions to native Rust

> Everything from this line down is the historical 2026-10/11 port-all-15 plan, kept as a
> record of what was considered. No phase, row, or checklist below is current work; the live
> scope is the reset sections above and in `docs/fork/README.md`.

Scope: every extension in `docs/fork/extension-inventory.md:14-29` (15 packages) plus the
ponytail skill (`:29`) is ported. Nothing is dropped and nothing stays as bundled TS for
its own sake: the verdict column of `docs/fork/README.md:25-42` (A 6 · B 5 · C 5) is
re-read here as **where the behaviour lands in Rust**, not as keep-or-delete. C rows are
re-scored: they were "C" because the QuickJS bridge *could host* them; under a
port-everything mandate that hosting is a stepping stone, so each C row gets a named Rust
target and the TS is retired once the Rust lands.

Evidence discipline: every claim below carries a `file:line` anchor resolved in **this**
checkout. Anchors that the reconnaissance lanes could not resolve are marked
**UNVERIFIED** and must be re-checked before being used as an implementation target.
See `docs/fork/phase-0-native-gaps.md` for the expanded gap table.

---

## 1. Subsystem grouping (five subsystems, not fifteen ports)

| # | Subsystem | Extensions folded in | Rust substrate (verified) | Verdict |
|---|---|---|---|---|
| S1 | **context-management** | pi-fold, pi-distill (+ its i18n/tool-display render deps) | `pub mod compaction` `src/lib.rs:123`, `compaction_snap:125`, `compaction_worker:127`; session tree `src/session.rs` (`pub mod session` `src/lib.rs:303`), `src/session_index.rs:26` | gap-close, medium |
| S2 | **orchestration** | pi-crew, pi-subagents, pi-advisor-flow | `pub mod subagents` `src/lib.rs:333`, `pub mod advisor` `:90`, `pub mod agent_hub` `:96`, `pub mod hub` `:225`, `src/worktree_iso.rs` (`lib.rs:371`), `src/validation_broker.rs` (`:361`) | new modules + tier coupling |
| S3 | **peer coordination** | pi-cross-session | nothing exists — zero `AF_UNIX`/unix-socket code in `src/` (grep zero); nearest neighbour `src/session.rs:303`, `src/session_index.rs:308` | hard new port (blocker documented) |
| S4 | **provider / model / presentation layer** | pi-model-request, pi-extensions-i18n, pi-extensions-tool-display | `pub mod auth` `src/lib.rs:107`, `pub mod secrets` `:295`, `src/providers/`, settings merge `src/config.rs:741`, `src/tui.rs`, `src/interactive_ftui.rs:7979` | settings + renderer layer |
| S5 | **already-native gap-closes** | pi-hashline-edit, pi-plan-mode, pi-ast-grep, pi-web-access, pi-agent-browser-native, pi-mcp-adapter | see `docs/fork/phase-0-native-gaps.md` rows | small fixes, high risk-if-skipped |

One-line verdicts (what each subsystem must *do*, not what it is):

- **S1** — do not add a JS fold pass. `src/compaction.rs:148`/`196`/`207`
  (`ResolvedCompactionSettings`, `CompactionDetails`, `CompactionResult`) already model
  compaction; pi-fold's contract ("lossless, only oldest context changes",
  `pi-fold/extensions/settings.ts:664` `fold-settings` command) is a *policy* on top of
  that pipeline. Land fold as a settings band + fold-mode selection inside the compactor,
  and land distill as an entry type on the session tree, not as a renderer shim.
- **S2** — the three orchestration extensions collapse into one native role model.
  `src/advisor.rs:26` `VerdictLevel` / `:68` `AdvisorVerdict` / `:75` `TurnDigest` is
  already the advisor side; `src/subagents.rs` is the delegation side. Missing pieces:
  pi-crew's team/work-graph/lease machinery (no Rust equivalent — `src/agent_hub.rs:96`
  and `src/hub.rs:225` are adjacent, not equivalent), and pi-subagents' tool-grant
  semantics (`pi-subagents/src/shared/extension-context.js:7` `MODEL_ONLY_TOOL = { exposure:
  "model-only" }`, consumed at `pi-subagents/src/runs/shared/mcp-direct-tool-allowlist.js:96`; the
  bridge drops it — `grep -c exposure` is 0 in `src/extensions_js.rs`, `src/tools.rs`,
  `src/extensions.rs`). `src/xdev.rs:82` `OPT_IN_ONLY = ["subagent"]` is the only opt-in tool today;
  council roles become roles inside that subsystem, not new JS tools.
- **S3** — the only honest outcome is a Rust peer channel. `docs/extension-compatibility-matrix.md:29`
  records `node:net` as **Stub** with `createServer` throwing; `:254` says server listeners
  are "Not applicable" and `:255` QuickJS is single-threaded. A Rust
  `session-to-session` channel over a per-instance socket, keyed by
  `SessionMeta{path,id,cwd,...}` (`src/session_index.rs:26-35`), replaces
  `list_pi`/`send_pi_message`/`peer_goal`.
- **S4** — these three are one layer, not three: auth/model resolution
  (`src/auth.rs`, `src/secrets`), the settings surface, and result rendering.
  i18n is a catalog concern of that layer, not an extension; tool-display's job "belongs
  to the Rust renderers" (`docs/fork/README.md:35`). pi-model-request's
  "resolve auth, add provider session headers, call completion"
  (`docs/fork/extension-inventory.md:53`) is exactly what `src/auth.rs:107` +
  `src/providers/` do natively.
- **S5** — six rows are already native; the work is the gap list in
  `docs/fork/phase-0-native-gaps.md`, ordered by risk-if-skipped descending.

Coupling note preserved from `docs/fork/README.md:44-48`: pi-distill declares
i18n + tool-display as siblings (`docs/fork/extension-inventory.md:15`), so under this
plan the native renderer (S4) must land **before** the distill entry renderer (S1), and
the `pi.extensions` sibling path is deleted rather than re-tested.

---

## 2. Caveats (one line each, with evidence)

1. `node:net` is a Stub and `createServer` throws — any IPC/peer/socket extension is unhostable, forcing a Rust transport. Evidence: `docs/extension-compatibility-matrix.md:29`.
2. `linkedom` `parseHTML()` is a DOM-parser stub — pi-web-access's DOM-selector paths cannot run on the bridge. Evidence: `docs/extension-compatibility-matrix.md:157`; the TS side imports it at `pi-web-access/extract.ts:85` and `:1471`, `pi-web-access/duckduckgo.ts:72`.
3. `adm-zip` is a zip-handling stub — archive paths need a Rust equivalent. Evidence: `docs/extension-compatibility-matrix.md:156`.
4. `@napi-rs/keyring` is a native addon and can never load in QuickJS; MCP OAuth storage must move to the Rust secrets layer. Evidence: `pi-mcp-adapter/package.json` dependency list; Rust anchors `pub mod secrets` `src/lib.rs:295`, `pub mod auth` `:107` — **UNVERIFIED** whether either already stores MCP OAuth tokens (grep `oauth`/`keyring` in `src/mcp.rs` returned zero).
5. Capability policy is a three-value profile, not per-extension grants: `PolicyProfile::Safe|Standard|Permissive` → `"safe"|"balanced"|"permissive"` at `src/config.rs:731`. Any ported feature that needs a hostcall must state its profile or it fails at runtime, not at build.
6. The extension bridge forwards exactly five tool-spec keys — `name`, `description`, `parameters`, `label`, `execute` — built at `src/extensions_js.rs:21559-21566` (validator `__pi_register_tool` `:21546-21578`). `promptSnippet`/`promptGuidelines` (`pi-ast-grep/src/index.ts:17`/`:18`) and `exposure` (`pi-subagents/src/shared/extension-context.js:7`) are dropped — grep for all three across `src/` returned zero. Every port must re-home these into Rust tool metadata.
7. Tier/registry coupling is enforced by tests, not by review: `src/xdev.rs:390-414` (`every_tiered_name_is_a_name_the_tools_flag_knows_about`) plus the registry test around `src/tools.rs:25063-25085`. A new tool name must appear in `ESSENTIAL_DEFAULTS`/`OPT_IN_ONLY` (`src/xdev.rs:59-82`) **and** `KNOWN_TOOL_NAMES` (`src/tools.rs:5694`) **or** `TOOLS_NOT_SELECTED_BY_FLAG`, **and** get a registry arm (`src/tools.rs:5822` pattern).
8. `recursion_limit` is per crate and set to 256 in `src/lib.rs:33` — it is **not** inherited by the binary, examples, or integration tests. Deep async chains in S1/S2/S3 (asupersync futures) will hit it per crate; raise it in each affected crate, not just `lib.rs`.
9. `#![forbid(unsafe_code)]` `src/lib.rs:20`: no FFI shortcut for keyring, DOM, or socket plumbing; everything must be pure Rust or a dependency crate.
10. Session format is JSONL v3 with line validation/limits at `src/session.rs:131-226`. New entry types (distill audit, fold markers, peer messages) must pass that validator; a new entry type is a session-format change, and old sessions carrying unknown types must fail closed rather than be dropped silently.
11. Surface split: the TUI is `src/interactive_ftui.rs` (default, `ftui` feature) and `src/interactive.rs` (`--classic`), while RPC/stdin is `src/rpc.rs`. Extension UI goes through `ui_sender: Option<mpsc::Sender<ExtensionUiRequest>>` (`src/extensions.rs:20878`) and **fails closed when unset** (`src/extensions.rs:20880`). Any ported UI (pi-crew panels, pi-fold bars, pi-extensions-tool-display) needs an explicit RPC-surface behaviour, otherwise it silently no-ops in `--mode rpc`.
12. `pi-plan-mode` pins an older namespace (`@mariozechner/pi-coding-agent ^0.63.0`, `docs/fork/extension-inventory.md:61-62`) — its behaviour predates the current host, so its Rust port is specified against the *current* Rust contracts, not against the TS.
13. Rust mediation is a danger **classifier**, not an allowlist: `src/bash_mediation.rs:255 assess`, `:218`/`:232` `DangerousCommandClass`, `.dcg.toml` `allow_patterns` `:310`, token-anchored match `:348-394`, `SHELL_CHAIN_METACHARS` `:397`. plan-mode's read-only allowlist `plan-mode.ts:11` (23 patterns) + git-mutation blocklist `:36` + `REDIRECT_PATTERN :51` + `hasUnsafePipe :66` is a stricter, different contract — grep for `SAFE_COMMAND_PATTERNS`/`MUTATING_GIT_COMMANDS` in Rust returned zero.
14. No settings slot exists for hashline defaults (`grep -c -i hashline src/config.rs` = 0) or for MCP (`grep -n 'pub mcp' src/config.rs` = 0) — both need new config keys, which means new merge functions modelled on `merge_plan` `src/config.rs:2226` / `merge_browser` `:2120`.
15. pi-crew relaunches child **TS** pi processes with `--extension` paths (`docs/fork/extension-inventory.md:69`); a native port must relaunch the Rust binary and re-define the lease/work-graph contract, because the TS child's semantics do not exist natively.
16. UNVERIFIED lane anchors: `src/extensions/extension_manager_impl.rs:606` / `:1301` / `:1394` (quoted by `docs/fork/rust-architecture.md:48-49`) did not resolve; quota/risk evidence found at `:391` (poll/cost quota, deadline), `:413-:460` (risk ledger + hostcall telemetry), `:160` (hostcall compat kill switch). Do not cite the packet anchors in implementation work.

---

## 3. Phased implementation order

Ordering rule: **gate-coupled surfaces first** (anything touching tiers/registry or
config merge is cheap and unlocks the tests), **then substrate modules**, **then the
subsystems that consume them**. Dependencies are stated because the alternative —
landing S3 before the session index is index-aware, or landing distill before the
native renderer — produces dead code the reachability gate will flag.

### Phase 0A — safe local gap-closes (no new subsystem ownership)
- **Gaps in scope:** prompt-spec forwarding (`promptSnippet`/`promptGuidelines` in
  `src/extensions_js.rs`), hashline default settings (`src/config.rs`), plan-mode
  allowlist gating (`src/plan.rs` + `src/bash_mediation.rs`), MCP/`mcp` settings slot
  + merge fns (`src/config.rs`, modelled on `merge_plan` `:2226`).
- **Target files:** `src/extensions_js.rs`, `src/ast_tools.rs`, `src/config.rs`,
  `src/plan.rs`, `src/bash_mediation.rs`.
- **Owned surface:** config + forwarding only; **no new tool names, no new subsystems**.
- **Depends on:** nothing.
- **Acceptance:** `dsr quality --tool pi_agent_rust` green; targeted tests per gap.
- **Bead granularity:** one bead per gap row here, each with user-visible acceptance
  criteria and blockers linked when beads touch the same file.

### Phase 0B — subsystem-hosted gaps (deferred into owning phases, NOT a small-fix phase)
The remaining Phase-0 rows from `docs/fork/phase-0-native-gaps.md` create new
subsystem ownership and must land with the subsystem that will own them:
- Gaps 1.1–1.4 (web-search breadth, PDF, YouTube, DOM-selector extraction) →
  **Phase 3** alongside S1's context/web surface (`src/web_search.rs`, `src/url_read.rs`).
- Gaps 2.1–2.3 (MCP unix-socket, OAuth storage, settings slot) → **Phase 2**
  transport/secrets work (`src/mcp.rs`, `src/mcp/transport.rs`, `src/secrets.rs`).
- Gaps 4.1–4.2 (browser doctor, Electron hosting) → **Phase 1** surface work
  (`src/browser.rs` + the native renderer).
Rationale (advisor consultation 2026-10-21): a "small gap" phase that carries
subsystem-sized gaps produces throwaway plumbing later phases restructure.

### Phase 1 — S4 presentation/settings layer (pi-model-request, pi-extensions-i18n, pi-extensions-tool-display)
- **Target files:** settings merge + a native result-renderer module reachable from
  `src/tui.rs` / `src/interactive_ftui.rs` / `src/rpc.rs`; auth/session-header reuse via
  `src/auth.rs`, `src/providers/`, `src/secrets`.
- **Owned surface:** config keys (`locale`, tool-display verbosity) + renderer
  dispatch. **No new tool names.**
- **Depends on:** Phase 0 (config merge patterns established).
- **Must precede:** distill entry rendering (S1) and pi-crew panel UI (S2) —
  `docs/fork/README.md:44-48` coupling inversion.
- **Acceptance:** render-protocol test (same input tool result → identical rendered
  block across ftui/classic/rpc); i18n catalog test asserting the selected locale;
  `dsr quality` green; module-reachability script green (the new renderer module needs a
  non-test call site — `scripts/check_module_reachability.py`).

### Phase 2 — S2 orchestration substrate (pi-crew work-graph/leases, pi-subagents grants, pi-advisor-flow roles)
- **Target files:** extend `src/subagents.rs`, `src/advisor.rs`, `src/agent_hub.rs`
  /`src/hub.rs`; worktree leases via `src/worktree_iso.rs` (`lib.rs:371`, snapshot
  helpers `src/worktree_iso/`), gate semantics via
  `src/validation_broker.rs` (`lib.rs:361`, `src/validation_broker/doctor.rs`).
- **Owned surface:** new tool names here (team/gate-style tools) → **must** update
  `src/xdev.rs:59-82` + `src/tools.rs:5694` + a registry arm in the same commit
  (`src/tools.rs:5822`-style) or `src/xdev.rs:390-414` and
  `src/tools.rs:25063-25085` fail.
- **Depends on:** Phase 1 (panels render through the native renderer).
- **Acceptance:** `dsr quality`; team-subsystem integration tests (work-graph cycles
  stay empty, lease conflict refuses, gate verdict closes on artifact path + source
  reference); grant-model test asserting hidden/direct exposure semantics carried as
  Rust tool metadata (replacing the dropped `exposure` key).

### Phase 3 — S1 context-management (pi-fold lossless fold + pi-distill entry type)
- **Target files:** `src/compaction.rs` / `compaction_snap.rs` / `compaction_worker.rs`;
  session entry types in `src/session.rs` (validator `:131-226`); budget hooks.
- **Owned surface:** new session entry types + fold settings band (modelled on
  `merge_plan` `src/config.rs:2226`). No new tool names.
- **Depends on:** Phase 1 (renderer) and Phase 2 (advisor verdicts feed fold ranking).
- **Acceptance:** fold property test — oldest-context-only, byte-lossless round-trip;
  distill audit entry survives `src/session.rs` validation and replays; compaction
  budget test asserts fold-aware budgeting (S1 synergy).

### Phase 4 — S3 peer coordination (pi-cross-session)
- **Target files:** a new module (peer/session-index channel) plus tool names
  `list_pi`, `send_pi_message`, `peer_goal` → tier + `KNOWN_TOOL_NAMES` + registry arm
  in the same commit.
- **Owned surface:** the socket transport itself (absent today: grep `AF_UNIX`
  in `src/` = 0), session-index discovery (`src/session_index.rs:26-35`), and
  `src/session.rs` peer-message entry type.
- **Depends on:** Phase 1 (rendering of peer messages) and Phase 3 (session entry
  types), because the channel's payload is a session entry.
- **Acceptance:** two-process fixture: create two session dirs, register peers, exchange
  a message, assert both sides' index sees it; refusal test for a peer whose session is
  locked.

### Phase 5 — retire the TS once each Rust target is live
- **Target files:** docs only (`docs/fork/README.md` rows) plus the extension bundle
  manifest — never delete package sources (AGENTS.md Rule 1).
- **Depends on:** every row's Rust target being reachable (not merely compiling) —
  `scripts/check_module_reachability.py` is the instrument for exactly this
  ("a module only its own tests reference is not a shipped feature").

---

## 4. Synergy (how the hardbaked features compose better than 15 TS extensions)

Each claim names the mechanism and the anchor that makes it possible; none is
implemented yet.

1. **Fold-aware distillation budgeting.** Distill's summary tokens are paid once.
   With fold living inside the compaction pipeline (`src/compaction.rs:196`
   `CompactionDetails`, `:207` `CompactionResult`), the fold plan can charge the distill
   pass against the *same* budget object instead of a separate JS counter — the fold
   band and the distill band become one ledger, so a fold that would evict a distilled
   region can reprice the distill rather than duplicate it.
2. **Advisor council feeding orchestrator role selection.** `src/advisor.rs:26`
   `VerdictLevel` + `:57` `includes()` + `:68` `AdvisorVerdict` + `:75` `TurnDigest`
   is already a typed verdict lattice. pi-advisor-flow's executor/advisor pair, pi-crew's
   team, and pi-subagents' children can all consume the **same** verdict type, so an
   advisor's verdict selects which role continues — the pause switch already exists as
   process-wide state (`src/agent.rs:7038` `crate::advisor::ADVISOR_PAUSED`, gating
   `may_continue`). A council is then N verdicts over one digest, not N JS bundles.
3. **Cross-session peers sharing the session index.** `src/session_index.rs:26`
   `SessionMeta{path,id,cwd,timestamp,message_count,last_modified_ms,size_bytes}` is
   machine-wide. Peer discovery becomes an index query instead of a socket-directory
   scan, and `peer_goal` reads the peer's tree through the same validator as the local
   session — one format, two views (`src/session.rs:303`, `src/session_index.rs:308`).
4. **Fold/distill and compaction share the snap+worker stages.** `compaction_snap`
   (`src/lib.rs:125`) and `compaction_worker` (`:127`) are already split stages; fold
   and distill slot in as policies over those stages rather than as pre/post JS passes,
   so folding reuses snapshots already taken for compaction — no second traversal.
5. **Plan mode + bash mediation as one state machine.** `src/plan.rs:211` `PlanMode
   {Off, Planning, PendingApproval, Approved}` with "mutations are blocked" under
   Planning, and the agent gate at `src/agent.rs:7038` matching only
   `Off | Approved`, plus `src/bash_mediation.rs` danger tiers: pi-plan-mode's
   read-only-allowlist becomes a tier of the existing classifier instead of a parallel
   regex table that can drift from it.
6. **Renderer layer as the single place i18n, tool-display and distill print.** With
   the S4 renderer native (Phase 1), i18n catalogs are data, tool-display is dispatch,
   and distill is an entry type — the three-way `pi.extensions` sibling coupling
   (`docs/fork/extension-inventory.md:15`, `:27`) disappears along with its half-load
   failure mode (`docs/fork/extension-inventory.md:31-33`).
7. **MCP transports become one trait.** `src/mcp.rs:14` `pub mod transport` already
   implements `impl McpTransport` for `StdioTransport` (`src/mcp/transport.rs:1283`)
   and `HttpTransport` (`:3091`); a unix-socket transport is a third impl of the same
   trait, which then also serves S3's peer channel plumbing (same socket code path,
   different framing).

---

> **Historical gate text below is superseded.** `dsr`/RCH is retired in this fork;
> the current pre-landing authority is `scripts/verify_local.sh` (see `AGENTS.md`).

## 5. Historical gate checklist (not current authority)

The following is retained as a historical record, not a current acceptance checklist:

1. **Retired:** `dsr quality --tool pi_agent_rust` was the old upstream authority.
   Use `scripts/verify_local.sh` for this fork; focused Cargo runs are diagnostics only.
2. **Tier/registry coupling** — a new tool name lands simultaneously in
   `src/xdev.rs:59-82` (`ESSENTIAL_DEFAULTS`/`OPT_IN_ONLY`) and `src/tools.rs:5694`
   (`KNOWN_TOOL_NAMES`) or `TOOLS_NOT_SELECTED_BY_FLAG`, plus a registry arm
   (`src/tools.rs:5822`-style). Enforced by `src/xdev.rs:390-414` and
   `src/tools.rs:25063-25085`; historical line anchors must be rechecked against
   current source before implementation.
3. **Module reachability** — `python3 scripts/check_module_reachability.py` exit 0.
   Existence verified in this checkout. A new subsystem module with only test callers
   fails this gate by design.
4. **UBS changed-line gate** — `ubs --staged --only=rust .` exit 0; when whole-file
   baseline noise dominates, `python3 scripts/check_ubs_staged_delta.py` (existence
   verified) fails only on findings over added/modified lines.

Docs-only phases (this document and `phase-0-native-gaps.md`) are not code, so 2–4 do
not apply; they must not be cited as met for code phases.

## 6. Branch checkpoint — incomplete implementation

This section records the worktree inspected for the user's checkpoint request on
branch `issue/main-12j9w`, based on planning commit `cefbf5c0a`. It supersedes earlier
conversation claims of completion. This is a WIP checkpoint, not Phase 0A acceptance
or a release. The user explicitly requested committing the current progress; this
does not waive the quality requirements for declaring the implementation complete.

### Direction and phase status

All fifteen extensions remain in scope as native Rust functionality, grouped into
five subsystems: context management, orchestration, peer coordination, presentation,
and existing-native gap closes. The older A/B/C vendoring options in the initial
README are historical exploration, not permission to drop extensions or leave TS as
the final implementation. The phase sequence remains 0A safe local gaps, 0B deferred
gaps in their owning phases, 1 presentation, 2 orchestration/MCP, 3 fold/distill,
4 cross-session peers, and 5 retirement of the TS implementations.

Planning is committed. Phase 0A is partially implemented: its wired rows now EXECUTE and
pass (see the 2026-11-11 session below), but the suite is not green overall and no DSR
approval exists. Phases 1–5 have not been implemented by this branch's fork work.

### Implementation present in the checkpoint

- `src/extensions_js.rs`: optional `promptSnippet`/`promptGuidelines` metadata,
  bridge forwarding, and regression coverage. Consumption by the system prompt is
  still deferred; forwarding alone does not deliver the full behavior.
- `src/config.rs` and `src/tools.rs`: hashline settings, layered merge/clamping, tool
  wiring, and merge tests. **Updated 2026-11-11:** `hashline.grep` is wired into `read`/
  `grep` and its round-trip tests execute (`d1431abd9`, 30/30); `hashline.replace_text`
  is still an unwired dead accessor pending ask A6.
- `src/bash_mediation.rs`: plan-mode command classes for git mutation, output
  redirection, and mutating pipeline targets, plus tests. These are not evidence
  that shell parsing or the end-to-end planning gate is complete or secure.
- `src/config.rs`: MCP timeout settings slot and merge/clamping tests. **Updated
  2026-11-11:** end-to-end consumption IS established — `McpManager::timeout_for`
  (`src/mcp/manager.rs:400`) is the single precedence point, and `mcp::manager` passes
  179/179. The statement below was true at checkpoint time and is superseded by
  `c0ca9edcf`/`2eca5767f`.
- Compile-repair edits span eval I/O/error handling, digest encoding, MCP atomics,
  session-control duplicate method removal, URL handling, and interactive review
  dispatch. These support development but are not new extension-port completion.
- `src/lsp/client/workspace/tests.rs` and `src/lsp/jsonrpc/outbound.rs`: the last
  crew left test API/key-type repairs on disk. Their verification did not finish
  reliably; the edits are included as unfinished work, not a successful repair.
- `src/tools/bash_session.rs`, `src/tools/structured_json.rs`, and
  `src/tools/structured_sqlite.rs` include substantial reflow from earlier workers,
  alongside repair work. Review this noise separately before final acceptance.
- `.gitignore` ignores crew runtime state. The checkpoint does not include crew
  runtime artifacts or temporary compiler logs.

### Critical known regression (RESOLVED 2026-11-11): model review was stubbed

> **Status:** resolved. `grep -rn bisect3 src/` returns 0. `PreparedWorkspaceReview::run`
> now calls `ModelReviewer::review_prepared_owned(client.handles(), request, abort)`
> (`src/interactive/workspace_reports.rs:322`) and the `review::` suite executes green
> (59/59). The text below is retained as the checkpoint-time record.

`PreparedWorkspaceReview::run` in `src/interactive/workspace_reports.rs` currently
returns `Report::status("bisect3")` for its model branch instead of invoking
`client.review_prepared`. This is leftover diagnostic scaffolding. **Model-backed
workspace review is not functional in this checkpoint.** The owned abort argument
and matching interactive callers are present, but their correctness cannot be
inferred from a compile result obtained with the real model path stubbed out.
Restore the model call with cancellation preserved, then resolve any resulting
lifetime/Send error; never retain this stub as a compilation fix.

### Validation evidence and limitations

- Earlier local `cargo check --locked --lib` returned exit 0, with warnings.
  This is historical diagnostic evidence only, especially because the model-review
  stub invalidates the earlier claim that the real review path compiled correctly.
- The last recorded full lib-test build before the LSP edits failed with **43
  compiler errors and 5 warnings**, exit 101 (`/tmp/p0a_t7.txt` in that session).
  Tests did not execute. **Superseded 2026-11-11:** the target now compiles and
  executes (`6a6e28dbe`); see the 2026-11-11 session below.
- Reported error families: LSP URI versus PathBuf keys and request-handler API
  drift; missing FIFO functions on this platform; stale agent compaction/test
  APIs; SDK tool/message types; eval bridge arguments, result inference, and digest
  formatting. **Superseded 2026-11-11:** all of these are resolved, and the
  reproduction was done in a worktree at the pre-merge checkpoint, so each remaining
  test failure is confirmed pre-existing rather than caused by Phase 0A.
- The Phase 0A config/bash/bridge files disappeared from the compiler diagnostic
  list after local test-source fixes. That does not prove their tests pass.
- `dsr quality --tool pi_agent_rust` was attempted at checkpoint preparation and
  failed with `dsr: command not found` (exit 127). `br`, `ubs`, and `am` were also
  unavailable in PATH. No authoritative quality approval or reservation claim is
  made. Earlier direct Cargo invocations must not be treated as a DSR substitute.
- `git diff --check` passed during checkpoint preparation. Fresh independent review,
  reachability checks, UBS, formatting, Clippy, integration/conformance lanes, and
  authoritative DSR quality remain outstanding. No release has been produced.

### Session 2026-11-10 — two gaps closed end-to-end (non-authoritative evidence)

Two Phase 0A rows now have a real consumer, each in its own commit on
`issue/main-12j9w`. Evidence is pinned-nightly Cargo diagnostics only: **`dsr` is not
installed on this machine**, so nothing here is quality approval. (The claim recorded
here that no test EXECUTED because the lib-test target does not compile was true at the
time and has since been fixed — see the 2026-11-11 session below.)

- **Gap 2.3 MCP settings slot — consumed** (`c0ca9edcf`). The slot previously had no
  reader outside `src/config.rs`, so every server without a per-entry `timeout`
  silently got the compiled-in 30s default. `McpManager::timeout_for` is now the
  single precedence point (entry `timeout` > `mcp.default_timeout_ms` > compiled
  default) and replaces the old `ServerEntry::timeout` on every request path:
  initialize, `ensure_ready`, tool-call preparation, catalog refresh, context
  requests. `Config::mcp_default_timeout_ms` is the one accessor; the four
  construction sites chain a setter, so `new`/`bootstrap` signatures are unchanged.
- **Gap 5.1 prompt guidance — consumed** (`74fa82820`). `promptSnippet`/`promptGuidelines`
  were forwarded by the bridge and read by nothing. `Tool` gained `prompt_snippet`/
  `prompt_guidelines` with neutral defaults, both extension wrappers delegate, and
  `build_context` renders an "Extension Tool Guidance" block cached on the registry
  generation. Guidance is collected only for tools that reach the schema and appends
  to an existing prompt only, so an unpromoted tool is never advertised and a session
  with no system prompt does not acquire one.
- **Still unconsumed, deliberately** — `hashline.replace_text` (ask **A6** is open on how
  far to wire them; `hashline.grep` was subsequently wired — see the 2026-11-11 session);
  and the plan-mode classifier `plan_mode_classes` is still called only by its own tests,
  so gaps 3.1/3.2 remain open. The mode gate itself works at tool-effect level
  (`allows_effects` blocks write/append/process under Planning); the classifier-vs-effect
  redundancy is recorded under Validation below rather than wired.

### Validation added this session (and its limits)

- `cargo check --locked --lib` exit 0 on the pinned nightly.
- `cargo check --locked --all-targets --keep-going` error set is **identical to HEAD**
  (22 errors both; an empty diff between the sorted sets). HEAD baseline measured by
  stashing this work in the same target directory, so 22 is pre-existing, not caused
  by these commits. The lib-test target remains blocked by that baseline, so the two
  new tests cannot execute yet and **no test pass is claimed**. **Superseded 2026-11-11:**
  those 22 errors are resolved and the tests execute.
- Added lines are `rustfmt`-clean; the pre-existing diff in those files is untouched.
- `scripts/check_module_reachability.py`: 152 declared, 149 reachable, 3 allowlisted,
  0 unreachable.
- The earlier `bisect3` stub is gone: model-backed workspace review was restored in
  `772e8275a` with cancellation and the privacy check intact.
- Not yet run: Clippy, UBS, conformance, integration, and authoritative DSR quality.

### Session 2026-11-11 — lib-test target unblocked, origin/main merged, docs corrected

All claims below are measured on `issue/main-12j9w` at `c0d7fcf7c` with the pinned
nightly (`nightly-2026-08-31`), and are Cargo evidence only — `dsr` remains uninstalled,
so nothing here is quality approval.

- **Lib-test target compiles.** The 22 pre-existing baseline errors (FIFO helpers,
  `LowerHex` on bitptr arrays, stale test-side APIs, LSP URI-vs-PathBuf keys, the
  request-handler type) are resolved by `6a6e28dbe`. `cargo check --locked --all-targets
  --keep-going` reports **0 error sites**; module reachability is 152 declared / 149
  reachable / 3 allowlisted / 0 unreachable.
- **Tests execute, but the suite is not green.** Two full `cargo test --locked --lib`
  runs (default threads, `PI_*` env unset so the suite does not measure this agent's own
  session): run 1 logged 2986 ok / 78 FAILED, run 2 logged 3024 ok / 38 FAILED. Neither
  printed a `test result` line — the test binary aborts with `SIGTRAP` partway, so
  neither count is a clean total and the two runs disagree: 35 tests failed in BOTH, 43
  only in run 1, 3 only in run 2. `app::tests` (42 of run 1's failures) passes 125/125
  under `--test-threads=1`, so those are concurrency artifacts rather than defects. The
  set that fails in both runs is concentrated in `browser::session::tests::native*` (13),
  `eval::js_kernel::modules*` (10), `debug::` (5), `computer::native::macos::tests` (2),
  `agent_hub::ipc::results::tests` (1), and `acp::recovery_tests` (1). The SIGTRAP abort
  is itself an open defect. The Phase 0A areas themselves pass: `mcp::manager` 179/179,
  `extensions::` 909/909, `review::` 59/59, `advisor::` 30/30, `hashline` 30/30,
  `lsp::jsonrpc` 48/48, `app::tests` 125/125 single-threaded. Separately
  `lsp::client::workspace` reports 9/33 failures on a 5s `test/frames` timeout even in
  isolation.
- **`origin/main` is merged** (`c0d7fcf7c`), 298 files. Eleven conflicts were resolved by
  semantic currency rather than by branch: the owned-signal review/advisor path
  (`abort.cloned()`, `review_prepared_owned`) and the `Message::ToolResult(Arc<..>)` +
  `spawn_blocking` forms are the ones that compile; `origin/main`'s variants do not.
  Note that `origin/main`'s own lib-test target does not compile (74 errors), so there is
  no green upstream baseline to compare against.
- **Gap 6.1 `hashline.grep` is wired and executing** (`d1431abd9`): the settings default
  tags `read` and `grep` output without a per-call flag, with round-trip tests.
  `hashline.replace_text` remains unwired (dead accessor) pending ask A6.
- **Gaps 3.1/3.2 remain open.** `plan_mode_classes` (`src/bash_mediation.rs:436`) is still
  called only by its own tests.
- **Cleanup:** every branch that existed (`diag/main-p0a-baseline`, the scratch
  tree-wide-rustfmt branch) is now an ancestor of `HEAD` or verified superseded; the
  scratch tip is kept as tag `fork-scratch-superseded-81413176d`, and its only unique
  content was stale claims about the review path and the pre-owned-signal review code.
  Baseline-reproduction worktrees were removed. No file was deleted (Rule 1).

### Resume order (updated 2026-11-11, second pass — supersedes the section above)

1. **Fix the RCH transport so DSR can actually run.** Every compile/check/clippy/test lane
   refuses with exit 103: `RCH_REQUIRE_REMOTE=1` plus a daemonless host — no daemon socket
   at `~/Library/Caches/rch/rch.sock`, `workers.toml` still holds the placeholder
   `192.168.1.100/ubuntu` worker, and the canonical root `/data/projects` does not exist on
   this darwin host (RCH suggests `[path_topology] canonical_root` or
   `RCH_CANONICAL_PROJECT_ROOT`). Tracked as `bd-rch-dsr-remote-refusal-hcjgg`. Until a
   lane executes, `dsr quality` cannot produce an approval claim; the two checks that
   *did* execute (`installer_regression.sh`, `check_module_reachability.py`) passed.
2. **Fix the lib-test abort — it is heap corruption in QuickJS, not 35 flaky tests**
   (`bd-p0a-sigtrap-4pqc0`). With `PI_*` scrubbed and `RUST_MIN_STACK=16777216`, the
   process dies mid-suite on the `eval-js-kernel` thread at the
   `eval::judgment::background` boundary with no libtest tally; macOS
   DiagnosticReports show `EXC_BREAKPOINT` in `_xzm_xzone_malloc_freelist_outlined <-
   js_def_calloc <- js_calloc_rt <- js_mallocz <- js_create_function <-
   __JS_EvalInternal <- rquickjs `Ctx::eval_raw` <-
   `eval::js_kernel::async_host::AsyncHost::install` <- `JsKernel::spawn_in`
   (rquickjs 0.12.2). Consequently the earlier ~35-failure list is a **crash-cutoff
   artifact**: `app::tests` passes 125/125 and `eval::judgment::background` passes 24/24
   in isolation. Needs a dedicated reproducer around kernel teardown/realm lifetime.
3. **Fix the nonblocking-fixture reads.** Accepted sockets inherit the listener's
   nonblocking flag, so `set_read_timeout` never applies on macOS and fixtures fail with
   `WouldBlock` (os error 35). `tests/debug_attach.rs` is fixed here
   (`set_nonblocking(false)` + 30 s patience, `check_fixture_read_patience.py` exit 0,
   120/120 green); `src/debug/dap/connect.rs:196` and
   `src/browser/session/tests/native.rs:75` still need the same treatment.
4. **Fix the module-authority defect.**
   `eval::js_kernel::modules::tests::admission_checks_the_active_owner_before_any_file_work
   ` fails when run alone (`--exact`, `--test-threads=1`): `resolve_path("./missing.js")`
   after a second `begin()` returns no `DENIED`. Real logic defect, unrelated to the crash.
5. Resolve ask A6, then wire or remove `hashline.replace_text`
   (`bd-p0a-hashline-replace-text-ej6bm`).
6. Decide gaps 3.1/3.2: route `plan_mode_classes` into the bash path for per-command
   read-only messaging, or record why tool-effect-level blocking is sufficient and retire
   the classifier (`bd-p0a-plan-mode-classes-ppfs1`).
7. Fresh review of the complete Phase 0A diff (`bd-p0a-acceptance-y2rb6`), then a green
   `dsr quality --tool pi_agent_rust`, then Phase 1 presentation (S4 renderer must precede
   distill entry rendering and crew panel UI).

> Correction to item 1 of the previous version: `dsr` (0.2.3), `br`, `ubs`, `rch`, and `am`
> ARE on PATH on this machine; the claim that they were absent is stale. The blocker is the
> RCH remote-only refusal, not a missing `dsr` binary.

### Resume order — superseded by the 2026-11-10 section above

Retained as the checkpoint-time record; items 1 and 2 are complete (the `bisect3`
stub was restored in `772e8275a`, and MCP timeout propagation landed in `c0ca9edcf`).

1. Confirm prior crew workers are stopped before editing their files; preserve all
   unrelated work. Inspect the actual diff rather than trusting prior crew summaries.
2. Restore the real model-review path and preserve cancellation. Review the LSP
   edits and the settings consumers, especially MCP timeout propagation.
3. Obtain the DSR entry point and run the authoritative recipe. Repair the actual
   remaining failures without deleting tests, weakening gates, or guessing a new
   baseline. Keep Phase 0A open until its tests execute successfully.
4. Obtain fresh review of the complete Phase 0A diff and compile repairs, then make
   an accepted implementation commit. Only afterward start Phase 1 presentation.
