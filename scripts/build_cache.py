#!/usr/bin/env python3
"""Shared, advisory coordination for Pi's local Cargo target cache."""

from __future__ import annotations

import argparse
import datetime as dt
import decimal
import errno
import fcntl
import hashlib
import json
import os
import platform
import re
import shlex
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
import time
from dataclasses import dataclass
from pathlib import Path
from typing import Callable, Mapping, Sequence


LOCK_NAME = "pi-agent-rust-build-cache.lock"
RUN_PREFIX = "pi-verify-local."
WARN_ENV = "PI_CARGO_CACHE_WARN_GIB"
DEFAULT_WARN_GIB = decimal.Decimal("100")
PROCESS_TOOL_NAMES = {"cargo", "cargo-clippy", "rustc", "rustdoc", "clippy-driver"}
PROFILE_NAMES = ("dev", "test")
HELPER_PATH = Path(__file__).resolve()


class CacheError(RuntimeError):
    """A cache operation cannot proceed safely."""


class BusyLeaseError(CacheError):
    """Another cooperating gate or maintenance operation owns the lease."""


@dataclass(frozen=True)
class CacheLayout:
    worktree_root: Path
    main_root: Path
    common_git_dir: Path
    target: Path
    lock_path: Path


@dataclass(frozen=True)
class PinnedToolchain:
    channel: str
    bin_dir: Path
    cargo: Path
    rustc: Path


def _run_git(arguments: Sequence[str], cwd: Path) -> str:
    result = subprocess.run(
        ["git", *arguments],
        cwd=str(cwd),
        check=False,
        text=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )
    if result.returncode != 0:
        detail = result.stderr.strip() or f"git exited {result.returncode}"
        raise CacheError(f"cannot resolve the shared checkout with git: {detail}")
    return result.stdout.strip()


def _worktree_paths(list_output: str) -> list[Path]:
    paths: list[Path] = []
    for block in list_output.strip().split(chr(10) * 2):
        lines = block.splitlines()
        if not lines or any(
            line == "bare" or line.startswith("prunable ") for line in lines
        ):
            continue
        worktree = next(
            (
                line[len("worktree ") :]
                for line in lines
                if line.startswith("worktree ")
            ),
            None,
        )
        if worktree is not None:
            paths.append(Path(worktree).resolve())
    return paths


def _has_project_inputs(root: Path) -> bool:
    return all(
        (root / name).is_file()
        for name in ("Cargo.toml", "Cargo.lock", "scripts/verify_local.sh")
    )


def locate_main_checkout(
    cwd: Path,
    git_runner: Callable[[Sequence[str], Path], str] = _run_git,
) -> tuple[Path, Path, Path]:
    """Return current worktree, common Git directory, and its main worktree.

    Git's worktree list is used rather than assuming that the common Git
    directory's parent is the source root (which is not true for submodules).
    The main worktree is the entry whose git-dir resolves to git-common-dir.
    """
    cwd = cwd.resolve()
    worktree_root = Path(git_runner(["rev-parse", "--show-toplevel"], cwd)).resolve()
    common_git_dir = Path(
        git_runner(
            ["rev-parse", "--path-format=absolute", "--git-common-dir"],
            worktree_root,
        )
    ).resolve()
    if not common_git_dir.is_dir():
        raise CacheError(f"Git common directory is not accessible: {common_git_dir}")

    listing = git_runner(["worktree", "list", "--porcelain"], worktree_root)
    main_candidates: list[Path] = []
    for candidate in _worktree_paths(listing):
        git_dir_text = git_runner(
            ["-C", str(candidate), "rev-parse", "--path-format=absolute", "--git-dir"],
            worktree_root,
        )
        if Path(git_dir_text).resolve() == common_git_dir and _has_project_inputs(
            candidate
        ):
            main_candidates.append(candidate)

    if len(main_candidates) != 1:
        raise CacheError(
            "could not identify exactly one main project worktree from "
            f"git-common-dir {common_git_dir} (found {len(main_candidates)})"
        )
    main_root = main_candidates[0]
    if not _has_project_inputs(worktree_root):
        raise CacheError(
            f"current worktree lacks expected Cargo project inputs: {worktree_root}"
        )
    return worktree_root, common_git_dir, main_root


def _canonical_target(main_root: Path) -> Path:
    raw_target = main_root / "target"
    if raw_target.is_symlink():
        raise CacheError(f"refusing symlink target directory: {raw_target}")
    target = raw_target.resolve(strict=False)
    expected = main_root.resolve() / "target"
    if target != expected:
        raise CacheError(
            f"target path resolves outside the canonical checkout: {target}"
        )
    return target


