# Execution tasks — bd-t0nur

The coordinator approved the executable boundary. Inventory work may run in parallel; review its evidence before assigning implementation.

## 1. Review and boundary

- [x] 1.1 Scope the milestone to the executable and every path it can invoke. Keep independently instantiated library API disposition separate. Task 1.2 inventories the options to reject.
- [x] 1.2 Inventory completed: binary launch and resume paths, CLI pre-parser, explicit `-e/--extension`, policy flags and marketplace commands. Preserve native parsing, the `--` delimiter, and independent workspace trust.
- [x] 1.3 Inventory completed: package categories and project/global settings share resolver infrastructure. Ambient resolution can run package installers, so suppress that path rather than only asserting no plugin marker was written. Preserve installed declarative resources and MCP.

## 2. Implementation (after approval)

- [ ] 2.1 CLI owner: remove explicit loader and extension flag-forwarding paths; retain native CLI behavior. Depends on 1.1–1.3.
- [ ] 2.2 Resource/config owner: make executable-extension discovery/resolution unreachable from normal binary startup while preserving skills/prompts/themes and MCP. Depends on 2.1 and 1.3.
  - [ ] 2.2a Resolver foundation: select installed declarative categories before filesystem discovery and do not install or update missing packages on startup. Build this independently of the CLI patch; wiring it to startup remains dependent on 2.1.
  - [ ] 2.2b Native workspace trust: do not fingerprint `.pi/extensions` during startup. Continue to fingerprint bounded project settings and MCP config, and use a distinct trust digest so old approvals cannot cross the new boundary. Preserve explicit trust and fail-closed noninteractive behavior.
- [ ] 2.3 Startup/session owner: remove extension runtime prewarm and manager/provider/tool/RPC/ACP/FTUI wiring from normal binary launch paths. Audit SDK session calls used by the binary. Depends on 2.1–2.2.
- [ ] 2.4 Integration-test owner: add inert-marker refusal coverage across ambient config/package discovery and binary entrypoints; add positive controls for native tools including `hashline_edit` and fold, MCP, declarative resources, providers, and sessions. Depends on 2.1–2.3.
  - [ ] 2.4a Preserve native provider retry/failover in print and RPC: use the native system-prompt option in the existing recovery regression and keep its three recorded-request assertions.
  - [ ] 2.4b Review maintained executable-host tests individually: replace retired option/activation behavior with rejection or inert controls; move real library-only behavior to direct library tests. Preserve existing native doctor, trust, package-resource and session assertions. Do not skip a target because its old assertion needs migration.

## 3. Evidence and review

- [ ] 3.1 Reviewer: inspect CLI help/parser, config/discovery paths, and all launch modes; confirm no explicit or ambient loader remains and no compatibility layer was introduced.
- [ ] 3.2 Test owner: run focused tests and `scripts/verify_local.sh`; preserve exact results and source SHA for later Beads closure.
- [ ] 3.3 Coordinator: close bd-t0nur only after reviewing implementation evidence. This proposal itself closes no Bead and makes no removal or performance claim.

## Non-goals

- No benchmark or performance claims; benchmark and native-anchor lanes stay independent.
- No removal of all QuickJS, no changes to separate `eval`, and no removal of files as a substitute for integration.
- No plugin compatibility adapter, hidden/opt-in loader, or replacement extension host.
- No changes to MCP as a product, native tools/providers, declarative resources, or sessions except to decouple them from extensions.
