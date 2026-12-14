# Execution tasks — bd-t0nur

The coordinator approved the executable boundary. Inventory work may run in parallel; review its evidence before assigning implementation.

## 1. Review and boundary

- [x] 1.1 Scope the milestone to the executable and every path it can invoke. Keep independently instantiated library API disposition separate. Task 1.2 inventories the options to reject.
- [x] 1.2 Inventory completed: binary launch and resume paths, CLI pre-parser, explicit `-e/--extension`, policy flags and marketplace commands. Preserve native parsing, the `--` delimiter, and independent workspace trust.
- [x] 1.3 Inventory completed: package categories and project/global settings share resolver infrastructure. Ambient resolution can run package installers, so suppress that path rather than only asserting no plugin marker was written. Preserve installed declarative resources and MCP.

## 2. Implementation (after approval)

- [x] 2.1 CLI owner: remove explicit loader and extension flag-forwarding paths; retain native CLI behavior. Depends on 1.1–1.3.
- [x] 2.2 Resource/config owner: make executable-extension discovery/resolution unreachable from normal binary startup while preserving skills/prompts/themes and MCP. Depends on 2.1 and 1.3.
  - [x] 2.2a Resolver foundation: select installed declarative categories before filesystem discovery and do not install or update missing packages on startup. Build this independently of the CLI patch; wiring it to startup remains dependent on 2.1.
  - [x] 2.2b Native workspace trust: do not fingerprint `.pi/extensions` during startup. Continue to fingerprint bounded project settings and MCP config, and use a distinct trust digest so old approvals cannot cross the new boundary. Preserve explicit trust and fail-closed noninteractive behavior.
- [x] 2.3 Startup/session owner: remove extension runtime prewarm and manager/provider/tool/RPC/ACP/FTUI wiring from normal binary launch paths. Audit SDK session calls used by the binary. Depends on 2.1–2.2.
- [x] 2.4 Integration-test owner: add inert-marker refusal coverage across ambient config/package discovery and binary entrypoints; add positive controls for native tools including `hashline_edit` and fold, MCP, declarative resources, providers, and sessions. Depends on 2.1–2.3.
  - [x] 2.4a Preserve native provider retry/failover in print and RPC: use the native system-prompt option in the existing recovery regression and keep its three recorded-request assertions.
  - [x] 2.4b Review maintained executable-host tests individually: replace retired option/activation behavior with rejection or inert controls; move real library-only behavior to direct library tests. Preserve existing native doctor, trust, package-resource and session assertions. Do not skip a target because its old assertion needs migration.
- [x] 2.5 Package command boundary: retire generic `install` and `update` in the executable. Reject them as unsupported usage before trust, index lookup, configuration writes, or npm/Git subprocesses. Preserve independent library operations and installed declarative resolution.
  - [x] 2.5a Keep `list` only as a settings-backed inventory of configured declarative sources. Separate global and trusted project scopes; do not infer installation by inspecting package trees, manifests, or locks.
  - [x] 2.5b Retire the executable `remove` command: the available uninstall API deletes package content, and the settings-only API matches equivalent rather than exact sources. Reject by name before trust or side effects; users can edit the selected settings file directly. Preserve standalone library APIs.
  - [x] 2.5c Verify unsupported usage has no process or config side effects with fake npm/Git canaries, retain trusted/untrusted native resource and MCP coverage, and document the operator migration for installed declarative sources.

- [x] 2.6 Keep executable `doctor` native-only. Reject explicit extension paths, policy switches, and extension diagnostic categories before any preflight; preserve native formats, safe fixes, and opt-in Swarm. Keep directly invoked library preflight and its diagnostics tests.
- [x] 2.7 Use native-only trust for `config`, online `review`, and `list`. Verify that a legacy approval does not authorize project resources and that changing an extension file does not invalidate native approval.

## 3. Evidence and review

- [x] 3.1 Reviewer: inspect CLI help/parser, config/discovery paths, and all launch modes; confirm no explicit or ambient loader remains and no compatibility layer was introduced. Source and MCP reviews are cited below; stale normal-binary README copy was manually reconciled.
- [x] 3.2 Test owner: run focused tests and `scripts/verify_local.sh`; preserve exact results and source SHA for later Beads closure. Default-feature full gate is green at `7ce2a6b69`; the separately feature-gated MCP probe in 2.4 subsequently passed on the same source.
- [x] 3.3 Coordinator: close bd-t0nur only after reviewing implementation evidence. Closed on the landed source, default gate, named MCP probe, and reconciled documentation—not on this proposal or a performance claim.

## Recorded evidence (2026-12-14)

- Landed source: `7ce2a6b699584c4ef3848a99b90fe8dc328e0970`, exactly tree `1d8c3a3e03375532dbb8314832ef42f84fd5418c`.
- Authoritative default-feature gate: seven lanes passed, 45,282 tests passed, zero failed, 33 ignored. Report and raw-log locations: `/tmp/pi-eager-loop-fastfull-task_efd21884a6c0-Aoktjh/report.md`.
- `bd-s9d4g` closed on the separate `internal-mcp-fixture` run: feature Clippy exited 0 and `e2e_cli_trusted_native_mcp_tools_are_advertised_and_round_trip` passed exactly once (1 passed, 0 failed). Source unchanged at `7ce2a6b69`. Raw output and reviewed oracle: `/tmp/pi-native-mcp-acceptance-task_9323a6b4db7a/actual-run-2/`.
- The scratch reporter's outer exit 1 remains recorded: a doubled-backslash regex rejected successful raw output. Independent review confirms the exact named Cargo pass without rerunning or weakening its real trust/schema/result assertions; successful provider bodies were asserted in memory, not captured to disk.
- Final executable-boundary review: `/tmp/pi-native-executable-boundary-corrective-addendum-task_7cd9200f650f.md`; documentation review: `/tmp/pi-native-final-docs-reconciliation-task_d1622a565ce3.md`. The identified retired flags/resources/marketplace, release-publication claim, and generic-host architecture copy were manually corrected in `README.md` without changing runtime source. `bd-t0nur` is closed for the executable-only boundary; independent SDK hosting is outside this milestone.
- The controlled same-source default-feature release rebuild is arm64, 43,623,488 bytes, SHA-256 `1d400573e8e5d5f0adf54f97d75f33aef907ffed0491da49596ee16d6991c2a6`. A child-only loader path enabled final-binary local-symbol stripping without changing shared toolchain files. Two build-script warnings remain, so `bd-q2o1e` stays open. The original artifact is preserved. Provenance: `/tmp/pi-release-rebuild-task_c8a4c60f0ad8/report.md`. No Pi execution, performance, live replay, isolation, publication, or shipping-budget claim.

## Non-goals

- No benchmark or performance claims; benchmark and native-anchor lanes stay independent.
- No removal of all QuickJS, no changes to separate `eval`, and no removal of files as a substitute for integration.
- No plugin compatibility adapter, hidden/opt-in loader, or replacement extension host.
- No changes to MCP as a product, native tools/providers, declarative resources, or sessions except to decouple them from extensions.