def resolve_cache_layout(
    cwd: Path | str,
    environ: Mapping[str, str] | None = None,
    git_runner: Callable[[Sequence[str], Path], str] = _run_git,
) -> CacheLayout:
    environment = os.environ if environ is None else environ
    worktree_root, common_git_dir, main_root = locate_main_checkout(
        Path(cwd), git_runner
    )
    target = _canonical_target(main_root)

    if "CARGO_TARGET_DIR" in environment:
        value = environment["CARGO_TARGET_DIR"]
        if not value:
            raise CacheError(
                "CARGO_TARGET_DIR is explicitly empty; "
                "expected the canonical shared target"
            )
        override = Path(value)
        if not override.is_absolute():
            override = worktree_root / override
        if override.resolve(strict=False) != target:
            raise CacheError(
                "conflicting CARGO_TARGET_DIR override: "
                f"{override.resolve(strict=False)}; canonical shared target is {target}"
            )

    return CacheLayout(
        worktree_root=worktree_root,
        main_root=main_root,
        common_git_dir=common_git_dir,
        target=target,
        lock_path=common_git_dir / LOCK_NAME,
    )


class CacheLease:
    """Nonblocking advisory flock; the lock file is persistent and never unlinked."""

    def __init__(self, lock_path: Path):
        self.lock_path = lock_path
        self.fd: int | None = None

    def __enter__(self) -> "CacheLease":
        if self.lock_path.is_symlink():
            raise CacheError(f"refusing symlink cache lock: {self.lock_path}")
        flags = os.O_CREAT | os.O_RDWR
        flags |= getattr(os, "O_CLOEXEC", 0)
        flags |= getattr(os, "O_NOFOLLOW", 0)
        try:
            fd = os.open(self.lock_path, flags, 0o600)
        except OSError as exc:
            raise CacheError(
                f"cannot open shared cache lease {self.lock_path}: {exc}"
            ) from exc
        os.set_inheritable(fd, False)
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except OSError as exc:
            os.close(fd)
            if exc.errno in (errno.EACCES, errno.EAGAIN):
                raise BusyLeaseError(
                    f"shared cache lease is busy: {self.lock_path}; "
                    "wait for the owner to finish"
                ) from exc
            raise CacheError(
                f"cannot acquire shared cache lease {self.lock_path}: {exc}"
            ) from exc
        self.fd = fd
        return self

    def __exit__(self, exc_type: object, exc: object, traceback: object) -> None:
        fd, self.fd = self.fd, None
        if fd is not None:
            try:
                fcntl.flock(fd, fcntl.LOCK_UN)
            finally:
                os.close(fd)


def _utc_now() -> str:
    return dt.datetime.now(dt.timezone.utc).isoformat()


def _run_capture(
    argv: Sequence[str],
    *,
    cwd: Path | None = None,
    env: Mapping[str, str] | None = None,
) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        list(argv),
        cwd=str(cwd) if cwd is not None else None,
        env=dict(env) if env is not None else None,
        check=False,
        text=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )


def _du_bytes(
    target: Path, runner: Callable[..., subprocess.CompletedProcess[str]]
) -> int:
    result = runner(["du", "-sk", str(target)])
    if result.returncode != 0:
        detail = result.stderr.strip() or f"du exited {result.returncode}"
        raise CacheError(f"could not measure target size: {detail}")
    match = re.match(r"^\s*(\d+)\s+", result.stdout)
    if match is None:
        raise CacheError("du returned an unparseable target-size result")
    return int(match.group(1)) * 1024


def measure_cache(
    target: Path,
    *,
    runner: Callable[..., subprocess.CompletedProcess[str]] = _run_capture,
    disk_usage: Callable[
        [str | os.PathLike[str]], shutil._ntuple_diskusage
    ] = shutil.disk_usage,
) -> dict[str, object]:
    """Measure allocated target bytes and containing-volume free bytes.

    An absent cache is explicitly absent with size_bytes=null, never a zero-size
    measurement. Errors remain visible as error states.
    """
    result: dict[str, object] = {
        "captured_at_utc": _utc_now(),
        "target": str(target),
        "size_state": "unknown",
        "size_bytes": None,
        "free_state": "unknown",
        "free_bytes": None,
        "errors": [],
    }
    errors: list[str] = result["errors"]  # type: ignore[assignment]
    try:
        if target.is_symlink():
            raise CacheError("target became a symlink during measurement")
        if not target.exists():
            result["size_state"] = "absent"
        elif not target.is_dir():
            result["size_state"] = "error"
            errors.append("target exists but is not a directory")
        else:
            result["size_bytes"] = _du_bytes(target, runner)
            result["size_state"] = "measured"
    except (OSError, CacheError) as exc:
        result["size_state"] = "error"
        errors.append(str(exc))

    try:
        usage = disk_usage(target.parent)
        result["free_bytes"] = int(usage.free)
        result["free_state"] = "measured"
    except OSError as exc:
        result["free_state"] = "error"
        errors.append(f"could not measure free disk space at {target.parent}: {exc}")
    return result


