#!/usr/bin/env bash
# scripts/verify_local.sh — authoritative local validation for maintained product code.
#
# Usage:
#   scripts/verify_local.sh              # maintained all-target suite + repo checks
#   scripts/verify_local.sh --fast       # partial diagnostic: skips full tests
#   scripts/verify_local.sh --strict-clippy  # run clippy -D warnings unconditionally
#   scripts/verify_local.sh --json       # machine-readable per-lane result
#   scripts/verify_local.sh --tests-only # run only the test lane (skips the
#                                        # fmt/check/clippy/repo lanes; overrides --fast)
#
# Test-lane knobs (environment variables):
#   PI_TEST_PARALLELISM   test binaries executed concurrently (default 4)
#   PI_TEST_TIMEOUT       per-binary wall-clock timeout in seconds (default 900);
#                         on expiry the lane kills the binary's process group
#   PI_TEST_SCOPED        whitespace-separated substrings; only test binaries
#                         whose sanitized name matches any substring are run
#                         (default: all)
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
#   * The full test lane builds every test target once, then executes the
#     resulting binaries in parallel (PI_TEST_PARALLELISM) with per-binary logs
#     under the run directory. The aggregated lane name, exit, and --json shape
#     are unchanged from the historical single `cargo test` invocation.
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
TESTS_ONLY=0
TEST_PARALLELISM="${PI_TEST_PARALLELISM:-4}"
TEST_TIMEOUT="${PI_TEST_TIMEOUT:-900}"
TEST_SCOPED="${PI_TEST_SCOPED:-}"
for arg in "$@"; do
  case "$arg" in
    --fast) FAST=1 ;;
    --json) JSON=1 ;;
    --strict-clippy) STRICT_CLIPPY=1 ;;
    --tests-only) TESTS_ONLY=1 ;;
    -h | --help)
      awk 'NR > 1 { if ($0 ~ /^set -uo pipefail$/) exit; print }' "${BASH_SOURCE[0]}"
      exit 0
      ;;
    *)
      printf 'unknown argument: %s\n' "$arg" >&2
      exit 2
      ;;
  esac
done

if ! [[ "$TEST_PARALLELISM" =~ ^[1-9][0-9]*$ ]]; then
  printf '[gate] ERROR: PI_TEST_PARALLELISM must be a positive integer\n' >&2
  exit 2
fi
if ! [[ "$TEST_TIMEOUT" =~ ^[1-9][0-9]*$ ]]; then
  printf '[gate] ERROR: PI_TEST_TIMEOUT must be a positive integer number of seconds\n' >&2
  exit 2
fi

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

# Test lane: build every test target once, then execute the resulting test
# binaries in parallel. One aggregated lane record keeps the historical name
# `cargo test --locked --all-targets` so --json output and lane accounting are
# unchanged; per-binary detail lands in $LOG_DIR/testbin_<name>.log and in the
# aggregated lane log. Build failures fail the lane; execution preserves
# --no-fail-fast semantics (every binary runs; any non-zero exit fails the
# lane) and kills each binary's process group after PI_TEST_TIMEOUT seconds.
TEST_LANE_NAME="cargo test --locked --all-targets"

