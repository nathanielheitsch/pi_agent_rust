#!/usr/bin/env bash
# scripts/verify_local.sh — authoritative local validation for maintained product code.
#
# Usage:
#   scripts/verify_local.sh              # maintained all-target suite + repo checks
#   scripts/verify_local.sh --fast       # partial diagnostic: skips full tests
#   scripts/verify_local.sh --strict-clippy  # run clippy -D warnings unconditionally
#   scripts/verify_local.sh --json       # machine-readable per-lane result
#
# Full runs preserve all lane logs in a unique directory printed at startup.
# DSR/RCH preflight and the upstream installer are archival/unsupported, not
# current product acceptance criteria.
#
# Notes:
#   * `--keep-going` enumerates whole-tree breakage in one pass instead of one
#     error at a time (AGENTS.md "Compiler and Test Checks").
#   * PI_* variables inherited from a parent Pi session are scrubbed: they leak
#     into lib tests and change which fixtures pass.
#   * RUST_MIN_STACK mirrors .cargo/config.toml [env] so the gate is also correct
#     when invoked from a shell that ignores that config.
#   * PI_PROVIDER_REPLAY_GIT_COMMIT mirrors the upstream recipe's substitution so
#     provider replay-lineage checks resolve an authoritative commit
#     (bd-0ngnq, tests/provider_streaming.rs).
#   * The toolchain pinned in rust-toolchain.toml is put first on PATH. Homebrew's
#     cargo/rustc shadow rustup's proxies on this host and are stable, which
#     rejects the `-Z threads=4` rustflags in .cargo/config.toml with "the option
#     `Z` is only accepted on the nightly compiler" — every compiler lane then
#     fails for a reason unrelated to the source.
set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT" || exit 1

export TMPDIR="${TMPDIR:-/tmp}"

if [[ "${1:-}" == "--cache-coordinated" ]]; then
  shift
  # Use the exact pinned bin directory selected by the cache coordinator for
  # this shared target. Never fall back to ambient Cargo.
  TOOLCHAIN_BIN="${BUILD_CACHE_TOOLCHAIN_BIN:-}"
  if [ -z "$TOOLCHAIN_BIN" ] || [ ! -x "$TOOLCHAIN_BIN/cargo" ] || [ ! -x "$TOOLCHAIN_BIN/rustc" ]; then
    printf '[gate] ERROR: cache coordinator did not provide the pinned Rust toolchain\n' >&2
    exit 74
  fi
  export PATH="$TOOLCHAIN_BIN:$PATH"
  # The parent-command check is only a cooperative accidental-entry guard.
  python3 "$ROOT/scripts/build_cache.py" check-parent-entry "$PPID" || exit $?
else
  exec python3 "$ROOT/scripts/build_cache.py" gate --script "$ROOT/scripts/verify_local.sh" -- "$@"
fi

FAST=0
JSON=0
STRICT_CLIPPY=0
for arg in "$@"; do
  case "$arg" in
    --fast) FAST=1 ;;
    --json) JSON=1 ;;
    --strict-clippy) STRICT_CLIPPY=1 ;;
    -h | --help)
      sed -n '2,34p' "${BASH_SOURCE[0]}"
      exit 0
      ;;
    *)
      printf 'unknown argument: %s\n' "$arg" >&2
      exit 2
      ;;
  esac
done

# The coordinator creates this retained directory before the gate and records
# cache size/free space in it while holding the shared lease.
LOG_DIR="${PI_BUILD_CACHE_RUN_DIR:-}"
if [ -z "$LOG_DIR" ] || [ ! -d "$LOG_DIR" ]; then
  printf '[gate] ERROR: coordinator did not provide a retained run directory\n' >&2
  exit 74
fi
printf '[gate] logs: %s\n' "$LOG_DIR"

# Deterministic environment: scrub inherited Pi session variables.
ENV=(env -u PI_MODEL -u PI_PROVIDER -u PI_CODING_AGENT -u PI_SESSION_FILE
     -u PI_SESSION_ID -u PI_MANAGED_INSTALL_ROOT -u PI_REASONING_LEVEL)
ENV+=(RUST_MIN_STACK=16777216 CARGO_INCREMENTAL=0)
if COMMIT="$(git rev-parse HEAD 2>/dev/null)"; then
  ENV+=(PI_PROVIDER_REPLAY_GIT_COMMIT="$COMMIT")
fi

LANE_NAMES=()
LANE_EXITS=()
LANE_MS=()
FAILURES=0

record_lane() {
  LANE_NAMES+=("$1")
  LANE_EXITS+=("$2")
  LANE_MS+=("$3")
  [ "$2" -ne 0 ] && FAILURES=$((FAILURES + 1))
}

run_lane() {
  local name="$1"
  shift
  local started_ms ended_ms exit_code tee_exit log lane_log
  started_ms=$(($(date +%s) * 1000))
  lane_log="${name//[^a-zA-Z0-9._-]/_}"
  log="$LOG_DIR/${lane_log}.log"
  printf '[gate] %s (log: %s)\n' "$name" "$log"
  "${ENV[@]}" "$@" 2>&1 | tee "$log"
  local -a lane_status=("${PIPESTATUS[@]}")
  exit_code=${lane_status[0]}
  tee_exit=${lane_status[1]}
  if [ "$tee_exit" -ne 0 ]; then
    printf '[gate]   log write failed (tee exit %d)\n' "$tee_exit" >&2
    exit_code=1
  fi
  ended_ms=$(($(date +%s) * 1000))
  if [ "$exit_code" -ne 0 ]; then
    printf '[gate]   ✗ %s (exit %d)\n' "$name" "$exit_code"
  else
    printf '[gate]   ✓ %s\n' "$name"
  fi
  record_lane "$name" "$exit_code" "$((ended_ms - started_ms))"
}