def _file_identity(path: Path) -> dict[str, object]:
    try:
        digest = hashlib.sha256(path.read_bytes()).hexdigest()
    except FileNotFoundError:
        return {"path": str(path), "state": "missing", "sha256": None}
    except OSError as exc:
        return {"path": str(path), "state": "error", "sha256": None, "error": str(exc)}
    return {"path": str(path), "state": "measured", "sha256": digest}


def _is_executable_file(path: Path) -> bool:
    return path.is_file() and os.access(path, os.X_OK)


def _pinned_channel(path: Path) -> str:
    try:
        contents = path.read_text(encoding="utf-8")
    except OSError as exc:
        raise CacheError(f"cannot read pinned toolchain file {path}: {exc}") from exc
    match = re.search(r'(?m)^\s*channel\s*=\s*"([^"]+)"\s*(?:#.*)?$', contents)
    if match is None:
        raise CacheError(f"no pinned channel found in {path}")
    return match.group(1)


def resolve_pinned_toolchain(
    layout: CacheLayout,
    environ: Mapping[str, str] | None = None,
    *,
    toolchains_root: Path | None = None,
    runner: Callable[..., subprocess.CompletedProcess[str]] = _run_capture,
    which: Callable[..., str | None] = shutil.which,
) -> PinnedToolchain:
    """Resolve the rust-toolchain.toml channel, never ambient Cargo/Rust binaries."""
    environment = os.environ if environ is None else environ
    channel = _pinned_channel(layout.main_root / "rust-toolchain.toml")
    worktree_channel = _pinned_channel(layout.worktree_root / "rust-toolchain.toml")
    if worktree_channel != channel:
        raise CacheError(
            "worktree Rust toolchain pin differs from the shared-cache main checkout"
        )
    home = Path(environment.get("HOME") or Path.home())
    root = toolchains_root or (home / ".rustup" / "toolchains")
    host = platform.machine().lower()
    if sys.platform == "darwin":
        triple = "aarch64-apple-darwin" if host in {"arm64", "aarch64"} else "x86_64-apple-darwin"
    elif sys.platform.startswith("linux"):
        triple = "aarch64-unknown-linux-gnu" if host in {"arm64", "aarch64"} else "x86_64-unknown-linux-gnu"
    else:
        triple = ""
    candidates = ([root / f"{channel}-{triple}" / "bin"] if triple else [])
    candidates.append(root / channel / "bin")

    def toolchain_from_paths(cargo: Path, rustc: Path) -> PinnedToolchain | None:
        cargo = cargo.resolve()
        rustc = rustc.resolve()
        if not _is_executable_file(cargo) or not _is_executable_file(rustc):
            return None
        if cargo.parent != rustc.parent:
            return None
        return PinnedToolchain(channel, cargo.parent, cargo, rustc)

    for candidate in candidates:
        selected = toolchain_from_paths(candidate / "cargo", candidate / "rustc")
        if selected is not None:
            return selected

    rustup = which("rustup", path=environment.get("PATH"))
    if rustup is not None:
        resolved: dict[str, Path] = {}
        for executable in ("cargo", "rustc"):
            result = runner(
                [rustup, "which", "--toolchain", channel, executable],
                env=environment,
            )
            if result.returncode != 0 or not result.stdout.strip():
                break
            resolved[executable] = Path(result.stdout.strip())
        if set(resolved) == {"cargo", "rustc"}:
            selected = toolchain_from_paths(resolved["cargo"], resolved["rustc"])
            if selected is not None:
                return selected
    raise CacheError(
        f"pinned Rust toolchain {channel!r} could not be established; "
        "install it with rustup or restore its toolchain bin directory"
    )


FINGERPRINT_OVERRIDE_KEYS = {
    "RUSTFLAGS",
    "CARGO_ENCODED_RUSTFLAGS",
    "CARGO_BUILD_TARGET",
    "RUSTC",
    "RUSTC_WRAPPER",
    "RUSTC_WORKSPACE_WRAPPER",
    "RUSTDOC",
    "RUSTDOCFLAGS",
    "RUSTUP_TOOLCHAIN",
    "RUSTUP_HOME",
    "CARGO_HOME",
    "CARGO",
    "CARGO_BUILD_RUSTC",
    "CARGO_BUILD_RUSTC_WRAPPER",
    "RUSTC_BOOTSTRAP",
    "CC",
    "CXX",
    "AR",
    "CFLAGS",
    "CPPFLAGS",
    "CXXFLAGS",
    "LDFLAGS",
}


