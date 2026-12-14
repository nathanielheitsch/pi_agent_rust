# Fork scope of record (2026-11-28; updated 2026-12-05) - supersedes everything below
>
> The owner's direction is the specification, not the inherited feature set: a compiled Rust
> Pi that is measurably faster and lighter than the owner's TypeScript setup on daily
> workflows, with only selected plugin-inspired behaviors built in as native features -
> no generic third-party plugin system. The named near-term behaviors are hash-anchored
> editing and lossless context folding. The current runtime still supports plugins, and
> nothing recorded here reports a completed performance, removal, or validation result
> unless a measurement, landed commit, or gate run is named inline.
>
> Two things follow from that, and they override the port-all-15 mandate recorded below:
> 1. **A capability is not kept because it exists.** Existing code, tests, beads, or upstream
>    commits are evidence of inheritance, not evidence of requirement. A feature with no
>    owner-facing acceptance criteria is a retire candidate, not a fix candidate.
> 2. **A failing test does not license new architecture.** If a test fails because an
>    unrequested feature is broken, the honest outcome is to retire the feature and its
>    tests together - never to weaken a safety mechanism or add shipped machinery to keep
>    an inherited design alive.

## Near-term priorities

1. **Workflow benchmark** — compare optimized Rust Pi and the owner's TypeScript setup
   on the same workspace and task. Verify equivalent results; report time to usable
   prompt, idle and peak memory, and CPU time. Historical numbers are not evidence for
   the current fork.
2. **No plugin host** — the target binary neither discovers nor runs third-party Pi
   extensions, including through an explicit CLI flag. Native tools, MCP, skills, prompts,
   and themes must still work. The current binary does not yet meet this criterion.
3. **Anchored edits** — read a file, edit using its anchors, then edit again using the
   returned anchors. Verify the resulting file; native tool registration alone is not proof.
4. **Lossless fold acceptance** - the v4 fold implementation has landed (`c66998b90` with
   follow-ups through `4b70ac8bc`); what remains is acceptance: close out the open
   follow-up beads (bd-wbg2d stays open on coverage and validation, plus bd-wiw80,
   bd-fnr9n, bd-ypckp, bd-3ndcr, bd-8ke1x) and run the authoritative
   `scripts/verify_local.sh` gate before any "done" claim.

## In scope (native, first-class)

| Capability | Status | Anchor / note |
|---|---|---|
| Hash-anchored read + edit | native, validate against the real workflow | `hashline_edit` essential tool (`src/xdev.rs`), settings (`src/config.rs`); owner-named |
| Lossless context folding | landed; acceptance still open | Session-format v4 fold work landed in `c66998b90` with follow-up coverage/recovery and ACP/handoff work through `4b70ac8bc`; acceptance validation and follow-up beads remain open (near-term priorities above); do not mistake UI card collapse for lossless context folding. |
| AST structural search/edit | native; carries no prompt guidance yet | `src/ast_tools.rs`; small gap |
| MCP servers | native, independent of plugin hosting | `src/mcp.rs`, `src/mcp/`; owner runs MCP (`~/.pi/agent/mcp.json`) |
| Skills, prompts, themes | native loaders, distinct from plugin hosting | `src/resources.rs`, `src/skills_managed.rs` |
| Providers, sessions, persistence, TUI, RPC/JSON/ACP | core product | unchanged |

## Out of scope

- **A generic third-party plugin system as a product.** QuickJS extension realm, extension
  marketplace/index/license/scoring pipeline, `--extension`/`--extension-policy` plumbing,
  extension auto-discovery, and hostcall capability surface. The owner wants only selected
  plugin-inspired behaviors as native features, not this system. The current runtime still
  supports plugins; `bd-t0nur` tracks retirement.
- **A bundled TypeScript extension set.** Verdict "C" below (keep as bundled TS) is retired:
  bundled TS hosting is not a product the owner wants.
- **pi-crew and pi-cross-session.** Orchestration lives outside this repository; no peer
  channel is wanted. Accepted losses on the record; reopenable by owner decision.
- **Advisor council, i18n catalogs, tool-display protocol, distill renderer, model-request
  wrapper, web-search provider breadth, browser doctor.** Accepted losses unless the owner later
  names them.
- **Embedded jq/SQLite query execution in `read`.** Retired by the owner under bd-9hsvm.
  Its query-only source modules and historical fixtures remain in the tree but are not
  compiled or dispatched. `read` keeps plain files, documents, hashline reads, and SQLite
  session persistence; explicit structured-query selectors are rejected. See
  `IMPLEMENTATION_PLAN.md` for the retirement record. The former query-platform bugs
  bd-ryy6r and bd-50f9n retire with this capability and remain open until cited merged evidence.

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
