# Fork scope of record (2026-11-28; updated 2026-12-23) - supersedes historical notes below
>
> The owner's direction is the specification, not the inherited feature set: a compiled Rust
> Pi that is measurably faster and lighter than the owner's TypeScript setup on daily
> workflows, with only selected plugin-inspired behaviors built in as native features -
> no generic third-party plugin system. The named near-term behaviors are hash-anchored
> editing and lossless context folding. The executable-source cutover has landed;
> separately instantiated extension SDK APIs remain outside this milestone. No
> performance, removal acceptance, or validation result is complete without the
> measurement, landed commit, or gate evidence named inline.
>
> Two things follow from that, and they override the port-all-15 mandate recorded below:
> 1. **A capability is not kept because it exists.** Existing code, tests, beads, or upstream
>    commits are evidence of inheritance, not evidence of requirement. A feature with no
>    owner-facing acceptance criteria is a retire candidate, not a fix candidate.
> 2. **A failing test does not license new architecture.** If a test fails because an
>    unrequested feature is broken, the honest outcome is to retire the feature and its
>    tests together - never to weaken a safety mechanism or add shipped machinery to keep
>    an inherited design alive.

**Current focus: repository cleanup and rebranding.** The Pi-Bolt performance
push is complete. See [performance maintenance and future priorities](IMPLEMENTATION_PLAN.md#performance-maintenance-and-future-priorities)
for when to revisit optimization and what to consider after cleanup.

## Saved workflow checkpoint — 2026-12-27

[Try the preview](#try-the-development-binary-without-changing-your-usual-pi).
The optimized development build reached an editable prompt in 59 ms and used
41.2 MiB at idle (TypeScript Pi 1.8.0: 295 ms and 147.2 MiB). Rust showed the
edit reply sooner in seven of ten terminal pairs, but direct RPC reached idle
**later** in all ten pairs. With 20 long Rust sessions using exact counts,
default packed BPE cut the combined physical footprint from 1,749 to 902 MiB.
These are different workloads on one Mac, not live inference or the current
TypeScript launcher. [Method and limitations](long-session-performance.md#saved-workflow-refresh--bd-dc2o0).

## Previous development checkpoint — 2026-12-23

The local `target/release/pi` from `fd6bc5e15` was 43,723,360 bytes, SHA-256
`c371c1b463016ce4cdc8477b5fb1d9b6908ea4cfe7f61fe029c06bd3964bfbb7`.
The full local gate passed all seven lanes (45,423 Rust tests passed, zero
failed, 34 ignored). This is a development binary, not a distribution build.

**Orca Codex sign-in (macOS, opt-in).** To use the managed host account
without Pi `/login`, run this from the checkout with your normal `HOME`.
The temporary-home preview below intentionally cannot see those credentials.

```sh
PI_ORCA_CODEX=1 PI_CODING_AGENT_DIR="$HOME/.pi-rust-preview" \
  ./target/release/pi --no-migrations --provider openai-codex --model gpt-5.5
```

Pi checks the selected host account on each native request. It does not
manage refresh or implement Orca's per-chat limit switching. See
[setup and limitations](../providers.md#use-the-orca-hosts-codex-account-macos-cli-opt-in).
The CLI metadata shape and synthetic credential flow were checked, not a
live authenticated turn.

**FTUI status.** On ordinary paths, status updates now sum assistant usage
and find the last prompt size without rebuilding either transcript. Rewinds,
compactions and folds still use model replay for the last prompt. In eight
alternating-order samples on 4,000 synthetic entries, median computation time
fell from 1.216 ms to 0.036 ms. This is a Rust test-profile microbenchmark
(`status_usage_fold_long_history_comparison`), not a rendered frame, full
turn or TypeScript comparison.

### Previous picker and save measurements — `796cdd353`

**Session picker.** FTUI `/resume` and `/r` honor `--session-dir`. Without
that override they now follow the active session's storage directory,
including one inferred from `--session PATH`. The picker queries indexed
sessions for the current workspace. It does not scan loose files or create
a new database beside an unindexed file. Deletion uses the active index.

**Where saves spend time.** In five traced runs of eight repeat saves each,
the median repeat index update took 12.71 ms. The commit took 5.40 ms,
schema setup 1.08 ms and the row write 0.67 ms. Commit includes the full
WAL sync, which remains enabled. Five separate untraced runs measured
24.13 ms per repeat save (median of run medians). These are Rust-only
diagnostics, not a speedup or a new comparison with TypeScript. See the
private `index-apply-yQlejLFr/RESULTS.md` for raw data and method.

### Previous index measurements — `28c5d77af`

**No measured save speedup.** In 20 alternating Rust-only pairs with two
additional saves, median first save was 57.6 ms before and 58.7 ms after.
In ten pairs with 64 additional saves, it was 58.5 and 57.4 ms. Median times
for the repeated saves in the longer runs were 24.1 and 24.4 ms. The sum of
save and query times was lower on the new build in 7/20 and 3/10 pairs.
`session_workload_bench --mode index --append N` checks two current rows
after the saves. It does not time an empty lookup or the rendered picker.
See the private `cold-index-HBcTHoe0/RESULTS.md` for traces and methodology.

### Previous saved RPC comparison — 2026-12-22

These pairs used `f3ec910ea` (43,706,752 bytes, SHA-256
`83a267abe7412c54a2fe4dae93ffd37d924dd243955ac2ac6da2cb0a6c633e2f`),
not the current preview.

**Saved direct RPC.** Rust returned the first resumed text sooner in 7 of 10
pairs. TypeScript Pi 1.8.0 reached idle sooner on both turns in all ten.
Medians on one arm64 Mac, using the [offline replay](headless-rpc-benchmark.md)
with fresh temporary caches, alternating order and the usual 11 TS extensions:

| Metric | Rust | TypeScript |
| --- | ---: | ---: |
| Launch to RPC ready | 43.3 ms | 1,650.9 ms |
| Edit prompt to observed idle | 88.2 ms | 53.5 ms |
| Restart to restored history | 38.6 ms | 295.7 ms |
| Resumed prompt to first text | 22.4 ms | 24.4 ms |
| Resumed prompt to observed idle | 37.6 ms | 26.3 ms |
| CPU through both exits | 239.3 ms | 3,035.4 ms |
| Sampled peak RSS | 59.7 MiB | 440.3 MiB |

Rust now saves branch defaults with the initial selection, so reopening a new
session no longer forces a header rewrite. Three traced resumes all appended;
median input flush was 16.6 ms, previously 22.2 ms. RPC also checks ordinary
histories against the compaction threshold before cloning the transcript.
The first post-turn poll saw finalization in progress on 0/10 resumes, down
from 7/10. The previous median to idle (53.7 ms) included a client polling
delay, so the entire reduction is not server time. These are separate series,
not randomized comparisons between Rust builds. No interactive or real-provider
result follows from this RPC comparison.

Both clients restored history. The frozen TypeScript session writer uses
synchronous writes without an explicit disk flush on this path. Rust waits for
session and index syncs. The benchmark checks outcomes, not crash equivalence.
See the private `saved-rpc-CXt1ozQJ/RESULTS.md` in the archive below.

### Earlier index optimization — 2026-12-22

Rust measured 88.6 ms for edits and 53.7 ms on resume after the index patch,
compared with 103.0 and 71.8 ms before it.

Index upserts now sync each commit to the write-ahead log (WAL) rather than
checkpointing the database at every close. Other index operations and automatic
checkpoints still do that work. Session file syncs are unchanged. In three
separate diagnostic runs per build, median edit-end index time fell from 15.6
to 6.2 ms. An independent SQLite reader checked all 15 candidate index copies
with their WALs against the saved sessions. This was not a power-loss test.

Private report and raw data: `/Users/nathanielheitsch/orca/archives/pi_agent_rust/`
under `persistence-candidate-6y44xw8H/RESULTS.md` and `persistence-rpc-I4go8LQ0/`.

## Previous interactive and RPC checkpoint — 2026-12-21

The default-feature local `target/release/pi` from `2eae90df9` is 43,690,128 bytes,
SHA-256 `79f1fbc3f84e0bcef5c390377e9f22caae69ba72994b95c8235a8ee3c08eb868`.
This is not a distribution build. The full local gate passed all seven lanes
on that source with the RPC benchmark correction: 45,403 passed, zero failed,
33 ignored. The previously timed-out real-pipe test passed in this run.

**Interactive offline replay.** Both clients read once, used returned anchors
for two edits, produced identical file bytes, quit, restored the conversation
and answered a fresh prompt. The table reports medians from ten alternating
pairs on one arm64 Mac, excluding qualification and warm-up. Pi 1.8.0 used
the usual 11-extension configuration and warmed Node/jiti caches.

| Interactive metric | Rust | TypeScript | Rust lower |
| --- | ---: | ---: | ---: |
| Start to editable prompt | 101.2 ms | 300.8 ms | 10/10 |
| Restart to editable prompt | 119.6 ms | 299.7 ms | 10/10 |
| Idle RSS after five seconds | 46.8 MiB | 147.1 MiB | 10/10 |
| Sampled peak RSS | 49.3 MiB | 171.9 MiB | 10/10 |
| CPU through both exits | 271.1 ms | 1,071.5 ms | 10/10 |
| Enter to visible edit reply | 95.4 ms | 102.2 ms | 8/10 |
| Enter to visible resumed reply | 46.5 ms | 54.0 ms | 8/10 |

Editable means a random insertion rendered with terminal echo off, not that
every extension had loaded. RSS samples about 100 ms apart can miss spikes.
Process-family sampling observed only the client; fork was denied. CPU sums
root user and system time from `wait4`. These small turn differences do not
establish a general speedup or isolate the effect of the FTUI wake change.

**[Direct RPC](headless-rpc-benchmark.md)** used fresh temporary caches per
pair and different completion criteria. Rust started faster and used less CPU
and memory in all ten pairs, but TypeScript finished both turns sooner in all
ten. Median prompt-to-idle was 101.5 vs 52.9 ms for edits and 75.5 vs 26.1 ms
on resume (Rust vs TypeScript). Neither test measures real provider latency,
Orca startup, long-context folding or every plugin behavior.

Private reports, raw samples, source identities and reproduction instructions
under `/Users/nathanielheitsch/orca/archives/pi_agent_rust/`:

- `native-wake-pty-20261221-OOGev5Wb/RESULTS.md` (interactive)
- `rpc-notices-20261221-58EqEtXx/RESULTS.md` (RPC; see also `gate/` and `LATENCY_CORRECTION.md`)

### Historical development checkpoint — 2026-12-17

Native defaults and shared-configuration support are committed in `fda44f88c`.
The owner has opened the preview; isolated startup checks also passed for quiet
startup, all 11 Crew themes, model-store discovery and verbose diagnostics.
That preview was 43,623,520 bytes, SHA-256
`59ca707866f6a34a202a2fb051dd8b98a2214e8ef6474a177f440e0368b527d0`.
It predates only the redundant-reference correction in the classic model switch.
It is a local development artifact, not a release.

An earlier source-matched build completed offline read/edit/edit/resume
qualification and ten alternating measured pairs against Pi 1.8.0 with 11
extensions. Median editable startup was 89.2 vs 301.8 ms; idle RSS was 46.9
vs 147.4 MiB. Rust's edit turn was slower: 225.0 vs 101.8 ms.
These are warmed-cache replay results on one Mac, not inference or universal
speedup claims, and they do not measure the newer shared-configuration build.
Private method, raw results and build identities:
`/Users/nathanielheitsch/orca/archives/pi_agent_rust/native-defaults-20261217T132359Z-BmrNm4/RESULTS.md`.

The full local gate at that point was not green: its Clippy lane captured a redundant
reference before correction, and a real-pipe LSP test timed out at
`src/lsp/jsonrpc/outbound.rs:1486`. New configuration tests passed.
Preview evidence and the continuing full-gate log:
`/Users/nathanielheitsch/orca/archives/pi_agent_rust/config-startup-8rzRmi6b/RESULTS.md`.
The dated checkpoints below preserve earlier findings, not current blockers
or permission to rerun consumed probes.

## Near-term priorities

1. **Workflow benchmark** — use the [latest external TypeScript Pi release](headless-rpc-benchmark.md#select-the-external-pi-release)
   with the owner's usual configuration for both terminal and RPC comparisons.
   Verify equivalent results on the same task; report time to usable prompt,
   idle and peak memory, and CPU time. Never use a checkout copy as the baseline.
2. **No plugin host** — the target binary neither discovers nor runs third-party Pi
   extensions, including through an explicit CLI flag. Native tools, MCP, skills, prompts,
   and themes must still work. The source cutover is landed in `7ce2a6b69`; its
   named native MCP probe now passes, independently of the default quality gate.
3. **Anchored edits** — read a file, edit using its anchors, then edit again using the
   returned anchors. Fresh-tag chaining, exact bytes, and stale-tag rejection passed
   the native tests and full gate at `7ce2a6b69` (`bd-t2xdz`); the offline paired
   edit/resume workflow subsequently qualified as recorded above.
4. **Lossless fold acceptance** — the v4 implementation and functional coverage have
   landed through `7ce2a6b69`. Projection, policy-off resume, help/completion, and v3
   recovery follow-ups (`bd-fnr9n`, `bd-ypckp`, `bd-3ndcr`, `bd-8ke1x`) closed on
   named passing tests and the full gate. Keep umbrella `bd-wbg2d` open while
   `bd-wiw80` remains unresolved; do not infer memoization or performance completion.

### Historical quality checkpoint — 2026-12-14

`7ce2a6b699584c4ef3848a99b90fe8dc328e0970` has exactly the validated tree
`1d8c3a3e03375532dbb8314832ef42f84fd5418c`. The authoritative
`scripts/verify_local.sh --json` run passed all seven lanes: 45,282 tests passed,
zero failed, 33 ignored. Raw logs and pre/post source identities are retained at
`/tmp/pi-eager-loop-fastfull-task_efd21884a6c0-Aoktjh/report.md`.
The separately feature-gated native MCP executable round-trip also passed on
that exact source: feature Clippy exited 0 and the named test passed 1/1.
Raw output and reviewed source oracle are retained at
`/tmp/pi-native-mcp-acceptance-task_9323a6b4db7a/actual-run-2/`. Its scratch
reporter's outer exit 1 was a regex false negative and remains recorded; successful
provider bodies were asserted in memory, not captured to disk.

The initial default-feature local `--release` build retained symbols after a
pinned LLVM strip-tool RPATH failure (74,164,848 bytes, SHA-256
`ffe1a6e34ee6c3b4caaebb18528adc5d109fbdd17e2ddcab0477424ba0c00d92`).
It is preserved in `/tmp/pi-release-rebuild-task_c8a4c60f0ad8/`.
A controlled rebuild of the same source, features, and release profile used only
a child-process LLVM loader path; no shared toolchain files changed.
The 2026-12-14 `target/release/pi` was arm64, 43,623,488 bytes, SHA-256
`1d400573e8e5d5f0adf54f97d75f33aef907ffed0491da49596ee16d6991c2a6`.
Static inspection confirms zero local symbols, with 290 symbol-table entries
remaining. Two build-script strip warnings remain; their cached/live origin is
unproven. `bd-q2o1e` stays open for the packaging defect. The rebuild itself
did not exercise the CLI; subsequent `--version` and `doctor` checks are not
evidence of an editable prompt or a successful turn.
Provenance and the exact build-only workaround:
`/tmp/pi-release-rebuild-task_c8a4c60f0ad8/report.md`.
This is build maintenance, not a relative size/performance win or shipping-budget result.

None of these receipts is release publication, live replay qualification,
verified benchmark isolation, or relative-performance evidence. Pi 1.8.0 was
the comparison payload at that checkpoint only.

## Try the development binary without changing your usual Pi

From this checkout in a terminal, use a scratch project and a separate profile.
The function below gives the child a temporary home so it won't auto-detect
credentials in your usual `~/.codex` or `~/.claude`. The preview profile and
sessions persist in `~/.pi-rust-preview` under your **normal** home. The clean
environment drops inherited `PI_PROVIDER`, `PI_MODEL`, keys and proxy settings.
This is **not a sandbox or a benchmark**.

```sh
rust_pi="$PWD/target/release/pi"
preview_pi() {
  env -i HOME="${preview_home:?}" PATH="$PATH" TERM="${TERM:-xterm-256color}" \
    PI_CODING_AGENT_DIR="$HOME/.pi-rust-preview" PI_SKIP_VERSION_CHECK=1 \
    "$rust_pi" --no-migrations --no-mcp --no-context-files --no-skills \
    --no-prompt-templates --no-themes "$@"
}
preview_home=$(mktemp -d "${TMPDIR:-/tmp}/home.XXXXXXXX") &&
  scratch=$(mktemp -d "${TMPDIR:-/tmp}/project.XXXXXXXX") &&
  cd "$scratch" && preview_pi --version
```

If that prints the Rust version, run `preview_pi` to try the editor. A fresh
profile can open the UI without a configured login. Don't assume that the
displayed model is usable. To exit without sending a prompt, press Ctrl+C
twice quickly. For provider setup, choose a provider explicitly, for example
`preview_pi --provider openai-codex`. At the setup menu, type `q` to cancel.
Do not copy your existing auth file.
**API key entry is visible in the terminal.** Logging in and sending prompts
can contact a provider and incur charges.

For a custom provider, [configure](../models.md) `~/.pi-rust-preview/models.json`, then run
`preview_pi --provider PROVIDER --model MODEL_ID`. Use the key under `providers`
and the exact `id` from that provider's `models` array. `preview_pi --list-models`
only displays the available offline catalog, which may be cached. It can exit
successfully with no matches; it doesn't validate a custom ID, credentials or
connectivity.

For a manual check, ask for a small edit to a disposable text file. Inspect the
file and the tool results, quit, then run `preview_pi --continue` in the same
directory and check the restored conversation. Lossless folding is opt-in:
before creating a new session, set `"compaction": {"policy": "lossless-fold"}`
in the preview profile's `settings.json`. Use `/unfold` to restore an active
fold; a short session may have nothing to fold.

## In scope (native, first-class)

| Capability | Status | Anchor / note |
|---|---|---|
| Hash-anchored read + edit | fresh returned-tag chaining and paired edit/resume verified | `7ce2a6b69`, `bd-t2xdz`; `hashline_edit` remains an essential native tool |
| Lossless context folding | functional coverage and gate passed; umbrella still open | v4 work from `c66998b90` through `7ce2a6b69`; remaining `bd-wbg2d` / `bd-wiw80` are not closed by UI card collapse or the default gate |
| AST structural search/edit | native; carries no prompt guidance yet | `src/ast_tools.rs`; small gap |
| MCP servers | native, independent of plugin hosting | `src/mcp.rs`, `src/mcp/`; owner runs MCP (`~/.pi/agent/mcp.json`) |
| Skills, prompts, themes | native loaders, distinct from plugin hosting | `src/resources.rs`, `src/skills_managed.rs` |
| Providers, sessions, persistence, TUI, RPC/JSON/ACP | core product | unchanged |

## Out of scope

The 2026-11-28 scope reset selected native behaviors, not packages. An installed
or configured package is not a requirement. These omissions are intentional
(`bd-irs7t`); the historical porting plan below does not put them back in scope.

| Not part of the executable | What that means |
| --- | --- |
| Generic third-party plugin hosting | No discovery, `--extension` flags, hostcalls for plugins or marketplace. Embedders can still opt in through the [Rust SDK](../sdk.md). |
| Bundled TypeScript extensions | The earlier “C” option is retired. Skills, prompts and themes load as declarative resources. |
| `pi-crew` | Team orchestration lives outside this repository. |
| `pi-cross-session` | No peer messaging channel between Pi sessions. |
| Advisor council | No bundled multi-model advisory workflow. |
| `pi-extensions-i18n` | No extension translation catalogs. |
| `pi-extensions-tool-display` | The native UI renders tool results without the extension display protocol. |
| `pi-distill` | No extension-specific transcript renderer. |
| `pi-model-request` | Native providers do not require the extension request wrapper. |
| Web-search provider breadth | Native web search does not aim to reproduce the entire provider catalog. |
| Browser doctor and Electron hosting | The native browser tool is separate from the extension’s diagnostics and Electron integration. |

The executable cutover (`bd-t0nur`, `bd-s9d4g`) was verified with the local gate
and a separate native MCP probe. It did not remove QuickJS from the `eval` tool.

**Structured queries in `read`.** Commit `fc1e1cb3a` retired embedded jq and
SQLite query execution (`bd-9hsvm`, `bd-ryy6r`, `bd-50f9n`). The old worker
sources remain on disk but are not compiled. Explicit query selectors return
`READ_QUERY_RETIRED`; ordinary file, document and hash-anchored reads still work.
This change does not affect SQLite session persistence. See the
[read documentation](../tools/read-documents.md).

## Method for everything below this line

The sections below are the original 2026 reconnaissance and remain useful as a description of
*what exists*, not of *what is wanted*. Where they conflict with this section, this section wins.
Registry/tier coupling, module-reachability, and `scripts/verify_local.sh` remain the quality
authority; `dsr`/`rch` references below are historical and non-authoritative.

---

# [Superseded history — not a live assignment] Fork plan: hardbake the user's TS pi extensions into the Rust port

> Everything from this line down is the historical 2026-10/11 port-all-15 plan, kept as a
> record of what was considered. No row, phase, or checklist below is current work; the
> live scope is "Fork scope of record" at the top of this file, plus the near-term
> priorities and owner decisions named there.

> **Current status (2026-11-11, historical):** Phase 0A is partially landed and not quality-approved.
> Two gaps are closed end-to-end (`c0ca9edcf` MCP settings timeout, `74fa82820` extension
> prompt guidance, corrected by `2eca5767f`); `hashline.grep` is wired and executing
> (`d1431abd9`), `hashline.replace_text` and the plan-mode gaps remain open.
> See [branch progress and resume notes](IMPLEMENTATION_PLAN.md#6-branch-checkpoint--incomplete-implementation).
> The model-review stub was removed in `772e8275a`. The lib-test target now compiles
> (`6a6e28dbe`) and tests execute; `origin/main` was merged in (`c0d7fcf7c`). `dsr` 0.2.3
> IS installed (`~/.local/bin/dsr`) — that earlier claim was stale — but no authoritative
> quality approval exists yet: its compile/check/clippy/test lanes all refuse with exit 103
> because the recipe sets `RCH_REQUIRE_REMOTE=1` on a host with no RCH daemon, a placeholder
> worker, and no `/data/projects` canonical root (`bd-rch-dsr-remote-refusal-hcjgg`). The
> lib-test abort is now diagnosed as QuickJS heap corruption on the `eval-js-kernel` thread
> rather than ~35 flaky tests (`bd-p0a-sigtrap-4pqc0`); the failure list was a crash-cutoff
> artifact.
> The A/B/C options below are historical exploration: the plan of record at that time was to
> port all fifteen extensions to native Rust without dropping capabilities. That mandate was
> superseded by the 2026-11-28 scope reset at the top of this file; the fifteen-port framing
> is preserved here as history only.

## Why this fork exists

The upstream Rust port is not a drop-in for TypeScript Pi, and it should not become one
(`AGENTS.md` — "Product Direction: OMP-Inspired, Not a Legacy Pi Drop-In"). What we actually want
is narrower: the fifteen extensions this machine runs should keep working, but as first-class
parts of the Rust binary rather than as third-party JS bolted on at runtime.

"Hardbake" therefore means, per extension, one of three things:

| | Verdict | Meaning in this fork |
|--|--|--|
| **A** | already native | delete the extension from the bundle; the Rust module already provides the behavior. Verify the anchor before claiming it. |
| **B** | port to Rust | the capability is product-central and the surface is small enough that a native module is cheaper to maintain than a JS runtime dependency. |
| **C** | keep as bundled TS | the surface is large or host-coupled; ship it on the existing QuickJS PiJS bridge (`src/extensions_js.rs`) and pin the capability policy it needs. |

Feasibility decides the verdict, not topical overlap: if the extension needs a host module the
runtime stubs (`docs/extension-compatibility-matrix.md`), it cannot be C.

## Decision table (15 extensions + 1 skill)

| Extension | Verdict | Rationale (one line) |
|---|---|---|
| pi-hashline-edit | **A** | `hashline_edit` is an essential built-in (`src/xdev.rs:67` in `ESSENTIAL_DEFAULTS`, `src/tools.rs:5709`). |
| pi-plan-mode | **A** | `submit_plan` is essential (`src/xdev.rs:74`) and plan settings are native (`src/config.rs:93`, `src/plan.rs`). Planning blocks mutations at tool-effect level (`PlanState::allows_effects` rejects write/append/process under `Planning`/`PendingApproval`), so the mode is enforced; what is NOT wired is per-command bash read-only filtering — `plan_mode_classes` (`src/bash_mediation.rs:436`) is called only by its own tests, so gaps 3.1/3.2 stay open. |
| pi-ast-grep | **A** | Native `ast_grep`/`ast_edit` sit in the discoverable tier (`pub mod ast_tools`, `src/lib.rs:105`; `src/tools.rs:5696-5697`). The bridge now forwards `promptSnippet`/`promptGuidelines` and they reach the system prompt (`74fa82820`, `2eca5767f`), so dropping the TS extension no longer costs that guidance — but the native tools carry no snippet of their own yet, so the guidance text itself still needs porting. |
| pi-agent-browser-native | **A** | Native CDP browser: `pub mod browser` (`src/lib.rs:113`), `BrowserSnapshot` + `BrowserElementRef{ref_id,tag,role,text,selector}` (`src/browser.rs:39-54`), `browser` in `KNOWN_TOOL_NAMES` (`src/tools.rs:5699`), settings at `src/config.rs:105`. Gap: its `doctor`/config CLIs and Electron paths have no Rust equivalent. |
| pi-mcp-adapter | **A** | Native `pub mod mcp` + `src/mcp.rs`, tracked in `docs/mcp-progress.md`. Its OAuth keyring (`@napi-rs/keyring`) and `unix-socket-transport.ts` cannot run in the sandbox anyway, so C is the weaker option. |
| pi-web-access | **A** | `web_search` is essential (`src/xdev.rs:73`); URL reads are native (`src/url_read.rs`, `src/url_router.rs`, `src/web_remote.rs`). Accepting the loss of the 27 search providers named in its description is the cheaper trade than carrying a `linkedom` load failure (`docs/extension-catalog.json:5970` vs the DOM stub claim at `docs/extension-compatibility-matrix.md:157`). |
| pi-subagents | **B** | Native opt-in `subagent` exists (`src/xdev.rs:82`, `OPT_IN_ONLY`; `src/subagents.rs`), but it does not reproduce the tool-grant model: the extension keys on `registerTool({exposure:"hidden"|"direct"})`, and the Rust `registerTool` validator accepts only `name`/`description`/`parameters`/`label`/`execute`. Port the grant semantics. |
| pi-crew | **B** | Team/work-graph/worktree/lease machinery has no Rust equivalent; `src/agent_hub.rs`, `src/hub.rs`, `src/worktree_iso.rs`, `src/validation_broker.rs` are adjacent, not equivalent. Its broker IPC is also blocked by the `node:net` stub (`docs/extension-compatibility-matrix.md:29`). |
| pi-fold | **B** | Overlaps `src/compaction.rs` / `src/compaction_snap.rs` / `src/compaction_worker.rs` (`src/lib.rs:123-127`), but lossless oldest-context-only folding is a different contract — extend the native compactor rather than keep a JS fold pass. |
| pi-cross-session | **B** | Registered tools `list_pi`/`send_pi_message`/`peer_goal` ride a Unix-socket IPC that cannot load: `node:net` is Stub and `createServer` throws (`docs/extension-compatibility-matrix.md:29`). A Rust session-to-session channel is the only honest option. |
| pi-extensions-tool-display | **B** | Its job — rendering tool results — belongs to the Rust renderers (`src/tui.rs`, rich_rust); keeping it also drags `pi-extensions-i18n` in through its `pi.extensions` sibling path. |
| pi-advisor-flow | **C** | Self-contained bun-built bundle (`pi.extensions: ["./dist/index.js"]`), no Node transport; completions go through the supported `pi-ai` host bridge (`completeSimple`/`streamSimple`, matrix `:196`/`:198`). |
| pi-distill | **C** | Needs session entry types + message renderers, both present in the extension layer (`pi.events("registerMessageRenderer")`, `docs/extension-architecture.md:177`; `ExtensionUiRequest` channel). Its `pi.extensions` also bundles i18n + tool-display — if tool-display lands as B, re-test pi-distill against the native renderer before shipping. |
| pi-extensions-i18n | **C** | Pure JS + JSON catalogs, runtime-neutral; the substrate pi-distill and tool-display need. |
| pi-model-request | **C** | Thin wrapper over the `pi-ai` SDK surface the bridge already hosts. Rust equivalents exist (`src/auth.rs`, `src/providers/`), but the extension is the smaller change until something consumes them. |
| ponytail skill | **C** | Primarily a skill bundle (`skills/`, `commands/`, `hooks/` at repo root, plus a private `pi-extension/index.js`). Rust discovers skills from global/project/package roots (`docs/skills.md:9`, `src/resources.rs`) — copy the directory, don't port it. |

Totals: **A** 6 · **B** 5 · **C** 5.

Two rows are coupled, and the fork must land them in dependency order: pi-distill (C) declares
i18n (C) and tool-display (B) in its `pi.extensions`; pi-extensions-tool-display (B) likewise
declares i18n. Porting tool-display to native renderers invalidates pi-distill's sibling path,
so pi-distill is only shippable after the native renderer exists and pi-distill re-renders against
it. Do not land pi-distill first.

## How to execute the fork (order matters)

1. **Vendor, don't npm-install.** C-class extensions become checked-in trees under a fork bundle
   dir; their `pi.extensions`/`pi.skills` entries are then passed explicitly (`--extension`,
   `src/cli.rs`). Auto-discovery of npm `packages` on the Rust side was **not** verified —
   treat explicit paths as the contract.
2. **Preserve sibling layout** for the three packages that reference `../pi-extensions-i18n/index.ts`,
   or rewrite the entries. Otherwise a bundle half-loads.
3. **Pin the policy.** Each C extension declares which hostcalls it needs; the fork records the
   minimum `PolicyProfile` (`safe|balanced|permissive`, `src/config.rs:731-737`) instead of letting
   the user discover the failure at runtime.
4. **For each A verdict, remove the extension and add a line to `docs/fork/README.md`** pointing at
   the native anchor, so the claim stays falsifiable.
5. **For each B verdict, open one bead per row** with user-visible acceptance criteria before
   writing Rust. Nothing in this document is an implementation claim.
6. Any registry change goes through the tier tables (`src/xdev.rs:59-82`) and `KNOWN_TOOL_NAMES`
   (`src/tools.rs:5694`) together — `src/xdev.rs:392-406` and the registry test fail otherwise.

## Open questions the plan cannot resolve from the code

- **Do B rows get implemented in this fork, or only declared?** The task packet says documentation,
  so this document declares them. Implementation needs a planner→worker pass per row.
- **pi-cross-session:** port a Rust IPC channel, or drop the extension and document the loss? Both
  are defensible; the fork should not pick silently.
- **pi-web-access A verdict accepts losing provider breadth.** If any of the 27 search providers
  named in its `package.json` description is a hard requirement, that row flips to B (native
  provider plugins), not C.

## Related documents (live entry points)

- `docs/fork/IMPLEMENTATION_PLAN.md` — live scope-reset priorities, the open owner decisions,
  and the in-flight `bd-l4mjt` browser-download handoff; below those, the superseded
  port-all-15 plan kept as history.
- `docs/fork/phase-0-native-gaps.md` — historical gap list with evidence anchors; its gate
  section predates the DSR/RCH retirement and is not a live checklist.
- `docs/fork/extension-inventory.md` and `docs/fork/rust-architecture.md` — reference
  material on what exists, not what is wanted.
- Existing runtime docs (authoritative, not duplicated here): `docs/extension-architecture.md`,
  `docs/extension-compatibility-matrix.md`, `docs/ext-compat.md`, `docs/extension-runtime-threat-model.md`,
  `docs/mcp-progress.md`, `docs/skills.md`, `docs/sdk.md`.

These are planning documents only. They certify nothing; the retired drop-in ledger
(`docs/evidence/dropin-parity-gap-ledger.json`) is historical and is not a gate for any row
above. No claim in this file reports a completed performance, removal, or validation result
unless a measurement, landed commit, or gate run is named inline.