def validate_build_environment(environ: Mapping[str, str]) -> None:
    rejected = {key for key in FINGERPRINT_OVERRIDE_KEYS if key in environ}
    rejected.update(
        key
        for key in environ
        if key.startswith("CARGO_PROFILE_")
        or (key.startswith("CARGO_TARGET_") and key != "CARGO_TARGET_DIR")
    )
    if "CARGO_BUILD_JOBS" in environ and environ["CARGO_BUILD_JOBS"] != "2":
        rejected.add("CARGO_BUILD_JOBS")
    if "CARGO_INCREMENTAL" in environ and environ["CARGO_INCREMENTAL"] != "0":
        rejected.add("CARGO_INCREMENTAL")
    if rejected:
        names = ", ".join(sorted(rejected))
        raise CacheError(
            "unsupported build-affecting environment override(s) present: "
            f"{names}; values are withheld"
        )


def _environment_identity(environ: Mapping[str, str]) -> dict[str, object]:
    keys = {
        "RUSTFLAGS",
        "CARGO_ENCODED_RUSTFLAGS",
        "CARGO_BUILD_JOBS",
        "CARGO_BUILD_TARGET",
        "CARGO_INCREMENTAL",
        "CARGO_TARGET_DIR",
        "RUSTC",
        "RUSTC_WRAPPER",
        "RUSTC_WORKSPACE_WRAPPER",
        "RUSTDOC",
        "RUSTUP_TOOLCHAIN",
        "CARGO_HOME",
        "HOME",
        "PATH",
        *FINGERPRINT_OVERRIDE_KEYS,
    }
    keys.update(key for key in environ if key.startswith("CARGO_PROFILE_") or key.startswith("CARGO_TARGET_"))
    return {
        key: {
            "present": key in environ,
            "sha256": hashlib.sha256(environ[key].encode()).hexdigest() if key in environ else None,
        }
        for key in sorted(keys)
    }


def _cargo_config_identities(
    root: Path, home: Path | None = None
) -> list[dict[str, object]]:
    paths: list[Path] = []
    for directory in (root, *root.parents):
        paths.extend((directory / ".cargo" / "config.toml", directory / ".cargo" / "config"))
    home_cargo = (home or Path.home()) / ".cargo"
    paths.extend((home_cargo / "config.toml", home_cargo / "config"))
    unique = dict.fromkeys(path.resolve(strict=False) for path in paths)
    return [_file_identity(path) for path in unique]


def _version_identity(executable: Path, runner=_run_capture) -> dict[str, object]:
    path = executable.resolve()
    try:
        result = runner([str(path), "--version", "--verbose"])
    except OSError as exc:
        return {"path": str(path), "state": "error", "error": str(exc)}
    if result.returncode != 0:
        return {
            "path": str(path),
            "state": "error",
            "error": result.stderr.strip() or f"exited {result.returncode}",
        }
    return {"path": str(path), "state": "measured", "version": result.stdout.strip()}


def configuration_identity(
    layout: CacheLayout,
    environ: Mapping[str, str] | None = None,
    toolchain: PinnedToolchain | None = None,
    *,
    runner: Callable[..., subprocess.CompletedProcess[str]] = _run_capture,
) -> dict[str, object]:
    environment = os.environ if environ is None else environ
    validate_build_environment(environment)
    selected = toolchain or resolve_pinned_toolchain(layout, environment)
    cargo_version = _version_identity(selected.cargo, runner)
    rustc_version = _version_identity(selected.rustc, runner)
    if cargo_version["state"] != "measured" or rustc_version["state"] != "measured":
        raise CacheError("pinned Cargo/rustc version identity could not be established")
    root = layout.worktree_root
    files = [
        root / "rust-toolchain.toml",
        root / "Cargo.toml",
        root / "Cargo.lock",
        root / ".cargo" / "config.toml",
    ]
    return {
        "captured_at_utc": _utc_now(),
        "worktree_root": str(root),
        "main_checkout": str(layout.main_root),
        "canonical_target": str(layout.target),
        "toolchain_config": _file_identity(files[0]),
        "manifest": _file_identity(files[1]),
        "lockfile": _file_identity(files[2]),
        "cargo_config": _file_identity(files[3]),
        "cargo_config_hierarchy": _cargo_config_identities(
            root, Path(environment.get("HOME") or Path.home())
        ),
        "toolchain": {"channel": selected.channel, "bin_dir": str(selected.bin_dir)},
        "rustc": rustc_version,
        "cargo": cargo_version,
        "build_environment": _environment_identity(environment),
        "profiles": {"check": "dev", "clippy": "dev", "test": "test"},
        "features": "default (no --features, --all-features, or --no-default-features)",
        "build_jobs_policy": 2,
        "incremental_policy": False,
        "debug_policy": "line-tables-only (dev/test)",
    }


def _write_json_new(path: Path, value: object) -> None:
    with path.open("x", encoding="utf-8") as handle:
        json.dump(value, handle, indent=2, sort_keys=True)
        handle.write("\n")
        handle.flush()
        os.fsync(handle.fileno())


