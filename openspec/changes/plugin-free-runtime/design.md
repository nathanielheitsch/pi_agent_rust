# Design: plugin-free normal binary

## Boundary and decisions

The product boundary is the normal Rust Pi executable and all of its supported launch modes. Enforce the boundary at discovery and construction, not merely by declining to invoke a runtime after files have already been scanned or resolved. A locally present extension is inert: its manifest/source must not be parsed for loading, transpiled, prewarmed, or executed.

The current coupling found during inspection:

- `src/cli.rs` has `parse_with_extension_flags` / `preprocess_extension_flags`, `-e/--extension`, `--no-extensions`, extension policy/explanation switches, and a trust-related execution description. Unknown options are collected as extension flags, not ordinary CLI errors.
- `src/main.rs` loads resources before selecting the final launch path; checks extension flags; classifies JS/native/WASM entries; resolves extension policy; prewarms an extension runtime; wires managers/providers/tools; then routes to FTUI/classic, text/print, RPC, or ACP. Consequently the guarantee must cover all binary launch modes, not only the interactive stack.
- `src/resources.rs` combines extension loading with skills/prompts/themes in `ResourceCliOptions` and `ResourceLoader`; explicit paths, `--no-extensions`, and configured package resources have separate merge paths.
- `src/package_manager.rs` reads global/project settings and auto-discovery roots, resolves package resources by category, and handles `extensions` alongside declarative categories. Separate extension resolution from skills/prompts/themes rather than disabling the shared package resolver wholesale.
- `src/config.rs` contains extension/policy fields and package settings. Preserve package declarations needed for declarative resources; executable-extension-only settings must no longer affect normal binary startup.
- `src/sdk.rs` exposes explicit `SessionOptions.extension_paths` and starts extension managers when supplied. The binary's FTUI path uses SDK session construction. Remove this binary route; decide separately whether to retire or retain non-binary SDK extension APIs, without presenting them as a supported CLI plugin loader.
- `src/rpc.rs` includes extension command/UI/event handling and accepts an optional manager; `src/acp.rs` and provider/session wiring also need an audit for managers supplied by binary startup. MCP is a separate supported surface: retain normal MCP config/server discovery and tools, but do not mount extension-contributed MCP declarations.
- `eval` is a separate concern and is not evidence that QuickJS must be removed in this change.

Do not remove files as a shortcut. Do not add a compatibility adapter, fallback plugin host, or silent no-op behavior for explicit loader options.

## Proposed implementation slices (assignable after review)

1. **CLI contract — CLI owner.** Remove extension-flag preprocessing/forwarding and extension-loader/policy CLI options from the normal binary; keep unrelated options and parsing strict. Preserve trust behavior used by MCP or declarative workspace resources. Use the resource/config inventory to resolve ambiguous flags before removing them. Evidence: parser tests reject former loader options and arbitrary extension-style flags while native options still parse.
2. **Discovery/config/resource separation — resources/config owner.** Stop extension category auto-discovery, explicit path resolution, and executable package resolution. Preserve package installation/resource filtering for skills/prompts/themes and preserve MCP configuration. Do not let `--no-extensions` be required to reach the safe behavior. Depends on slice 1's CLI contract. Evidence: temporary project/global config plus inert marker fixture, no extension scan/load side effect; declarative resource and MCP discovery controls remain functional.
3. **Runtime/session boundary — startup/session owner.** Remove normal binary extension classification, runtime prewarm, extension manager/provider/tool/command/event wiring across classic, FTUI/SDK, text, RPC, and ACP. Do not remove independent `eval` behavior or claim all QuickJS is obsolete. Depends on slices 1–2. Evidence: marker remains absent across each launch mode; source-level audit shows no binary route can supply extension paths/managers.
4. **Regression and positive controls — integration-test owner.** Add isolated subprocess tests using a local marker extension whose top-level execution would write a sentinel. Exercise project-local and global/package discovery, explicit `-e/--extension`, extracted extension flags, and relevant CLI entrypoints. Include positive controls for normal startup/dispatch with native `read`, `hashline_edit` and fold behavior, MCP, declarative skills/prompts/themes, provider selection, and session creation/resume. Tests must not require a third-party plugin or network provider. Depends on slices 1–3; these tests are the acceptance evidence, not a replacement for the local quality gate.

### Declarative packages at startup

Normal startup resolves installed declarative resources only; it must not install, update,
or run npm/Git to locate a package. A stale extension-only configuration must not prevent
startup. Known local directories and supported managed install roots can be read with the
existing scope/trust rules. The user-scope npm lock records package identity, version and
digest but no install path; the legacy resolver discovers the root by launching `npm root -g`.
For an npm package with declarative resources, guide the operator to an existing supported
setting: replace the package's `source` with its confirmed absolute installed directory,
keeping its skill, prompt, and theme filters. Do not guess a prefix, auto-edit settings,
or uninstall anything. An extension-only entry can remain inert or be removed manually.
Test a mixed package migrated this way, alongside a stale extension entry, under an
npm invocation sentinel. Audit config-report and workspace-trust paths as well as startup;
they can independently resolve packages or walk extension inputs.

## Verification and risks

Run the repository's authoritative local gate after implementation (not for this proposal), plus the focused subprocess/regression suite. Review the final executable's CLI help and entrypoint wiring to ensure there is no supported explicit loader path. Marker tests prove absence of the tested execution path; code-path review must cover every binary startup mode. Beware that deleting extension resolution too early could accidentally suppress declarative resources, and that workspace trust is also relevant to MCP configuration. No benchmark is authorized here; any later performance claim requires the independent paired benchmark lane and evidence.