# Clippy. `-- -D warnings` promotes every pedantic/nursery lint to an error, and
# this tree carries ~628 inherited warnings from the upstream toolchain pin
# (bd-clippy-baseline, recorded rather than silenced). Unconditionally strict
# clippy therefore fails on findings no patch introduced and discriminates
# nothing. The default lane fails on clippy ERRORS and on warnings that land on
# lines this checkout changed — the same shape as check_ubs_staged_delta.py.
# --strict-clippy runs the unforgiving form and reports what it admits.
run_clippy_lane() {
  local name="clippy (errors, plus warnings on changed lines)"
  local started_ms ended_ms exit_code lane_exit=0 check_exit=0 log errlog
  started_ms=$(($(date +%s) * 1000))
  log="$LOG_DIR/clippy.jsonl"
  errlog="$LOG_DIR/clippy.stderr.log"
  printf '[gate] %s (log: %s)\n' "$name" "$log"
  if [ "$STRICT_CLIPPY" -eq 1 ]; then
    "${ENV[@]}" cargo clippy --locked --all-targets --keep-going --message-format=json -- -D warnings >"$log" 2>"$errlog"
  else
    "${ENV[@]}" cargo clippy --locked --all-targets --keep-going --message-format=json >"$log" 2>"$errlog"
  fi
  local -a lane_status=("${PIPESTATUS[@]}")
  exit_code=${lane_status[0]}
  ended_ms=$(($(date +%s) * 1000))
  if [ -s "$errlog" ]; then cat "$errlog" >&2; fi
  if [ ! -f "$log" ] || [ ! -f "$errlog" ]; then
    printf '[gate]   clippy log capture failed\n' >&2
    exit_code=1
  fi

  if ! CLIPPY_LOG="$log" python3 scripts/check_clippy_changed_lines.py >"$LOG_DIR/clippy-changed-lines.log" 2>>"$errlog"; then
    check_exit=1
    cat "$LOG_DIR/clippy-changed-lines.log"
  fi
  if [ "$exit_code" -ne 0 ] || [ "$check_exit" -ne 0 ]; then
    lane_exit=1
    if [ "$STRICT_CLIPPY" -eq 1 ]; then
      printf '[gate]   ✗ clippy --strict or changed-line attribution failed\n'
    else
      printf '[gate]   ✗ clippy: command failed, or changed-line warnings found\n'
    fi
  elif [ "$STRICT_CLIPPY" -eq 1 ]; then
    printf '[gate]   ✓ clippy --strict: 0 warnings\n'
  else
    printf '[gate]   ✓ clippy: no errors, no new warnings on changed lines\n'
  fi
  [ "$exit_code" -ne 0 ] && lane_exit=1
  record_lane "$name" "$lane_exit" "$((ended_ms - started_ms))"
}

# 1-3. Formatting, compiler, and lint gates.
run_lane "cargo fmt --check" cargo fmt --check
run_lane "cargo check --locked --all-targets" \
  cargo check --locked --all-targets --keep-going --message-format short
run_clippy_lane

# 4. Full test suite.
if [ "$FAST" -eq 0 ]; then
  run_lane "cargo test --locked --all-targets" \
    cargo test --locked --all-targets --no-fail-fast
fi

# Maintained repository invariants remain mandatory on full and --fast runs.
run_lane "module reachability" python3 scripts/check_module_reachability.py
run_lane "fixture read patience" python3 scripts/check_fixture_read_patience.py
run_lane "build-cache helper tests" python3 scripts/test_build_cache.py
SOURCE_CHECK=(python3 scripts/build_cache.py check-source "$LOG_DIR")
if [ "$FAST" -eq 1 ]; then SOURCE_CHECK+=(--fast); fi
run_lane "compiled source identity" "${SOURCE_CHECK[@]}"

if [ "$JSON" -eq 1 ]; then
  python3 - "$LOG_DIR" "$FAILURES" "$(git rev-parse HEAD 2>/dev/null)" "$(printf '%s\n' "${LANE_NAMES[@]}")" "$(printf '%s\n' "${LANE_EXITS[@]}")" "$(printf '%s\n' "${LANE_MS[@]}")" <<'PY'
import json, os, re, sys
log_dir, failures, source, names, exits, timings = sys.argv[1:]
names, exits, timings = (arg.splitlines() for arg in (names, exits, timings))
lanes = []
for name, code, elapsed in zip(names, exits, timings):
    log_name = "clippy.jsonl" if name.startswith("clippy ") else re.sub(r"[^a-zA-Z0-9._-]", "_", name) + ".log"
    lanes.append({"name": name, "exit": int(code), "elapsed_ms": int(elapsed), "log": os.path.join(log_dir, log_name)})
print(json.dumps({"source": source, "failures": int(failures), "log_dir": log_dir, "lanes": lanes}, separators=(",", ":")))
PY
fi

if [ "$FAILURES" -ne 0 ]; then
  printf '[gate] FAILED: %d lane(s) of %d\n' "$FAILURES" "${#LANE_NAMES[@]}" >&2
  exit 1
fi
printf '[gate] all %d lanes passed\n' "${#LANE_NAMES[@]}"