def _threshold_bytes(environ: Mapping[str, str]) -> int:
    raw = environ.get(WARN_ENV, str(DEFAULT_WARN_GIB))
    try:
        gib = decimal.Decimal(raw)
    except decimal.InvalidOperation as exc:
        raise CacheError(f"{WARN_ENV} must be a positive number of GiB") from exc
    if not gib.is_finite() or gib <= 0:
        raise CacheError(f"{WARN_ENV} must be a positive number of GiB")
    return int(gib * (1024**3))


def _format_gib(value: int) -> str:
    return f"{decimal.Decimal(value) / decimal.Decimal(1024**3):.1f} GiB"


def _warn_if_large(snapshot: Mapping[str, object], threshold: int, phase: str) -> None:
    if snapshot.get("size_state") == "measured":
        size = int(snapshot["size_bytes"])  # type: ignore[arg-type]
        if size >= threshold:
            print(
                f"\n*** CACHE SIZE WARNING ({phase}): shared Cargo target is "
                f"{_format_gib(size)}; advisory threshold is {_format_gib(threshold)}. "
                "The gate will continue; no pruning or cancellation "
                "is automatic. ***\n",
                file=sys.stderr,
                flush=True,
            )
    elif snapshot.get("size_state") in {"error", "unknown"}:
        print(
            f"\n*** CACHE SIZE UNKNOWN ({phase}): "
            f"{'; '.join(snapshot.get('errors', [])) or 'no size measurement'}; "
            "this is not a clean-cache result. ***\n",
            file=sys.stderr,
            flush=True,
        )


def _new_run_dir(environ: Mapping[str, str]) -> Path:
    tmp_root = Path(environ.get("TMPDIR") or "/tmp")
    if not tmp_root.is_dir():
        raise CacheError(f"temporary directory is not accessible: {tmp_root}")
    return Path(tempfile.mkdtemp(prefix=RUN_PREFIX, dir=tmp_root)).resolve()


def _ps_command(
    pid: int, runner: Callable[..., subprocess.CompletedProcess[str]]
) -> str:
    result = runner(["ps", "-ww", "-p", str(pid), "-o", "command="])
    if result.returncode != 0 or not result.stdout.strip():
        raise CacheError(f"cannot inspect cache helper parent pid {pid} with ps")
    return result.stdout.strip()


def check_cooperative_parent_entry(parent_pid_text: str, ps_runner=_run_capture) -> None:
    """Best-effort guard against accidental direct entry, not a security boundary."""
    try:
        parent_pid = int(parent_pid_text)
    except (TypeError, ValueError) as exc:
        raise CacheError(
            "coordinated gate entry has no valid helper-parent pid"
        ) from exc
    command = _ps_command(parent_pid, ps_runner)
    try:
        tokens = shlex.split(command)
    except ValueError as exc:
        raise CacheError(
            "could not parse cache-helper parent command for the cooperative entry check"
        ) from exc
    helper_tokens: list[Path] = []
    for token in tokens:
        candidate = Path(token)
        if candidate.name == HELPER_PATH.name:
            try:
                helper_tokens.append(candidate.resolve())
            except OSError:
                continue
    if HELPER_PATH not in helper_tokens or "gate" not in tokens:
        raise CacheError(
            "refusing internal gate entry: immediate parent command does not appear to be "
            "scripts/build_cache.py gate"
        )


def _group_exists(pgid: int) -> bool:
    try:
        os.killpg(pgid, 0)
    except ProcessLookupError:
        return False
    except PermissionError:
        return True
    return True


def _wait_for_process_group(pgid: int) -> None:
    while _group_exists(pgid):
        time.sleep(0.05)


def run_child_and_wait(
    command: Sequence[str],
    *,
    cwd: Path,
    env: Mapping[str, str],
    popen: Callable[..., subprocess.Popen[bytes]] = subprocess.Popen,
) -> int:
    """Retain the caller's lease until the owned child process group is gone."""
    proc: subprocess.Popen[bytes] | None = None
    received: list[int] = []
    pending_before_spawn: list[int] = []
    starting = True
    previous: dict[int, object] = {}

    def signal_group(signum: int) -> None:
        if proc is not None and _group_exists(proc.pid):
            try:
                os.killpg(proc.pid, signum)
            except ProcessLookupError:
                pass

    def forward(signum: int, _frame: object) -> None:
        received.append(signum)
        if proc is None or starting:
            pending_before_spawn.append(signum)
        else:
            signal_group(signum)

    is_main_thread = threading.current_thread() is threading.main_thread()
    if is_main_thread:
        for signum in (signal.SIGINT, signal.SIGTERM, signal.SIGHUP):
            previous[signum] = signal.signal(signum, forward)
    try:
        proc = popen(
            list(command),
            cwd=str(cwd),
            env=dict(env),
            close_fds=True,
            start_new_session=True,
        )
        # Signals received before Popen returned were recorded rather than lost.
        # Flip the phase first: later signals forward directly and cannot be
        # duplicated by this replay.
        starting = False
        for signum in pending_before_spawn:
            signal_group(signum)
        pending_before_spawn.clear()
        returncode = proc.wait()
        _wait_for_process_group(proc.pid)
    finally:
        if is_main_thread:
            for signum, handler in previous.items():
                signal.signal(signum, handler)  # type: ignore[arg-type]
    if received and returncode == 0:
        return 128 + received[-1]
    if returncode < 0:
        return 128 + (-returncode)
    return returncode


