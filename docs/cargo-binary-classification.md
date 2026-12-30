# Cargo binaries

`Cargo.toml` disables automatic binary discovery. The default install includes
only `pi`. These are the explicitly registered binaries:

| Target | Source | Required feature | Purpose |
| --- | --- | --- | --- |
| `pi` | `src/main.rs` | `tui` (default) | Coding agent CLI |
| `pi_mcp_fixture` | `src/bin/pi_mcp_fixture.rs` | `internal-mcp-fixture` | Test-only MCP server |
| `pi_trace_viewer` | `src/bin/pi_trace_viewer.rs` | `internal-trace-viewer` | Offline trace inspection |

## Inspect an existing trace

Use the pinned Rust toolchain from the repository root. Supply a
`pi.ext.log.v1` JSONL file or use `-` for standard input:

```sh
cargo run --locked --features internal-trace-viewer --bin pi_trace_viewer -- --view-log capture.log.jsonl
cargo run --locked --features internal-trace-viewer --bin pi_trace_viewer -- --view-log - --view-mode jsonl --view-min-level warn < capture.log.jsonl
```

Pretty output includes counts unless you pass `--view-no-summary`. JSONL mode
prints only matching records. Filter by extension, scenario or event prefix
with `--view-extension-id`, `--view-scenario-id` or `--view-event-prefix`.
Each filter can be repeated. The viewer reads logs; it cannot start an
extension, invoke Node or generate fixtures.

The opt-in tests are separate from the default local gate:

```sh
cargo test --locked --features internal-trace-viewer --test ext_conformance trace_viewer_
```

## Retired capture runner

The original runner depended on a TypeScript checkout removed in `83683f25a`.
Its source is excluded from Cargo targets and the package file list
(`bd-9ndde`). Existing [sample fixtures](EXTENSION_SAMPLE.md), Rust SDK tests
and benchmark inputs are separate from that runner.
