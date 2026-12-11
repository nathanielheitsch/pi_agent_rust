# Make the normal Rust binary plugin-free

## Why

The normal Pi binary currently has extension-aware CLI parsing, config/package discovery, resource loading, runtime prewarming, and session/RPC integration. A workspace or global installation can therefore cause third-party Pi extension code to be discovered and executed; `-e/--extension` and extension-specific flags also provide an explicit loader path. The intended product is native Rust Pi with selected built-ins, not a plugin host.

## What Changes

- The normal Rust binary never discovers, resolves, loads, or executes third-party Pi extensions, regardless of whether extension files or package declarations are present in project/global locations.
- Remove the supported explicit extension-loader surface from the normal binary, including extension paths and extension-specific argument forwarding. Do not silently retain a hidden or compatibility loader.
- Keep package-backed declarative skills, prompt templates, and themes working without resolving their extensions category.
- Preserve native tools (including `hashline_edit` and fold behavior), MCP configuration and servers, native providers, sessions, and the supported interactive, text/print, RPC, and ACP launch surfaces.
- Reject removed explicit plugin-loader options with a clear usage error; config declarations that previously selected executable extensions must not cause discovery or execution.

This change targets the normal executable and its bundled launch paths, including SDK calls made by the binary. Independently instantiated library APIs are not part of this milestone and must not reconnect to the binary. This is a planned change, not a removal or performance claim. Native anchor and benchmark work remain independent.

## Capabilities

### New Capabilities

- `plugin-free-runtime`: normal-binary non-discovery/non-execution of third-party Pi extensions, with preserved native/declarative product behavior.

### Modified Capabilities

None.

## Impact

Likely implementation touchpoints include `src/cli.rs`, `src/main.rs`, `src/resources.rs`, `src/package_manager.rs`, and extension-specific startup/session wiring in `src/sdk.rs`, `src/rpc.rs`, and `src/acp.rs`. Tests should live with existing CLI/resource/package/e2e coverage. Exact slices and owner roles are proposed in `tasks.md`.

Non-goals: removing QuickJS or all extension-related library code; changing the separate `eval` tool; removing MCP, native providers/tools, declarative resources, sessions, or extension-independent host APIs; adding a compatibility layer or replacement plugin mechanism; benchmarks, runtime edits in this proposal, builds, or release claims.