def _snapshot_is_complete(snapshot: Mapping[str, object]) -> bool:
    return (
        snapshot.get("size_state") in {"measured", "absent"}
        and snapshot.get("free_state") == "measured"
    )


def run_gate(
    script: Path, gate_args: Sequence[str], *, environ: Mapping[str, str] | None = None
) -> int:
    environment = dict(os.environ if environ is None else environ)
    layout = resolve_cache_layout(Path.cwd(), environment)
    toolchain = resolve_pinned_toolchain(layout, environment)
    threshold = _threshold_bytes(environment)
    run_dir = _new_run_dir(environment)
    print(f"[gate] cache lease: {layout.lock_path}", flush=True)
    print(f"[gate] canonical CARGO_TARGET_DIR: {layout.target}", flush=True)
    print(f"[gate] pinned toolchain {toolchain.channel}: {toolchain.bin_dir}", flush=True)
    print(f"[gate] cache reports: {run_dir}", flush=True)

    with CacheLease(layout.lock_path):
        received: list[int] = []
        previous: dict[int, object] = {}
        is_main_thread = threading.current_thread() is threading.main_thread()

        def defer_signal(signum: int, _frame: object) -> None:
            received.append(signum)

        if is_main_thread:
            for signum in (signal.SIGINT, signal.SIGTERM, signal.SIGHUP):
                previous[signum] = signal.signal(signum, defer_signal)
        try:
            identity = configuration_identity(layout, environment, toolchain)
            source_id = gate_source_id(layout.worktree_root)
            identity["gate_source_id"] = source_id
            _write_json_new(run_dir / "cache-identity.json", identity)
            before = measure_cache(layout.target)
            _write_json_new(run_dir / "cache-before.json", before)
            _warn_if_large(before, threshold, "before")
            if not _snapshot_is_complete(before):
                print(
                    "[gate] refusing to start: pre-gate cache/disk report is "
                    f"incomplete; see {run_dir / 'cache-before.json'}",
                    file=sys.stderr,
                    flush=True,
                )
                return 74

            child_env = _clean_env(layout, environment, toolchain)
            child_env["PI_BUILD_CACHE_RUN_DIR"] = str(run_dir)
            child_env["PI_GATE_SOURCE_ID"] = source_id
            command = [str(script), "--cache-coordinated", *gate_args]
            if received:
                child_exit = 128 + received[-1]
            else:
                try:
                    child_exit = run_child_and_wait(
                        command, cwd=layout.worktree_root, env=child_env
                    )
                except OSError as exc:
                    child_exit = 127
                    print(
                        f"[gate] could not start validation script: {exc}",
                        file=sys.stderr,
                        flush=True,
                    )

            after = measure_cache(layout.target)
            if received and child_exit == 0:
                child_exit = 128 + received[-1]
            after["gate_exit_code"] = child_exit
            try:
                _write_json_new(run_dir / "cache-after.json", after)
            except OSError as exc:
                print(
                    f"[gate] ERROR: could not retain post-gate cache report: {exc}",
                    file=sys.stderr,
                    flush=True,
                )
                return child_exit if child_exit != 0 else 74
            _warn_if_large(after, threshold, "after")
            if not _snapshot_is_complete(after):
                print(
                    f"[gate] ERROR: post-gate cache/disk report is incomplete; "
                    f"see {run_dir}",
                    file=sys.stderr,
                    flush=True,
                )
                return child_exit if child_exit != 0 else 74
            return child_exit
        finally:
            if is_main_thread:
                for signum, handler in previous.items():
                    signal.signal(signum, handler)  # type: ignore[arg-type]


def _is_target_executable(executable: str, target: Path) -> bool:
    candidate = Path(executable)
    if target in candidate.parents or candidate == target:
        return True
    normalized = executable.replace("\\", "/")
    return bool(
        re.search(r"(?:^|/)target/(?:debug|release|dist|perf)(?:/|$)", normalized)
    )


def active_build_or_test_processes(
    target: Path,
    *,
    runner: Callable[..., subprocess.CompletedProcess[str]] = _run_capture,
) -> list[dict[str, object]]:
    """Inspect executable names/paths; unknown process-list status refuses cleanup."""
    result = runner(["ps", "-ww", "-axo", "pid=,comm="])
    if result.returncode != 0 or not result.stdout.strip():
        raise CacheError(
            "cannot inspect system process list; refusing cache maintenance"
        )
    blockers: list[dict[str, object]] = []
    for line in result.stdout.splitlines():
        match = re.match(r"^\s*(\d+)\s+(.+?)\s*$", line)
        if match is None:
            raise CacheError(
                "system process list contained an unknown entry; refusing maintenance"
            )
        pid = int(match.group(1))
        executable = match.group(2).strip()
        if not executable:
            raise CacheError(
                "system process list omitted an executable; refusing maintenance"
            )
        name = Path(executable).name
        if name in PROCESS_TOOL_NAMES or _is_target_executable(executable, target):
            blockers.append(
                {"pid": pid, "executable": name, "reason": "build or target binary"}
            )
    return blockers


