"""Focused, standard-library-only tests for build_cache.py.

Tests retain their tiny scratch fixtures in the system temp directory so no
repository, worktree, or source file is removed during the run.
"""

from __future__ import annotations

import json
import hashlib
import os
import signal
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from pathlib import Path
from unittest import mock

import build_cache as cache


def retained_scratch(prefix: str = "pi-build-cache-test.") -> Path:
    return Path(tempfile.mkdtemp(prefix=prefix)).resolve()


def fake_project(root: Path) -> None:
    (root / ".git").mkdir(parents=True, exist_ok=True)
    (root / "scripts").mkdir(parents=True, exist_ok=True)
    (root / "Cargo.toml").write_text(
        '[package]\nname = "pi_agent_rust"\n', encoding="utf-8"
    )
    (root / "Cargo.lock").write_text("# tiny fixture\n", encoding="utf-8")
    (root / "scripts" / "verify_local.sh").write_text("#!/bin/sh\n", encoding="utf-8")
    (root / "rust-toolchain.toml").write_text('channel = "nightly-test"\n', encoding="utf-8")


def fake_toolchain(root: Path) -> cache.PinnedToolchain:
    bin_dir = root / "toolchain" / "bin"
    bin_dir.mkdir(parents=True, exist_ok=True)
    cargo = bin_dir / "cargo"
    rustc = bin_dir / "rustc"
    return cache.PinnedToolchain("nightly-test", bin_dir, cargo, rustc)


def fake_git_runner(main: Path, worktrees: list[Path], common: Path):
    dirs = {main: common}
    for index, worktree in enumerate(worktrees):
        dirs[worktree] = common / "worktrees" / f"wt{index}"

    def run(arguments, cwd):
        if arguments == ["rev-parse", "--show-toplevel"]:
            return str(Path(cwd).resolve())
        if arguments == ["rev-parse", "--path-format=absolute", "--git-common-dir"]:
            return str(common)
        if arguments == ["worktree", "list", "--porcelain"]:
            return "".join(
                f"worktree {path}\nHEAD deadbeef\n\n" for path in [main, *worktrees]
            )
        if (
            len(arguments) == 5
            and arguments[0] == "-C"
            and arguments[2:] == ["rev-parse", "--path-format=absolute", "--git-dir"]
        ):
            return str(dirs[Path(arguments[1]).resolve()])
        raise AssertionError(f"unexpected git arguments: {arguments}")

    return run