run_test_lane() {
  local started_ms ended_ms build_rc exec_rc
  local lane_log="$LOG_DIR/cargo_test_--locked_--all-targets.log"
  local build_log="$LOG_DIR/cargo_test_build.jsonl"
  local binaries="$LOG_DIR/cargo_test_binaries.tsv"
  local pi_exe_file="$LOG_DIR/cargo_test_pi_exe"

  started_ms=$(($(date +%s) * 1000))
  printf '[gate] %s (log: %s)\n' "$TEST_LANE_NAME" "$lane_log"
  : >"$lane_log"

  # Build phase: compile every test target the `cargo test --all-targets`
  # invocation covers (lib/bin unittests, integration tests, example unittests,
  # and bench targets; doctests are not part of --all-targets and stay out).
  # The JSON artifact stream is teed into the lane log and parsed below.
  "${ENV[@]}" cargo test --locked --all-targets --no-run --message-format=json \
    2>&1 | tee "$build_log" >>"$lane_log"
  build_rc=${PIPESTATUS[0]}
  if [ "$build_rc" -ne 0 ]; then
    printf '[gate]   ✗ test-target build failed (cargo exit %d); see %s\n' \
      "$build_rc" "$build_log" >&2
    ended_ms=$(($(date +%s) * 1000))
    record_lane "$TEST_LANE_NAME" 1 "$((ended_ms - started_ms))"
    return
  fi

  # Enumeration phase: select the test executables cargo would run, apply
  # PI_TEST_SCOPED, and locate the pi binary for CARGO_BIN_EXE_pi.
  if ! PI_TEST_SCOPED="$TEST_SCOPED" python3 - "$build_log" "$binaries" "$pi_exe_file" <<'PY'
import json, os, re, sys

build_log, out_tsv, out_piexe = sys.argv[1], sys.argv[2], sys.argv[3]
scoped = os.environ.get("PI_TEST_SCOPED", "").split()
seen: set[str] = set()
units: list[tuple[str, str]] = []
# CARGO_BIN_EXE_pi must name the real `pi` binary (the non-test-profile bin
# build), not the src/main.rs unittest harness. Prefer a profile.test==False
# artifact; fall back to any pi bin build if the real one was not produced.
pi_exe = ""
pi_bin_fallback = ""

with open(build_log, encoding="utf-8", errors="replace") as stream:
    for raw in stream:
        raw = raw.strip()
        if not raw.startswith("{"):
            continue
        try:
            message = json.loads(raw)
        except ValueError:
            continue
        if message.get("reason") != "compiler-artifact":
            continue
        executable = message.get("executable")
        if not executable:
            continue
        target = message.get("target") or {}
        kinds = target.get("kind") or []
        profile = message.get("profile") or {}
        is_test_profile = bool(profile.get("test"))
        manifest = os.path.dirname(message.get("manifest_path") or "")
        if kinds == ["bin"] and target.get("name") == "pi":
            if not is_test_profile:
                pi_exe = executable
            elif not pi_bin_fallback:
                pi_bin_fallback = executable
        # `cargo test --all-targets` runs exactly the artifacts built under the
        # test profile that carry an executable: lib/bin unittests, integration
        # tests, example unittests, and bench targets. Doctests are not part of
        # --all-targets and produce no executable here, so they stay excluded.
        if not is_test_profile:
            continue
        source = target.get("src_path") or ""
        if manifest and source:
            relative = os.path.relpath(source, manifest)
        else:
            relative = target.get("name") or "unknown"
        # Mirror cargo's own labels: "unittests <src>" for lib/bin/example test
        # units, plain target-relative paths for tests/ and benches/.
        label = ("unittests " + relative) if kinds in (["lib"], ["bin"], ["example"]) else relative
        label = re.sub(r"[^a-zA-Z0-9._-]", "_", label)
        if executable in seen:
            continue
        seen.add(executable)
        units.append((label, executable))

if not pi_exe:
    pi_exe = pi_bin_fallback

selected = [
    unit for unit in units
    if not scoped or any(part in unit[0] for part in scoped)
]
if scoped and not selected:
    print(
        f"[gate]   ✗ PI_TEST_SCOPED matched no test binaries: {' '.join(scoped)}",
        file=sys.stderr,
    )
    sys.exit(1)

with open(out_tsv, "w", encoding="utf-8") as stream:
    for label, executable in selected:
        stream.write(f"{label}\t{executable}\n")
with open(out_piexe, "w", encoding="utf-8") as stream:
    stream.write(pi_exe)
print(f"[gate]   selected {len(selected)} of {len(units)} test binaries")
PY
  then
    ended_ms=$(($(date +%s) * 1000))
    record_lane "$TEST_LANE_NAME" 1 "$((ended_ms - started_ms))"
    return
  fi

  # Execute phase: run the selected binaries in parallel groups, stream each
  # one's output into its own log plus the aggregated lane log, and fail the
  # lane if any binary exits non-zero or exceeds its timeout.
  # The shell ENV array hands PI_PROVIDER_REPLAY_GIT_COMMIT to cargo as an
  # `env` argument prefix; that never reaches os.environ, so forward the same
  # computed COMMIT explicitly (empty on git failure, matching the ENV array).
  PI_TEST_CARGO_BIN="$(cat "$pi_exe_file" 2>/dev/null || true)" \
  PI_TEST_REPLAY_COMMIT="${COMMIT:-}" \
  python3 - "$binaries" "$lane_log" "$TEST_PARALLELISM" "$TEST_TIMEOUT" <<'PY'
import concurrent.futures
import os
import select
import signal
import subprocess
import sys
import threading
import time

binaries_path, lane_log_path = sys.argv[1], sys.argv[2]
parallelism = int(sys.argv[3])
timeout = float(sys.argv[4])
log_dir = os.path.dirname(os.path.abspath(lane_log_path))

# Same scrubbing the shell lanes apply via `env -u`. PI_GATE_SOURCE_ID is
# exported by the cache coordinator and passes through untouched;
# PI_PROVIDER_REPLAY_GIT_COMMIT is NOT in os.environ (the shell ENV array hands
# it to cargo as an `env` argument prefix), so it is forwarded explicitly below
# via PI_TEST_REPLAY_COMMIT.
scrubbed = {
    "PI_MODEL", "PI_PROVIDER", "PI_CODING_AGENT", "PI_SESSION_FILE",
    "PI_SESSION_ID", "PI_MANAGED_INSTALL_ROOT", "PI_REASONING_LEVEL",
}
child_env = {key: value for key, value in os.environ.items() if key not in scrubbed}
child_env["RUST_MIN_STACK"] = "16777216"
child_env["CARGO_INCREMENTAL"] = "0"
cargo_bin = os.environ.get("PI_TEST_CARGO_BIN", "")
if cargo_bin:
    child_env["CARGO_BIN_EXE_pi"] = cargo_bin
# The shell ENV array passes the replay commit to cargo as an `env` argument
# prefix, which never lands in os.environ; the gate forwards it via
# PI_TEST_REPLAY_COMMIT so these binaries resolve the same authoritative commit
# (bd-0ngnq). Empty (git failure) is skipped, matching the ENV array's behavior.
replay_commit = os.environ.get("PI_TEST_REPLAY_COMMIT", "")
if replay_commit:
    child_env["PI_PROVIDER_REPLAY_GIT_COMMIT"] = replay_commit

lane_lock = threading.Lock()
lane_stream = open(lane_log_path, "a", encoding="utf-8", errors="replace")
stop = threading.Event()
running: dict[int, subprocess.Popen] = {}
running_lock = threading.Lock()


def emit(line: str) -> None:
    with lane_lock:
        lane_stream.write(line + "\n")
        lane_stream.flush()


def kill_group(proc: subprocess.Popen, sig: int) -> None:
    try:
        os.killpg(os.getpgid(proc.pid), sig)
    except (ProcessLookupError, PermissionError, OSError):
        pass


def on_signal(signum, _frame):
    stop.set()
    with running_lock:
        procs = list(running.values())
    for proc in procs:
        kill_group(proc, signal.SIGTERM)


signal.signal(signal.SIGINT, on_signal)
signal.signal(signal.SIGTERM, on_signal)


def run_one(label: str, executable: str) -> bool:
    log_path = os.path.join(log_dir, f"testbin_{label}.log")
    proc = subprocess.Popen(
        [executable],
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        env=child_env,
        start_new_session=True,
    )
    with running_lock:
        running[proc.pid] = proc
    started = time.monotonic()
    deadline = started + timeout
    timed_out = False
    rc = -1
    fd = proc.stdout.fileno()
    log_stream = open(log_path, "wb")
    pending = b""
    try:
        while True:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                timed_out = True
                break
            if stop.is_set():
                kill_group(proc, signal.SIGTERM)
            ready, _, _ = select.select([fd], [], [], min(remaining, 1.0))
            if not ready:
                continue
            chunk = os.read(fd, 65536)
            if not chunk:
                break
            pending += chunk
            complete: list[bytes] = []
            while b"\n" in pending:
                line, pending = pending.split(b"\n", 1)
                log_stream.write(line + b"\n")
                complete.append(line)
            log_stream.flush()
            if complete:
                # Mirror child output into the aggregated lane log so the
                # historical log contents (including the lib unittests source
                # witness line) survive the parallelized lane.
                emit(b"\n".join(complete).decode("utf-8", "replace"))
        if timed_out:
            kill_group(proc, signal.SIGKILL)
            while os.read(fd, 65536):
                pass
        rc = proc.wait()
        if pending:
            log_stream.write(pending)
            log_stream.flush()
    finally:
        with running_lock:
            running.pop(proc.pid, None)
        log_stream.close()
    elapsed = time.monotonic() - started
    if timed_out:
        result = f"[gate]   ✗ {label} (timed out after {timeout:g}s; process group killed)"
        ok = False
    elif rc == 0:
        result = f"[gate]   ✓ {label} ({elapsed:.1f}s)"
        ok = True
    else:
        result = f"[gate]   ✗ {label} (exit {rc}, {elapsed:.1f}s)"
        ok = False
    print(result, flush=True)
    emit(result)
    return ok


units: list[tuple[str, str]] = []
with open(binaries_path, encoding="utf-8") as stream:
    for raw in stream:
        raw = raw.rstrip("\n")
        if not raw:
            continue
        label, _, executable = raw.partition("\t")
        units.append((label, executable))

if not units:
    print("[gate]   ✗ no test binaries to run", file=sys.stderr)
    sys.exit(1)

passed = 0
failed: list[str] = []
with concurrent.futures.ThreadPoolExecutor(max_workers=parallelism) as pool:
    futures = {pool.submit(run_one, label, executable): label for label, executable in units}
    for future in concurrent.futures.as_completed(futures):
        label = futures[future]
        try:
            if future.result():
                passed += 1
            else:
                failed.append(label)
        except Exception as exc:
            failed.append(label)
            line = f"[gate]   ✗ {label} (executor error: {exc!r})"
            print(line, flush=True)
            emit(line)

summary = f"[gate]   test binaries: {passed} passed, {len(failed)} failed of {len(units)}"
print(summary, flush=True)
emit(summary)
if failed:
    shown = ", ".join(failed[:25])
    more = f" (+{len(failed) - 25} more)" if len(failed) > 25 else ""
    detail = f"[gate]   failed binaries: {shown}{more}"
    print(detail, flush=True)
    emit(detail)
lane_stream.close()
sys.exit(1 if failed or stop.is_set() else 0)
PY
  exec_rc=$?

  ended_ms=$(($(date +%s) * 1000))
  if [ "$exec_rc" -ne 0 ]; then
    printf '[gate]   ✗ %s\n' "$TEST_LANE_NAME"
  else
    printf '[gate]   ✓ %s\n' "$TEST_LANE_NAME"
  fi
  record_lane "$TEST_LANE_NAME" "$exec_rc" "$((ended_ms - started_ms))"
}

# 1-3. Formatting, compiler, and lint gates (skipped by --tests-only).
if [ "$TESTS_ONLY" -eq 0 ]; then
  run_lane "cargo fmt --check" cargo fmt --check
  run_lane "cargo check --locked --all-targets" \
    cargo check --locked --all-targets --keep-going --message-format short
  run_clippy_lane
fi

# 4. Full test suite. --fast skips it; --tests-only runs only it.
if [ "$FAST" -eq 0 ] || [ "$TESTS_ONLY" -eq 1 ]; then
  run_test_lane
fi

# Maintained repository invariants remain mandatory on full and --fast runs;
# --tests-only skips them.
if [ "$TESTS_ONLY" -eq 0 ]; then
  run_lane "module reachability" python3 scripts/check_module_reachability.py
  run_lane "fixture read patience" python3 scripts/check_fixture_read_patience.py
  run_lane "build-cache helper tests" python3 scripts/test_build_cache.py
  SOURCE_CHECK=(python3 scripts/build_cache.py check-source "$LOG_DIR")
  if [ "$FAST" -eq 1 ]; then SOURCE_CHECK+=(--fast); fi
  run_lane "compiled source identity" "${SOURCE_CHECK[@]}"
fi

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