def cleanup_commands(scope: str, *, dry_run: bool) -> list[list[str]]:
    if scope not in {"package", "profile", "all"}:
        raise CacheError(f"unknown cleanup scope: {scope}")
    prefix = ["cargo", "clean"]
    if dry_run:
        prefix.append("--dry-run")
    prefix.append("--verbose")
    if scope == "package":
        return [
            [*prefix, "--package", "pi_agent_rust", "--profile", profile]
            for profile in PROFILE_NAMES
        ]
    if scope == "profile":
        return [[*prefix, "--profile", profile] for profile in PROFILE_NAMES]
    return [prefix]


def _clean_env(
    layout: CacheLayout, environ: Mapping[str, str], toolchain: PinnedToolchain
) -> dict[str, str]:
    result = dict(environ)
    result["CARGO_TARGET_DIR"] = str(layout.target)
    result["CARGO_INCREMENTAL"] = "0"
    result["BUILD_CACHE_TOOLCHAIN_BIN"] = str(toolchain.bin_dir)
    result["PATH"] = str(toolchain.bin_dir) + os.pathsep + environ.get("PATH", "")
    return result


def run_cleanup(
    layout: CacheLayout,
    *,
    scope: str,
    execute: bool,
    confirm_target: str | None,
    environ: Mapping[str, str] | None = None,
    cargo_runner: Callable[..., subprocess.CompletedProcess[str]] | None = None,
    process_runner: Callable[..., subprocess.CompletedProcess[str]] = _run_capture,
    toolchain: PinnedToolchain | None = None,
) -> int:
    environment = dict(os.environ if environ is None else environ)
    validate_build_environment(environment)
    selected = toolchain or resolve_pinned_toolchain(layout, environment)
    canonical_confirmation = str(layout.target)
    if execute and confirm_target != canonical_confirmation:
        raise CacheError(
            "destructive cleanup requires --execute and --confirm-target "
            f"with the exact canonical path {canonical_confirmation}"
        )
    if not execute and confirm_target is not None:
        raise CacheError("--confirm-target is accepted only together with --execute")
    if cargo_runner is None:
        identity = configuration_identity(layout, environment, selected)
        print(
            f"[cache] pinned toolchain {selected.channel}: {selected.bin_dir}; "
            f"Cargo {identity['cargo']['version']}; rustc {identity['rustc']['version']}",
            flush=True,
        )

    with CacheLease(layout.lock_path):
        blockers = active_build_or_test_processes(layout.target, runner=process_runner)
        if blockers:
            summary = ", ".join(
                f"pid {item['pid']} ({item['executable']})" for item in blockers[:12]
            )
            more = " and others" if len(blockers) > 12 else ""
            raise CacheError(
                "build/test processes may be active outside the cache lease; "
                f"refusing cleanup: {summary}{more}"
            )

        commands = cleanup_commands(scope, dry_run=not execute)
        clean_environment = _clean_env(layout, environment, selected)
        for command in commands:
            print(
                f"[cache] {'EXECUTE' if execute else 'PREVIEW'}: " + shlex.join(command),
                flush=True,
            )
            if cargo_runner is None:
                exit_code = run_child_and_wait(
                    command, cwd=layout.main_root, env=clean_environment
                )
                if exit_code != 0:
                    return exit_code
            else:
                result = cargo_runner(
                    command, cwd=str(layout.main_root), env=clean_environment
                )
                if result.returncode != 0:
                    return result.returncode
                if result.stdout:
                    print(result.stdout, end="")
                if result.stderr:
                    print(result.stderr, end="", file=sys.stderr)
    return 0


def _print_report(layout: CacheLayout) -> int:
    with CacheLease(layout.lock_path):
        environment = dict(os.environ)
        identity = configuration_identity(layout, environment)
        payload = {
            "configuration": identity,
            "cache": measure_cache(layout.target),
        }
        print(json.dumps(payload, indent=2, sort_keys=True))
        return 0 if _snapshot_is_complete(payload["cache"]) else 74

