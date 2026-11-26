# Development

## Building

Pi builds use the exact toolchain pinned in `rust-toolchain.toml`
(`nightly-2026-08-31`); the locked dependency graph requires Rust 1.95 or newer, so
compiler and Clippy results only stay reproducible on the repository pin.
Homebrew's `cargo`/`rustc` shadow rustup's toolchain selection on macOS and are
stable, which rejects the `-Z threads=4` rustflags in `.cargo/config.toml`. The gate
script puts the pinned toolchain first on `PATH` itself. For focused commands, put it
on `PATH` the same way (verified on this host; `rustup run <toolchain> cargo …` does
**not** select the pinned nightly when a Homebrew cargo shadows rustup's proxies):

```bash
CH=$(grep -m1 '^channel' rust-toolchain.toml | cut -d'"' -f2)
export PATH="$(dirname "$(rustup which --toolchain "$CH" cargo)"):$PATH"
cargo --version   # must report the pinned nightly
```

The one authoritative quality entry point is the local gate; it owns formatting,
compiler checks, Clippy, tests, the installer regression, and module reachability:

```bash
scripts/verify_local.sh              # all lanes, fail-closed
scripts/verify_local.sh --fast       # skip the two slow lanes (full test, installer)
scripts/verify_local.sh --json       # machine-readable per-lane result
```

DSR and RCH are the upstream author's private release infrastructure and are retired
in this fork: `dsr` lives outside the repository, points at the upstream GitHub repo,
and its Cargo lanes are `rch exec` offloads to a remote worker fleet that does not
exist here. No gate, bead, or quality claim may cite a DSR or RCH result. Focused
commands below are an inner loop only, never a substitute for the gate when closing
a Bead or making a quality claim.

```bash
# Build dev binary
cargo build

# Build release binary (optimized)
cargo build --release
```

See [Build cache and disk hygiene](#build-cache-and-disk-hygiene) below.

## Sibling Crates (Published vs Local Dev)

By default, `pi_agent_rust` depends on **published crates.io versions** of the sibling libraries:
- `asupersync`
- `rich_rust`
- `charmed-*` (bubbletea/lipgloss/bubbles/glamour)
- `fsqlite` (FrankenSQLite, pure-Rust SQLite engine)

If you want to hack on those repos locally (in lockstep), use a local-only Cargo patch. Assuming the sibling repos are checked out next to `pi_agent_rust` (e.g. `../asupersync`, `../rich_rust`, etc), add this to **your local checkout** (do not commit):

```toml
[patch.crates-io]
asupersync = { path = "../asupersync" }
rich_rust = { path = "../rich_rust" }
charmed-bubbletea = { path = "../charmed_rust/crates/bubbletea" }
charmed-lipgloss = { path = "../charmed_rust/crates/lipgloss" }
charmed-bubbles = { path = "../charmed_rust/crates/bubbles" }
charmed-glamour = { path = "../charmed_rust/crates/glamour" }
fsqlite = { path = "../frankensqlite/crates/fsqlite" }
```

## Testing

We enforce a strict "no mocks" policy for core logic. Tests use real filesystem operations (in temp dirs) and VCR-style recording for HTTP interactions.

### Unit & Integration Tests

```bash
# Authoritative: the local gate runs `cargo test --locked --all-targets --no-fail-fast`
# together with fmt/check/clippy/installer/reachability
scripts/verify_local.sh

# Inner loop only (not a quality claim), pinned toolchain on PATH as above
cargo test --locked
cargo test --locked config
cargo test --locked session
```

In multi-agent sessions there is one shared checkout and one shared Cargo cache, so
heavyweight all-target validation must be serialized by coordinating who owns the
checkout. Cargo's own build lock serializes compilation inside that cache only: it
does not serialize test processes, fixture-writing lanes, or a second full gate
started by another agent. Do not start a gate while another agent is editing or
testing, and do not create a per-agent `CARGO_TARGET_DIR` to work around the
conflict. `./scripts/smoke.sh --require-rch`,
`./scripts/ext_quality_pipeline.sh --require-rch`, `scripts/agent_verify.sh`,
`scripts/check_rch_artifact_sync.py`, and `scripts/cargo_headroom.sh` belong to the
retired RCH transport: they are not admission checks or local authority here.

Before a swarm or a heavyweight gate, confirm the host has room for the plan (CPU,
memory, scratch headroom) with your orchestration layer. `pi doctor --only swarm
--format json` reports cgroup CPU, cpuset, NUMA and memory posture plus local
cargo/rustc pressure; its RCH queue and lane-placement lanes are inert on this host,
so treat them as informational rather than as admission.

### Conformance Tests

Conformance tests validate that Pi behaves identically to the legacy TypeScript implementation for tools, extensions, and core logic. Tests are organized in tiers:

#### Quick: Policy + Tool Conformance (no external deps)

```bash
# Tool conformance fixtures
cargo test conformance

# Extension policy negative tests (51 tests: deny/allow across modes)
cargo test --test extensions_policy_negative

# Fixture schema validation
cargo test --test ext_conformance_fixture_schema

# Artifact checksum validation
cargo test --test ext_conformance_artifacts
```

#### Full: Differential TS-Rust Oracle (requires Bun + pi-mono)

These tests run the same unmodified extension in both the legacy TypeScript runtime and the Rust QuickJS runtime, then compare registration snapshots.

**Prerequisites:**
- Bun 1.3.8 at `/home/ubuntu/.bun/bin/bun` (or on PATH)
- pi-mono npm deps installed: `cd legacy_pi_mono_code/pi-mono && npm ci`

```bash
# Official extensions (60) - differential conformance
cargo test --test ext_conformance_diff --features ext-conformance -- --nocapture

# Limit to first N official extensions (faster iteration)
PI_OFFICIAL_MAX=5 cargo test --test ext_conformance_diff --features ext-conformance -- --nocapture

# Scenario execution (tool calls, commands, events)
cargo test --test ext_conformance_scenarios --features ext-conformance -- --nocapture

# Auto-generated per-extension tests
cargo test --test ext_conformance_generated --features ext-conformance -- --nocapture

# Community + npm + third-party (opt-in, slow; use --ignored)
cargo test --test ext_conformance_diff --features ext-conformance -- --ignored --nocapture

# Npm-registry differential lane (ignored opt-in, bounded to 5 by default)
env PI_NPM_FILTER=aliou-pi-extension-dev PI_NPM_MAX=1 \
  cargo test --test ext_conformance_diff --features ext-conformance diff_npm_manifest -- \
  --include-ignored --nocapture
```

**Environment variables:**

| Variable | Default | Purpose |
|----------|---------|---------|
| `PI_OFFICIAL_MAX` | (all) | Limit official extensions tested |
| `PI_NPM_FILTER` | (none) | Filter npm-registry extensions by `dir/entry` substring |
| `PI_NPM_MAX` | 5 | Limit the ignored npm-registry differential lane to a deterministic bounded sample |
| `PI_TS_ORACLE_TIMEOUT_SECS` | 30 | TS oracle process timeout |
| `PI_DETERMINISTIC_TIME_MS` | 1700000000000 | Fixed wall-clock for determinism |
| `PI_DETERMINISTIC_RANDOM_SEED` | 1337 | Fixed random seed |

**Reports:** Test results are written to `tests/ext_conformance/reports/` in JSONL and JSON formats.

#### Generating the Conformance Report

After running conformance tests, generate a combined per-extension report:

```bash
cargo test --test conformance_report generate_conformance_report -- --nocapture
```

This produces three output files in `tests/ext_conformance/reports/`:
- `CONFORMANCE_REPORT.md` - human-readable per-tier tables with pass/fail/N/A status
- `conformance_summary.json` - machine-readable summary with per-tier breakdowns
- `conformance_events.jsonl` - one line per extension with full metrics

#### Where these tiers actually run

There is no hosted CI for this repository: GitHub Actions workflows are retired and
non-authoritative, so the tier list above is a schedule for the *local* gate, not a
promise of a hosted pipeline or downloadable artifacts. `scripts/verify_local.sh` is
the gate. Run the fast tiers as part of the ordinary `cargo test --locked
--all-targets` lane, and the opt-in ignored lanes deliberately and one at a time.
Historical workflow files may remain in the tree as reference; do not dispatch, cite,
or recommend them as evidence.

### Performance Report Smoke Tests

Perf/report generators should not rewrite checked-in artifacts during ordinary
`cargo test` runs. Their smoke-test mode writes under `TMPDIR` by default, while
intentional evidence refreshes must pass an explicit output root:

```bash
PERF_EVIDENCE_DIR=tests/perf/reports \
  cargo test --test perf_comparison generate_perf_comparison -- --nocapture
```

### VCR Mode

Provider tests use recorded "cassettes" to avoid network calls and ensure determinism.

- **Playback (Default)**: Replays recorded responses. Fails if cassette missing.
- **Record**: Makes real API calls and saves cassettes.

```bash
# Run in playback mode (default)
VCR_MODE=playback cargo test

# Record new cassettes (requires API keys)
export ANTHROPIC_API_KEY=...
VCR_MODE=record cargo test --test provider_streaming
```

`scripts/verify_local.sh` is the gate; run it before submitting a PR. For a fast
pre-flight of a single lane, with the pinned toolchain on `PATH` as above:

```bash
# Format check
cargo fmt --check

# Lint check (deny warnings)
cargo clippy --locked --all-targets --keep-going -- -D warnings

# Tests
cargo test --locked --all-targets --no-fail-fast
```

`--keep-going` enumerates whole-tree breakage in one pass instead of one error at a
time. A subset of these commands is not the authoritative quality result.

## Build cache and disk hygiene

**What consumes space.** Cargo trades disk for speed and keeps *distinct cache
entries per fingerprint*, so switching toolchains, feature sets, `RUSTFLAGS`,
profiles, or targets multiplies the same compilation into separate copies. Final
artifacts live in the target-dir and intermediates in the build-dir; each profile
gets its own subdirectory (`debug/`, `release/`, or a named profile), and `--target`
adds a per-target triple directory. This repository sets `debug =
"line-tables-only"` and `incremental = false` for the dev and test profiles, which
drops the largest historical contributors — full DWARF and `debug/incremental/` —
at the cost of richer debugger state and fast incremental rebuilds; that tradeoff is
deliberate and lives in `Cargo.toml`, not in ad hoc flags. `.cargo/config.toml` sets
`build.jobs = 2`, which mainly bounds peak RAM from parallel rustc; it is not a disk
budget, and fewer jobs do not make the cache smaller. Many integration test and
example targets each link their own binary, so a large *inventory* of targets can
multiply link output — target counts are not a measured footprint. Keep the
toolchain, feature set, and flags fixed.

**One shared cache, serialized validation.** There is one `CARGO_TARGET_DIR` per
checkout (default `target/`) shared by every agent and lane. Cargo's build lock
serializes compilation inside that cache only; it does not serialize test processes,
fixture writers, or a second full gate, so coordinate the owner before heavyweight
validation. Do not relocate the cache or create per-agent caches: another directory
on the same disk adds copies, not capacity, and no cleanup automation or extra lock
is provided here.

**Cargo's automatic cleanup does not bound `target/`.** Since Cargo 1.88 the
garbage collector prunes downloaded registry and git dependencies under
`CARGO_HOME` (network files unused ~3 months, local-path files unused ~1 month,
skipped when running `--offline`/`--frozen`, tunable with
`cache.auto-clean-frequency`). It does not prune build artifacts: nothing removes
stale fingerprint variants in the target-dir or build-dir automatically, so
repeated feature/toolchain switching grows the cache until something is deleted.

**Maintenance is manual, review-first, and needs exact-command approval.** Only when
no build or test is running and the user supplies the exact command, review before
deleting with Cargo's dry run — for example
`cargo clean --dry-run --verbose --profile debug` (see the `cargo clean` page for
`--dry-run`/`--profile`) — and never clean to get past a failing gate or to disturb
another agent's in-flight work. A clean cache forces everyone to rebuild.

**No measured clean full-gate footprint exists yet.** Source inventory or historical
figures (an earlier `~10 GB` cache, a `>100 GiB` runaway) are not a budget; a
measured peak on this host would be published when it exists.

References: Cargo FAQ ["Why does my build take up so much space?"]
(<https://doc.rust-lang.org/cargo/faq.html>), Build Cache layout
(<https://doc.rust-lang.org/cargo/reference/build-cache.html>), and `cargo clean`
options (<https://doc.rust-lang.org/cargo/commands/cargo-clean.html>).

## Project Structure

- `src/`: Core Rust source
- `tests/`: Integration and conformance tests
- `docs/`: User and developer documentation
- `legacy_pi_mono_code/`: Reference code from the original TypeScript implementation