class BuildCacheTests(unittest.TestCase):
    def test_gate_identity_tracks_backdated_files_and_checkout_not_timestamps(self):
        scratch = retained_scratch()
        a, b = scratch / "a", scratch / "b"
        for root in (a, b):
            subprocess.run(["git", "init", "-q", str(root)], check=True)
            (root / "src").mkdir()
            (root / "src/lib.rs").write_text("pub const VALUE: u8 = 1;")
            subprocess.run(["git", "add", "src/lib.rs"], cwd=root, check=True)
        original = cache.gate_source_id(a)
        self.assertNotEqual(original, cache.gate_source_id(b))
        lib = a / "src/lib.rs"
        os.utime(lib, (1, 1))
        self.assertEqual(original, cache.gate_source_id(a))
        lib.write_text("pub const VALUE: u8 = 2;")
        os.utime(lib, (1, 1))
        previous = cache.gate_source_id(a)
        self.assertNotEqual(original, previous)
        for name in ("build.rs", "tests/new.rs", "vendor/pi-models/models.json"):
            path = a / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text("fixture")
            os.utime(path, (1, 1))
            current = cache.gate_source_id(a)
            self.assertNotEqual(previous, current, name)
            previous = current

    def test_gate_rejects_missing_stale_and_zero_test_evidence(self):
        root = retained_scratch()
        expected = "a" * 64
        event = {"reason": "build-script-executed",
                 "package_id": "path+" + root.as_uri() + "#0.8.0"}
        clippy = root / "clippy.jsonl"
        tests = root / "cargo_test_--locked_--all-targets.log"
        with mock.patch.object(cache, "gate_source_id", return_value=expected):
            clippy.write_text("")
            with self.assertRaisesRegex(cache.CacheError, "missing local"):
                cache.verify_gate_source(root, root, expected, full=False)
            for values in ([], [["PI_COMPILED_GATE_SOURCE", "b" * 64]]):
                clippy.write_text(json.dumps(dict(event, env=values)))
                with self.assertRaisesRegex(cache.CacheError, "did not attest"):
                    cache.verify_gate_source(root, root, expected, full=False)
            event["env"] = [["PI_COMPILED_GATE_SOURCE", expected]]
            clippy.write_text(json.dumps(event))
            cache.verify_gate_source(root, root, expected, full=False)
            tests.write_text("test result: ok. 0 passed; 0 failed; 1 filtered out\n")
            with self.assertRaisesRegex(cache.CacheError, "did not run"):
                cache.verify_gate_source(root, root, expected, full=True)
            tests.write_text("test embedded_assets::tests::gate_source_matches_compiled_package ... ok\n")
            cache.verify_gate_source(root, root, expected, full=True)
            with self.assertRaisesRegex(cache.CacheError, "changed"):
                cache.verify_gate_source(root, root, "b" * 64, full=True)

    def test_pinned_toolchain_resolution_uses_channel_not_ambient_cargo(self):
        scratch = retained_scratch()
        main = scratch / "main"
        worktree = scratch / "worktree"
        common = main / ".git"
        fake_project(main)
        fake_project(worktree)
        layout = cache.CacheLayout(worktree, main, common, main / "target", common / cache.LOCK_NAME)
        home = scratch / "home"
        bin_dir = home / ".rustup" / "toolchains" / "nightly-test" / "bin"
        bin_dir.mkdir(parents=True)
        for name in ("cargo", "rustc"):
            executable = bin_dir / name
            executable.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
            executable.chmod(0o755)

        def no_rustup(*_args, **_kwargs):
            self.fail("ambient rustup fallback should not be used when the pin exists")

        selected = cache.resolve_pinned_toolchain(
            layout,
            {"HOME": str(home), "PATH": "/opt/homebrew/bin"},
            toolchains_root=home / ".rustup" / "toolchains",
            which=no_rustup,
        )
        self.assertEqual(selected.channel, "nightly-test")
        self.assertEqual(selected.cargo, (bin_dir / "cargo").resolve())
        self.assertEqual(selected.rustc, (bin_dir / "rustc").resolve())

    def test_pinned_toolchain_rustup_fallback_is_explicit_and_stubbed(self):
        scratch = retained_scratch()
        main = scratch / "main"
        common = main / ".git"
        fake_project(main)
        layout = cache.CacheLayout(main, main, common, main / "target", common / cache.LOCK_NAME)
        pinned_bin = scratch / "installed" / "bin"
        pinned_bin.mkdir(parents=True)
        cargo = pinned_bin / "cargo"
        rustc = pinned_bin / "rustc"
        for executable in (cargo, rustc):
            executable.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
            executable.chmod(0o755)
        calls = []

        def rustup_stub(argv, **kwargs):
            calls.append(list(argv))
            executable = argv[-1]
            return subprocess.CompletedProcess(argv, 0, str(pinned_bin / executable) + "\n", "")

        selected = cache.resolve_pinned_toolchain(
            layout,
            {"HOME": str(scratch / "home"), "PATH": "/opt/homebrew/bin"},
            toolchains_root=scratch / "empty-toolchains",
            runner=rustup_stub,
            which=lambda name, **kwargs: "/stub/rustup" if name == "rustup" else None,
        )
        self.assertEqual(selected.bin_dir, pinned_bin.resolve())
        self.assertEqual([call[-1] for call in calls], ["cargo", "rustc"])
        self.assertTrue(all(call[1:4] == ["which", "--toolchain", "nightly-test"] for call in calls))

    def test_missing_pinned_toolchain_fails_instead_of_using_path(self):
        scratch = retained_scratch()
        main = scratch / "main"
        common = main / ".git"
        fake_project(main)
        layout = cache.CacheLayout(main, main, common, main / "target", common / cache.LOCK_NAME)
        with self.assertRaisesRegex(cache.CacheError, "pinned Rust toolchain") as error:
            cache.resolve_pinned_toolchain(
                layout,
                {"HOME": str(scratch / "home"), "PATH": "/opt/homebrew/bin"},
                toolchains_root=scratch / "empty-toolchains",
                which=lambda *_args, **_kwargs: None,
            )
        self.assertNotIn("/opt/homebrew/bin", str(error.exception))

    def test_build_environment_rejects_fingerprint_overrides_without_values(self):
        overrides = {
            "RUSTFLAGS": "-C link-arg=secret-value",
            "CARGO_ENCODED_RUSTFLAGS": "secret-value",
            "CARGO_BUILD_TARGET": "aarch64-unknown-linux-gnu",
            "CARGO_PROFILE_DEV_DEBUG": "0",
            "CARGO_PROFILE_TEST_OPT_LEVEL": "3",
            "RUSTC_WRAPPER": "/secret/wrapper",
            "RUSTC_WORKSPACE_WRAPPER": "/secret/workspace-wrapper",
            "RUSTUP_TOOLCHAIN": "stable",
            "RUSTC_BOOTSTRAP": "1",
            "CARGO_BUILD_JOBS": "8",
            "CARGO_INCREMENTAL": "1",
        }
        for key, value in overrides.items():
            with self.subTest(key=key):
                with self.assertRaisesRegex(cache.CacheError, key) as error:
                    cache.validate_build_environment({key: value})
                self.assertNotIn(value, str(error.exception))
        cache.validate_build_environment({"CARGO_BUILD_JOBS": "2", "CARGO_INCREMENTAL": "0"})
        fingerprint = cache._environment_identity({"CARGO_BUILD_JOBS": "2", "PATH": "/secret/path"})
        self.assertEqual(fingerprint["CARGO_BUILD_JOBS"]["present"], True)
        self.assertNotIn("/secret/path", json.dumps(fingerprint))

    def test_configuration_identity_hashes_ancestor_and_user_cargo_configs(self):
        scratch = retained_scratch()
        main = scratch / "main"
        common = main / ".git"
        fake_project(main)
        layout = cache.CacheLayout(main, main, common, main / "target", common / cache.LOCK_NAME)
        home = scratch / "home"
        configs = {
            main / ".cargo" / "config.toml": "main-secret-marker",
            scratch / ".cargo" / "config": "ancestor-secret-marker",
            home / ".cargo" / "config.toml": "user-secret-marker",
        }
        for path, content in configs.items():
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(content, encoding="utf-8")
        toolchain = fake_toolchain(scratch)

        def version_stub(argv, **kwargs):
            return subprocess.CompletedProcess(argv, 0, "stub version\n", "")

        identity = cache.configuration_identity(
            layout,
            {"HOME": str(home), "PATH": "/opt/homebrew/bin", "CARGO_BUILD_JOBS": "2"},
            toolchain,
            runner=version_stub,
        )
        identities = {item["path"]: item for item in identity["cargo_config_hierarchy"]}
        for path, content in configs.items():
            resolved = str(path.resolve())
            self.assertEqual(identities[resolved]["sha256"], hashlib.sha256(content.encode()).hexdigest())
        encoded = json.dumps(identity)
        for secret in configs.values():
            self.assertNotIn(secret, encoded)
        self.assertIn("cargo_config_hierarchy", identity)


    def test_absent_cache_is_not_reported_as_zero(self):
        scratch = retained_scratch()
        target = scratch / "shared" / "target"
        (scratch / "shared").mkdir()
        result = cache.measure_cache(target)
        self.assertEqual(result["size_state"], "absent")
        self.assertIsNone(result["size_bytes"])
        self.assertEqual(result["free_state"], "measured")
        self.assertIsInstance(result["free_bytes"], int)
        self.assertGreater(result["free_bytes"], 0)

    def test_worktrees_resolve_the_same_main_target_and_lease(self):
        scratch = retained_scratch()
        main = scratch / "main"
        first = scratch / "worktree-a"
        second = scratch / "worktree-b"
        common = main / ".git"
        for root in (main, first, second):
            fake_project(root)
        (common / "worktrees").mkdir(parents=True)
        runner = fake_git_runner(main, [first, second], common)

        layout_a = cache.resolve_cache_layout(first, {}, runner)
        layout_b = cache.resolve_cache_layout(second, {}, runner)
        self.assertEqual(layout_a.main_root, main)
        self.assertEqual(layout_a.target, main / "target")
        self.assertEqual(layout_a.target, layout_b.target)
        self.assertEqual(layout_a.lock_path, layout_b.lock_path)
        self.assertEqual(layout_a.lock_path.parent, common)

    def test_conflicting_target_override_fails_and_canonical_override_passes(self):
        scratch = retained_scratch()
        main = scratch / "main"
        worktree = scratch / "worktree"
        common = main / ".git"
        for root in (main, worktree):
            fake_project(root)
        (common / "worktrees").mkdir(parents=True)
        runner = fake_git_runner(main, [worktree], common)

        with self.assertRaisesRegex(cache.CacheError, "conflicting CARGO_TARGET_DIR"):
            cache.resolve_cache_layout(
                worktree,
                {"CARGO_TARGET_DIR": str(worktree / "target")},
                runner,
            )
        layout = cache.resolve_cache_layout(
            worktree,
            {"CARGO_TARGET_DIR": str(main / "target")},
            runner,
        )
        self.assertEqual(layout.target, main / "target")

    def test_busy_lease_is_reported_without_stale_pid_logic(self):
        scratch = retained_scratch()
        lock = scratch / cache.LOCK_NAME
        holder_code = (
            "import fcntl,os,sys; "
            "fd=os.open(sys.argv[1],os.O_CREAT|os.O_RDWR,0o600); "
            "fcntl.flock(fd,fcntl.LOCK_EX); print('ready',flush=True); "
            "sys.stdin.readline(); fcntl.flock(fd,fcntl.LOCK_UN); os.close(fd)"
        )
        holder = subprocess.Popen(
            [sys.executable, "-c", holder_code, str(lock)],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        try:
            self.assertEqual(holder.stdout.readline().strip(), "ready")
            with self.assertRaises(cache.BusyLeaseError):
                with cache.CacheLease(lock):
                    self.fail("busy lease unexpectedly acquired")
        finally:
            holder.stdin.write("release\n")
            holder.stdin.flush()
            self.assertEqual(holder.wait(timeout=10), 0)
            holder.stdin.close()
            holder.stdout.close()
            holder.stderr.close()

    def test_lease_remains_busy_for_the_entire_child_test_runtime(self):
        scratch = retained_scratch()
        lock = scratch / cache.LOCK_NAME
        ready = scratch / "child-ready"
        release = scratch / "child-release"
        child_code = (
            "import pathlib,sys,time; "
            "pathlib.Path(sys.argv[1]).write_text('ready'); "
            "release=pathlib.Path(sys.argv[2]); "
            'exec("while not release.exists(): time.sleep(0.01)")'
        )
        child_command = [sys.executable, "-c", child_code, str(ready), str(release)]
        result: list[int] = []
        failures: list[BaseException] = []

        def run_gate_child():
            try:
                with cache.CacheLease(lock):
                    result.append(
                        cache.run_child_and_wait(
                            child_command,
                            cwd=scratch,
                            env=os.environ.copy(),
                        )
                    )
            except BaseException as exc:
                failures.append(exc)

        worker = threading.Thread(target=run_gate_child)
        worker.start()
        try:
            deadline = time.monotonic() + 10
            while not ready.exists() and time.monotonic() < deadline:
                time.sleep(0.01)
            self.assertTrue(
                ready.exists(), "stub child did not enter its runtime phase"
            )
            with self.assertRaises(cache.BusyLeaseError):
                with cache.CacheLease(lock):
                    self.fail(
                        "maintenance acquired the lease during child test runtime"
                    )
        finally:
            release.write_text("continue", encoding="utf-8")
            worker.join(timeout=10)
        self.assertFalse(
            worker.is_alive(), "gate runner failed to finish after child release"
        )
        self.assertEqual(failures, [])
        self.assertEqual(result, [0])

    def test_child_exit_code_is_propagated(self):
        scratch = retained_scratch()
        exit_code = cache.run_child_and_wait(
            [sys.executable, "-c", "raise SystemExit(23)"],
            cwd=scratch,
            env=os.environ.copy(),
        )
        self.assertEqual(exit_code, 23)

    def test_signal_after_leader_exit_reaches_grandchild_and_holds_lease(self):
        scratch = retained_scratch()
        lock = scratch / cache.LOCK_NAME
        child_script = scratch / "grandchild.py"
        leader_script = scratch / "leader.py"
        ready = scratch / "grandchild-ready"
        signal_seen = scratch / "grandchild-signal"
        release = scratch / "grandchild-release"
        child_script.write_text(
            "\n".join(
                [
                    "import pathlib, signal, sys, time",
                    "ready, seen, release = map(pathlib.Path, sys.argv[1:])",
                    "def finish(_signum, _frame):",
                    "    seen.write_text('signal', encoding='utf-8')",
                    "    deadline = time.monotonic() + 6",
                    "    while not release.exists() and time.monotonic() < deadline:",
                    "        time.sleep(0.01)",
                    "    raise SystemExit(0)",
                    "signal.signal(signal.SIGTERM, finish)",
                    "ready.write_text('ready', encoding='utf-8')",
                    "deadline = time.monotonic() + 6",
                    "while not seen.exists() and time.monotonic() < deadline:",
                    "    time.sleep(0.01)",
                ]
            )
            + "\n",
            encoding="utf-8",
        )
        leader_script.write_text(
            "import subprocess, sys\n"
            "subprocess.Popen([sys.executable, sys.argv[1], *sys.argv[2:]])\n",
            encoding="utf-8",
        )
        leader_exited = threading.Event()
        errors = []
        lease_busy = []

        def observed_popen(*args, **kwargs):
            process = subprocess.Popen(*args, **kwargs)

            class Leader:
                pid = process.pid

                def wait(self):
                    code = process.wait()
                    leader_exited.set()
                    return code

            return Leader()

        def send_after_leader_exit():
            if not leader_exited.wait(5):
                errors.append("leader did not exit")
                return
            deadline = time.monotonic() + 3
            while not ready.exists() and time.monotonic() < deadline:
                time.sleep(0.01)
            if not ready.exists():
                errors.append("grandchild failed to become signal-ready")
                release.write_text("release", encoding="utf-8")
                return
            os.kill(os.getpid(), signal.SIGTERM)

        def observe_lease_while_grandchild_waits():
            deadline = time.monotonic() + 5
            while not signal_seen.exists() and time.monotonic() < deadline:
                time.sleep(0.01)
            if not signal_seen.exists():
                errors.append("grandchild did not receive the forwarded signal")
                release.write_text("release", encoding="utf-8")
                return
            try:
                with cache.CacheLease(lock):
                    lease_busy.append(False)
            except cache.BusyLeaseError:
                lease_busy.append(True)
            finally:
                release.write_text("release", encoding="utf-8")

        sender = threading.Thread(target=send_after_leader_exit)
        observer = threading.Thread(target=observe_lease_while_grandchild_waits)
        sender.start()
        observer.start()
        try:
            with cache.CacheLease(lock):
                result = cache.run_child_and_wait(
                    [sys.executable, str(leader_script), str(child_script), str(ready), str(signal_seen), str(release)],
                    cwd=scratch,
                    env=os.environ.copy(),
                    popen=observed_popen,
                )
        finally:
            release.write_text("release", encoding="utf-8")
            sender.join(timeout=2)
            observer.join(timeout=2)
        self.assertTrue(ready.exists())
        self.assertTrue(signal_seen.exists())
        self.assertEqual(lease_busy, [True])
        self.assertEqual(errors, [])
        self.assertEqual(result, 128 + signal.SIGTERM)
        with cache.CacheLease(lock):
            pass

    def test_signal_received_before_popen_is_replayed_to_owned_group(self):
        scratch = retained_scratch()
        child_script = scratch / "pre-spawn-child.py"
        ready = scratch / "pre-spawn-ready"
        seen = scratch / "pre-spawn-signal"
        child_script.write_text(
            "\n".join(
                [
                    "import pathlib, signal, sys, time",
                    "ready, seen = map(pathlib.Path, sys.argv[1:])",
                    "def finish(_signum, _frame):",
                    "    seen.write_text('signal', encoding='utf-8')",
                    "    raise SystemExit(0)",
                    "signal.signal(signal.SIGTERM, finish)",
                    "ready.write_text('ready', encoding='utf-8')",
                    "time.sleep(3)",
                ]
            )
            + "\n",
            encoding="utf-8",
        )

        def signal_during_spawn(*args, **kwargs):
            os.kill(os.getpid(), signal.SIGTERM)
            process = subprocess.Popen(*args, **kwargs)
            deadline = time.monotonic() + 3
            while not ready.exists() and time.monotonic() < deadline:
                time.sleep(0.01)
            if not ready.exists():
                raise AssertionError("stub child failed to become signal-ready")
            return process

        result = cache.run_child_and_wait(
            [sys.executable, str(child_script), str(ready), str(seen)],
            cwd=scratch,
            env=os.environ.copy(),
            popen=signal_during_spawn,
        )
        self.assertTrue(ready.exists())
        self.assertTrue(seen.exists())
        self.assertEqual(result, 128 + signal.SIGTERM)


    def test_internal_entry_uses_cooperative_parent_command_check(self):
        command = (
            f"/usr/bin/python3 {cache.HELPER_PATH} gate "
            "--script /repo/scripts/verify_local.sh"
        )

        def runner(argv, **kwargs):
            return subprocess.CompletedProcess(argv, 0, command + "\n", "")

        cache.check_cooperative_parent_entry("123", runner)

        shell_command = "/bin/bash /repo/scripts/verify_local.sh --cache-coordinated"

        def shell_runner(argv, **kwargs):
            return subprocess.CompletedProcess(argv, 0, shell_command + "\n", "")

        with self.assertRaisesRegex(cache.CacheError, "refusing internal gate entry"):
            cache.check_cooperative_parent_entry("123", shell_runner)

    def test_verify_local_help_enters_coordinator_with_harmless_tool_stubs(self):
        scratch = retained_scratch()
        root = scratch / "project"
        fake_project(root)
        helper_source = Path(cache.__file__)
        coordinator = root / "scripts" / "build_cache.py"
        coordinator.write_text(helper_source.read_text(encoding="utf-8"), encoding="utf-8")
        verify = root / "scripts" / "verify_local.sh"
        verify.write_text(
            Path(__file__).with_name("verify_local.sh").read_text(encoding="utf-8"),
            encoding="utf-8",
        )
        verify.chmod(0o755)
        home = scratch / "home"
        pinned_bin = home / ".rustup" / "toolchains" / "nightly-test" / "bin"
        pinned_bin.mkdir(parents=True)
        marker = scratch / "cargo-was-run"
        for name in ("cargo", "rustc"):
            executable = pinned_bin / name
            executable.write_text(
                "#!/bin/sh\n"
                "if [ \"$1\" = \"--version\" ]; then echo 'stub pinned tool'; exit 0; fi\n"
                f"touch {marker}\nexit 98\n",
                encoding="utf-8",
            )
            executable.chmod(0o755)
        fake_bin = scratch / "fake-bin"
        fake_bin.mkdir()
        git_stub = fake_bin / "git"
        git_stub.write_text(
            "#!/usr/bin/env python3\n"
            "import sys\n"
            f"root = {str(root)!r}\n"
            "args = sys.argv[1:]\n"
            "if args == ['rev-parse', '--show-toplevel']:\n"
            "    print(root)\n"
            "elif args == ['rev-parse', '--path-format=absolute', '--git-common-dir']:\n"
            "    print(root + '/.git')\n"
            "elif args == ['worktree', 'list', '--porcelain']:\n"
            "    print(f'worktree {root}\\nHEAD stub\\n')\n"
            "elif len(args) == 5 and args[0] == '-C' and args[2:] == ['rev-parse', '--path-format=absolute', '--git-dir']:\n"
            "    print(root + '/.git')\n"
            "elif args[0] == 'ls-files':\n"
            "    print('Cargo.toml', end='\\0')\n"
            "else:\n"
            "    raise SystemExit('unexpected git command: ' + repr(args))\n"
            ,
            encoding="utf-8",
        )
        git_stub.chmod(0o755)
        parent_target = os.environ.get("CARGO_TARGET_DIR") or str(scratch / "main-target")
        fixture_target = str((root / "target").resolve())
        self.assertNotEqual(Path(parent_target).resolve(), Path(fixture_target))
        parent_env_target = os.environ.get("CARGO_TARGET_DIR")
        parent_env_incremental = os.environ.get("CARGO_INCREMENTAL")
        env = os.environ.copy()
        env.update(
            {
                "HOME": str(home),
                "PATH": str(fake_bin) + os.pathsep + env.get("PATH", ""),
                "TMPDIR": str(scratch),
                # The subprocess fixture owns its own Git target, not Main's.
                "CARGO_TARGET_DIR": fixture_target,
                "CARGO_INCREMENTAL": "0",
            }
        )
        result = subprocess.run(
            [str(verify), "--help"],
            cwd=root,
            env=env,
            text=True,
            capture_output=True,
            timeout=8,
            check=False,
        )
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("Usage:", result.stdout)
        self.assertFalse(marker.exists(), "the harmless help path must never invoke Cargo")
        reports = list((scratch).glob("pi-verify-local.*/cache-identity.json"))
        self.assertEqual(len(reports), 1)
        self.assertIn("cargo_config_hierarchy", reports[0].read_text(encoding="utf-8"))
        self.assertEqual(os.environ.get("CARGO_TARGET_DIR"), parent_env_target)
        self.assertEqual(os.environ.get("CARGO_INCREMENTAL"), parent_env_incremental)


    def test_cleanup_scopes_are_cargo_dry_run_commands_in_safe_order(self):
        package = cache.cleanup_commands("package", dry_run=True)
        profile = cache.cleanup_commands("profile", dry_run=True)
        full = cache.cleanup_commands("all", dry_run=True)
        self.assertEqual(
            package,
            [
                [
                    "cargo",
                    "clean",
                    "--dry-run",
                    "--verbose",
                    "--package",
                    "pi_agent_rust",
                    "--profile",
                    "dev",
                ],
                [
                    "cargo",
                    "clean",
                    "--dry-run",
                    "--verbose",
                    "--package",
                    "pi_agent_rust",
                    "--profile",
                    "test",
                ],
            ],
        )
        self.assertEqual(
            profile,
            [
                ["cargo", "clean", "--dry-run", "--verbose", "--profile", "dev"],
                ["cargo", "clean", "--dry-run", "--verbose", "--profile", "test"],
            ],
        )
        self.assertEqual(full, [["cargo", "clean", "--dry-run", "--verbose"]])

    def test_cleanup_requires_execute_and_exact_confirmation_without_touching_target(
        self,
    ):
        scratch = retained_scratch()
        main = scratch / "main"
        common = main / ".git"
        fake_project(main)
        (common / "worktrees").mkdir(parents=True)
        (main / "target").mkdir()
        marker = main / "target" / "preserve-me"
        marker.write_text("retained", encoding="utf-8")
        layout = cache.CacheLayout(
            main, main, common, main / "target", common / cache.LOCK_NAME
        )

        def empty_ps(argv, **kwargs):
            return subprocess.CompletedProcess(
                argv, 0, "999 /usr/bin/python3 unittest\n", ""
            )

        cargo_calls = []

        def cargo_runner(argv, **kwargs):
            cargo_calls.append(list(argv))
            return subprocess.CompletedProcess(argv, 0, "preview only\n", "")

        with self.assertRaisesRegex(cache.CacheError, "requires --execute"):
            cache.run_cleanup(
                layout,
                scope="package",
                execute=True,
                confirm_target=None,
                environ={},
                cargo_runner=cargo_runner,
                process_runner=empty_ps,
                toolchain=fake_toolchain(scratch),
            )
        with self.assertRaisesRegex(cache.CacheError, "requires --execute"):
            cache.run_cleanup(
                layout,
                scope="package",
                execute=True,
                confirm_target=str(main / "other-target"),
                environ={},
                cargo_runner=cargo_runner,
                process_runner=empty_ps,
                toolchain=fake_toolchain(scratch),
            )
        self.assertEqual(cargo_calls, [])
        self.assertEqual(marker.read_text(encoding="utf-8"), "retained")

    def test_preview_uses_cargo_stub_and_does_not_delete_anything(self):
        scratch = retained_scratch()
        main = scratch / "main"
        common = main / ".git"
        fake_project(main)
        (common / "worktrees").mkdir(parents=True)
        (main / "target").mkdir()
        marker = main / "target" / "keep.bin"
        marker.write_bytes(b"keep")
        layout = cache.CacheLayout(
            main, main, common, main / "target", common / cache.LOCK_NAME
        )

        def empty_ps(argv, **kwargs):
            return subprocess.CompletedProcess(
                argv, 0, "999 /usr/bin/python3 unittest\n", ""
            )

        calls = []

        def cargo_runner(argv, **kwargs):
            calls.append((list(argv), kwargs["cwd"], kwargs["env"]["CARGO_TARGET_DIR"]))
            return subprocess.CompletedProcess(argv, 0, "", "")

        self.assertEqual(
            cache.run_cleanup(
                layout,
                scope="package",
                execute=False,
                confirm_target=None,
                environ={},
                cargo_runner=cargo_runner,
                process_runner=empty_ps,
                toolchain=fake_toolchain(scratch),
            ),
            0,
        )
        self.assertEqual(len(calls), 2)
        self.assertTrue(all("--dry-run" in call[0] for call in calls))
        self.assertTrue(all(call[1] == str(main) for call in calls))
        self.assertTrue(all(call[2] == str(main / "target") for call in calls))
        self.assertEqual(marker.read_bytes(), b"keep")

    def test_execute_path_needs_exact_confirmation_and_uses_only_a_stub(self):
        scratch = retained_scratch()
        main = scratch / "main"
        common = main / ".git"
        fake_project(main)
        (common / "worktrees").mkdir(parents=True)
        (main / "target").mkdir()
        marker = main / "target" / "keep.bin"
        marker.write_bytes(b"keep")
        layout = cache.CacheLayout(
            main, main, common, main / "target", common / cache.LOCK_NAME
        )

        def empty_ps(argv, **kwargs):
            return subprocess.CompletedProcess(
                argv, 0, "999 /usr/bin/python3 unittest\n", ""
            )

        calls = []

        def cargo_stub(argv, **kwargs):
            calls.append(list(argv))
            return subprocess.CompletedProcess(argv, 0, "stubbed\n", "")

        self.assertEqual(
            cache.run_cleanup(
                layout,
                scope="package",
                execute=True,
                confirm_target=str(layout.target),
                environ={},
                cargo_runner=cargo_stub,
                process_runner=empty_ps,
                toolchain=fake_toolchain(scratch),
            ),
            0,
        )
        self.assertEqual(len(calls), 2)
        self.assertTrue(all("--dry-run" not in command for command in calls))
        self.assertTrue(
            all(command[1:3] == ["clean", "--verbose"] for command in calls)
        )
        self.assertEqual(marker.read_bytes(), b"keep")

    def test_cleanup_refuses_active_processes_and_unknown_process_status(self):
        target = Path("/scratch/main/target")

        def active(argv, **kwargs):
            return subprocess.CompletedProcess(argv, 0, "421 /usr/bin/cargo\n", "")

        self.assertEqual(
            cache.active_build_or_test_processes(target, runner=active),
            [{"pid": 421, "executable": "cargo", "reason": "build or target binary"}],
        )

        def libtest(argv, **kwargs):
            command = "/scratch/main/target/debug/deps/test-case"
            return subprocess.CompletedProcess(argv, 0, "422 " + command + "\n", "")

        self.assertEqual(
            cache.active_build_or_test_processes(target, runner=libtest),
            [
                {
                    "pid": 422,
                    "executable": "test-case",
                    "reason": "build or target binary",
                }
            ],
        )

        def unknown(argv, **kwargs):
            return subprocess.CompletedProcess(argv, 1, "", "ps denied")

        with self.assertRaisesRegex(cache.CacheError, "refusing cache maintenance"):
            cache.active_build_or_test_processes(target, runner=unknown)

        def empty(argv, **kwargs):
            return subprocess.CompletedProcess(argv, 0, "", "")

        with self.assertRaisesRegex(
            cache.CacheError, "cannot inspect system process list"
        ):
            cache.active_build_or_test_processes(target, runner=empty)

    def test_cleanup_does_not_call_cargo_when_process_is_active(self):
        scratch = retained_scratch()
        main = scratch / "main"
        common = main / ".git"
        fake_project(main)
        (common / "worktrees").mkdir(parents=True)
        layout = cache.CacheLayout(
            main, main, common, main / "target", common / cache.LOCK_NAME
        )

        def active_ps(argv, **kwargs):
            return subprocess.CompletedProcess(argv, 0, "421 /usr/bin/cargo\n", "")

        def forbidden_cargo(argv, **kwargs):
            self.fail(f"Cargo called despite active build: {argv}")

        with self.assertRaisesRegex(
            cache.CacheError, "build/test processes may be active"
        ):
            cache.run_cleanup(
                layout,
                scope="package",
                execute=False,
                confirm_target=None,
                environ={},
                cargo_runner=forbidden_cargo,
                process_runner=active_ps,
                toolchain=fake_toolchain(scratch),
            )

    def test_failed_gate_retains_before_after_cache_reports(self):
        scratch = retained_scratch()
        main = scratch / "main"
        common = main / ".git"
        fake_project(main)
        (common / "worktrees").mkdir(parents=True)
        layout = cache.CacheLayout(
            main, main, common, main / "target", common / cache.LOCK_NAME
        )
        script = scratch / "gate-stub.sh"
        script.write_text("#!/bin/sh\nexit 23\n", encoding="utf-8")
        script.chmod(0o755)
        run_dir = scratch / "retained-run"
        run_dir.mkdir()
        before = {
            "target": str(layout.target),
            "size_state": "absent",
            "size_bytes": None,
            "free_state": "measured",
            "free_bytes": 12345,
            "errors": [],
        }
        after = {**before, "size_state": "measured", "size_bytes": 4096}

        with (
            mock.patch.object(cache, "resolve_cache_layout", return_value=layout),
            mock.patch.object(cache, "resolve_pinned_toolchain", return_value=fake_toolchain(scratch)),
            mock.patch.object(
                cache, "configuration_identity", return_value={"fixture": True}
            ),
            mock.patch.object(cache, "gate_source_id", return_value="f" * 64),
            mock.patch.object(cache, "measure_cache", side_effect=[before, after]),
            mock.patch.object(cache, "_new_run_dir", return_value=run_dir),
        ):
            exit_code = cache.run_gate(script, [], environ={"TMPDIR": str(scratch)})

        self.assertEqual(exit_code, 23)
        recorded_before = json.loads(
            (run_dir / "cache-before.json").read_text(encoding="utf-8")
        )
        recorded_after = json.loads(
            (run_dir / "cache-after.json").read_text(encoding="utf-8")
        )
        self.assertEqual(recorded_before["size_state"], "absent")
        self.assertIsNone(recorded_before["size_bytes"])
        self.assertEqual(recorded_after["gate_exit_code"], 23)
        self.assertEqual(recorded_after["size_bytes"], 4096)
        with cache.CacheLease(layout.lock_path):
            pass


if __name__ == "__main__":
    unittest.main()