# A relative Cargo dep-info path can resolve in two different checkouts. Bind
# the package to the actual bytes, not Git status (which misses dirty-to-dirty
# changes), a success stamp, or the order in which worktrees ran.
def gate_source_id(root: Path) -> str:
    digest = hashlib.sha256(os.fsencode(root.resolve()) + b"\0")
    inputs = _run_git([
        "ls-files", "-z", "--cached", "--others", "--exclude-standard", "--",
        "*.rs", "Cargo.toml", "Cargo.lock", "src", "tests", "benches", "examples",
        "vendor/pi-models/models.json", "scripts/models.local.json", "CHANGELOG.md",
        "README.md", "docs", ".cargo/config.toml", "rust-toolchain.toml",
    ], root)
    for name in sorted(set(inputs.split("\0")) - {""}):
        try:
            data = (root / name).read_bytes()
        except FileNotFoundError:
            # An unstaged deletion still appears in ls-files --cached.
            continue
        digest.update(os.fsencode(name) + b"\0")
        digest.update(hashlib.sha256(data).digest())
    return digest.hexdigest()


def verify_gate_source(root: Path, logs: Path, expected: str, *, full: bool) -> None:
    """Reject pre-contract build scripts, stale/absent test binaries and source drift."""
    if not expected or gate_source_id(root) != expected:
        raise CacheError("local gate source identity missing or changed during validation")
    witnessed = False
    with (logs / "clippy.jsonl").open(encoding="utf-8") as stream:
        for line in stream:
            if '"build-script-executed"' not in line:
                continue
            try:
                event = json.loads(line)
            except ValueError as exc:
                raise CacheError("malformed build-script evidence") from exc
            if (event.get("reason") == "build-script-executed"
                    and event.get("package_id", "").split("#")[0] == "path+" + root.as_uri()):
                if ["PI_COMPILED_GATE_SOURCE", expected] not in event.get("env", []):
                    raise CacheError("build script did not attest the current checkout")
                witnessed = True
    if not witnessed:
        raise CacheError("missing local build-script evidence from Clippy")
    if full:
        marker = "test embedded_assets::tests::gate_source_matches_compiled_package ... ok"
        with (logs / "cargo_test_--locked_--all-targets.log").open(errors="replace") as stream:
            if not any(line.rstrip() == marker for line in stream):
                raise CacheError("compiled source witness test did not run and pass")


def _parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description=__doc__)
    subparsers = parser.add_subparsers(dest="command", required=True)

    gate = subparsers.add_parser("gate", help=argparse.SUPPRESS)
    gate.add_argument("--script", required=True, type=Path)
    gate.add_argument("gate_args", nargs=argparse.REMAINDER)

    parent_entry = subparsers.add_parser("check-parent-entry", help=argparse.SUPPRESS)
    parent_entry.add_argument("parent_pid")

    source = subparsers.add_parser("check-source", help=argparse.SUPPRESS)
    source.add_argument("logs", type=Path)
    source.add_argument("--fast", action="store_true")

    subparsers.add_parser(
        "report", help="measure the shared cache and configuration under the lease"
    )

    cleanup = subparsers.add_parser(
        "cleanup", help="preview or approval-gated Cargo cache cleanup"
    )
    cleanup.add_argument(
        "--scope",
        choices=("package", "profile", "all"),
        default="package",
        help=(
            "package (dev/test) first, all packages in dev/test profiles "
            "second, full target last"
        ),
    )
    cleanup.add_argument(
        "--execute",
        action="store_true",
        help="perform deletion; never used by the gate",
    )
    cleanup.add_argument(
        "--confirm-target",
        help="must exactly equal the canonical CARGO_TARGET_DIR with --execute",
    )
    return parser


def main(argv: Sequence[str] | None = None) -> int:
    arguments = _parser().parse_args(argv)
    try:
        if arguments.command == "check-parent-entry":
            check_cooperative_parent_entry(arguments.parent_pid)
            return 0
        if arguments.command == "check-source":
            verify_gate_source(Path.cwd(), arguments.logs, os.environ.get("PI_GATE_SOURCE_ID", ""),
                               full=not arguments.fast)
            return 0
        if arguments.command == "gate":
            gate_args = list(arguments.gate_args)
            if gate_args and gate_args[0] == "--":
                gate_args.pop(0)
            return run_gate(arguments.script.resolve(), gate_args)

        layout = resolve_cache_layout(Path.cwd())
        if arguments.command == "report":
            return _print_report(layout)
        if arguments.command == "cleanup":
            return run_cleanup(
                layout,
                scope=arguments.scope,
                execute=arguments.execute,
                confirm_target=arguments.confirm_target,
            )
        raise CacheError(f"unsupported cache command: {arguments.command}")
    except BusyLeaseError as exc:
        print(f"[cache] BUSY: {exc}", file=sys.stderr)
        return 75
    except CacheError as exc:
        print(f"[cache] ERROR: {exc}", file=sys.stderr)
        return 2
    except OSError as exc:
        print(
            f"[cache] ERROR: cache report or filesystem operation failed: {exc}",
            file=sys.stderr,
        )
        return 74


if __name__ == "__main__":
    raise SystemExit(main())
