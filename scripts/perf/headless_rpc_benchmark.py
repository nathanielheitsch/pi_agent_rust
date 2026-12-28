#!/usr/bin/env python3
"""Secondary RPC workflow. The CLI runs only an offline synthetic test.

Use paired() from a separately reviewed, authorized host wrapper. Never infer
permission, a sandbox policy, or a client path from the current environment.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import math
import os
import queue
import secrets
import signal
import subprocess
import sys
import tempfile
import threading
import time
import uuid
from dataclasses import dataclass
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import paired_replay_runner as replay

ARMS = ("rust", "typescript")
DONE = "Fixture edits complete."
RESUMED = "Resume sentinel captured."
IDLE_SECONDS = 5
LINE_LIMIT = 1 << 20
TOTAL_LIMIT = 8 << 20
SCOPE = "macOS ps pid+descendants+pgid; fork denied; reject observed helpers; RSS bytes, CPU seconds"


class Invalid(RuntimeError):
    pass


def require(ok, reason):
    if not ok:
        raise Invalid(reason)


def canonical(value):
    return json.dumps(value, sort_keys=True, separators=(",", ":"), allow_nan=False)


def text(content):
    if isinstance(content, str):
        return content
    require(isinstance(content, list) and len(content) == 1 and content[0]["type"] == "text",
            "expected one text block")
    return content[0]["text"]


def tool_name(arm):
    return "hashline_edit" if arm == "rust" else "edit"


def verify_tools(arm, events, calls, results):
    """Compare RPC events with the actual three captured provider exchanges."""
    edit = tool_name(arm)
    require([c["tool"] for c in calls] == ["read", edit, edit] and len(results) == 3,
            "expected exactly read, edit, edit")
    require(len({c["id"] for c in calls}) == 3, "reused tool ID")
    first = replay._tag_read(results[0]["raw"])
    fresh = replay._tag_edit(results[1]["raw"], arm, "review")
    require(first != fresh, "stale second edit anchor")
    replay._tag_edit(results[2]["raw"], arm, "final")
    boundaries = [e for e in events if e["type"] in ("tool_execution_start", "tool_execution_end")]
    require(len(boundaries) == 6, "missing or extra RPC tool boundary")
    for i, (call, result) in enumerate(zip(calls, results, strict=True)):
        args = replay._args(call["tool"], (None, first, fresh)[i],
                            (None, "state=review", "state=final")[i], arm)
        start, end = boundaries[2*i:2*i+2]
        require(start["type"] == "tool_execution_start" and end["type"] == "tool_execution_end",
                "reordered tool events")
        require(start["toolCallId"] == end["toolCallId"] == call["id"] == result["id"] and
                start["toolName"] == end["toolName"] == call["tool"] == result["tool"], "tool identity")
        require(canonical(start["args"]) == canonical(call["args"]) == canonical(args), "tool arguments")
        require(end["isError"] is False and text(end["result"]["content"]) == result["raw"], "tool result")


def verify_history(messages, calls, results, sentinel=None):
    require(isinstance(messages, list), "get_messages omitted messages")
    # TS persists an initial system message; it is not a user turn.
    if messages and messages[0]["role"] == "system":
        messages = messages[1:]
    require(len(messages) == (10 if sentinel else 8), "restored history length")
    require(messages[0]["role"] == "user" and text(messages[0]["content"]) == replay.FIXTURE_PROMPT,
            "original prompt not restored")
    for i, (call, result) in enumerate(zip(calls, results, strict=True)):
        assistant, tool = messages[1+2*i:3+2*i]
        require(assistant["role"] == "assistant" and len(assistant["content"]) == 1, "assistant call shape")
        block = assistant["content"][0]
        require(block["type"] == "toolCall" and block["id"] == call["id"] and block["name"] == call["tool"]
                and canonical(block["arguments"]) == canonical(call["args"]), "restored call changed")
        require(tool["role"] == "toolResult" and tool["isError"] is False and tool["toolName"] == result["tool"]
                and tool["toolCallId"] == result["id"] and text(tool["content"]) == result["raw"],
                "restored result changed")
    require(messages[7]["role"] == "assistant" and text(messages[7]["content"]) == DONE, "completion changed")
    if sentinel:
        require(messages[8]["role"] == "user" and text(messages[8]["content"]) == sentinel and
                messages[9]["role"] == "assistant" and text(messages[9]["content"]) == RESUMED,
                "resumed turn was not persisted")


class Endpoint(replay.OpenAIReplayEndpoint):
    """Capture raw Chat requests; compare dialect-specific wire data, not normalized transcripts."""
    def __init__(self, plan):
        self.plan = plan
        self.sentinel = replay.SENTINEL_PROMPT + "-" + secrets.token_hex(6)
        self.lock = threading.Lock()
        super().__init__(arm=plan.arm, dialect=plan.arm, session_id=secrets.token_hex(6),
                         snapshot_callback=plan.snapshot, port=plan.port)
        self.http.RequestHandlerClass.timeout = 3
        # Join all local request handlers at close; a successful phase cannot
        # leave a daemon handler writing into the next arm's evidence.
        self.http.daemon_threads = False

    def _handle(self, body):
        with self.lock:
            require(not self.failure, "earlier provider failure")
            return self.decide(body)

    def decide(self, body):
        require(len(self.frames) < 10, "unexpected extra provider request")
        n = len(self.frames) // 2
        self.frames.append({"direction": "request", "body": body})
        require(body["model"] == "fixture" and body["stream"] is True, "unexpected provider request")
        tools = [(t["type"], t["function"]["name"], t["function"]["parameters"]) for t in body["tools"]]
        require(hashlib.sha256(canonical(tools).encode()).hexdigest() == self.plan.schema_sha256,
                "advertised tool schema drift")
        system, *messages = body["messages"]
        require(system["role"] == "system" and len(messages) == 1 + 2*n, "provider history length")
        require(messages[0]["role"] == "user" and text(messages[0]["content"]) == replay.FIXTURE_PROMPT,
                "provider prompt mismatch")
        calls, results = replay._events(messages)
        require(len(calls) == len(results) == min(n, 3), "provider call count")
        for i, call in enumerate(calls):
            sent = self.call_history[i]["tool_calls"][0]
            require(call["id"] == sent["id"] and call["tool"] == sent["function"]["name"] and
                    canonical(call["args"]) == canonical(json.loads(sent["function"]["arguments"])) and
                    messages[2*i+1].get("content") in (None, ""), "provider decision drift")
        require(results[:len(self.result_history)] == self.result_history, "provider result drift")
        self.result_history = results
        expected = (replay.INITIAL, replay.INITIAL, replay.INTERMEDIATE, replay.FINAL, replay.FINAL)
        self._snapshot(("initial", "after_read", "after_first_edit", "after_second_edit", "resume")[n], expected[n])
        if n < 3:
            anchor = replay._tag_read(results[0]["raw"]) if n else None
            if n == 2:
                fresh = replay._tag_edit(results[1]["raw"], self.arm, "review")
                require(anchor != fresh, "first edit did not supply a fresh anchor")
                anchor = fresh
            tool = "read" if not n else tool_name(self.arm)
            args = replay._args(tool, anchor, (None, "state=review", "state=final")[n], self.arm)
            return 200, self._tool_sse("fixture", tool, args, ("read", "edit1", "edit2")[n])
        replay._tag_edit(results[-1]["raw"], self.arm, "final")
        if n == 3:
            self.workflow_messages = messages
        else:
            require(canonical(messages[:-2]) == canonical(self.workflow_messages) and
                    messages[-2]["role"] == "assistant" and text(messages[-2]["content"]) == DONE and
                    messages[-1]["role"] == "user" and text(messages[-1]["content"]) == self.sentinel,
                    "provider resume did not preserve history")
            self.sentinel_seen = True
        return 200, self._text_sse("fixture", DONE if n == 3 else RESUMED)


def sample(pid):
    """A snapshot, not proof that short-lived helpers never existed."""
    output = subprocess.check_output(["/bin/ps", "-ax", "-o", "pid=,ppid=,pgid=,rss=,time=,lstart="],
                                     text=True, env={"LC_ALL": "C"}, timeout=2)
    rows = [row.split(None, 5) for row in output.splitlines()]
    owned = {str(pid)}
    while True:
        count = len(owned)
        owned.update(row[0] for row in rows if row[1] in owned or row[2] == str(pid))
        if len(owned) == count:
            break
    members = [row for row in rows if row[0] in owned]
    require(len(members) == 1 and members[0][0] == members[0][2] == str(pid),
            "missing root or unexpected helper")
    child, _, group, rss, cpu, started = members[0]
    minute, second = cpu.split(":")
    return {"pid": int(child), "group": int(group), "started": started, "rss_bytes": int(rss)*1024,
            "cpu_seconds": 60*int(minute)+float(second), "scope": SCOPE}


def metrics(samples):
    require(samples, "no samples")
    previous = 0
    for row in samples:
        cpu = row["cpu_seconds"]
        require(type(cpu) in (float, int) and math.isfinite(cpu) and cpu >= previous and
                type(row["rss_bytes"]) is int and row["rss_bytes"] > 0, "invalid process sample")
        previous = cpu
    identities = {(r["pid"], r["started"], r["group"], r["scope"]) for r in samples}
    require(len(identities) == 1 and samples[0]["scope"], "sampler identity/scope drift")
    return {"sampled_peak_rss_bytes": max(s["rss_bytes"] for s in samples),
            "idle_rss_bytes": samples[-1]["rss_bytes"], "cpu_through_idle_s": previous}


@dataclass(frozen=True)
class Plan:
    """One fresh, reviewed macOS fixture; not a sandbox policy generator."""
    arm: str
    root: Path
    binaries: tuple[tuple[Path, str], ...]  # Rust pi, or Node followed by the pinned TS CLI
    policy: Path
    policy_sha256: str
    schema_sha256: str
    port: int
    fixture_id: str
    profile_id: str

    def snapshot(self, _boundary):
        path = self.root / "work" / replay.TARGET
        require(path.resolve(strict=True) == path and path.stat().st_size < 1024, "fixture path or size")
        return path.read_bytes()

    def verify(self):
        require(sys.platform == "darwin" and self.arm in ARMS and self.fixture_id and self.profile_id,
                "requires a reviewed macOS plan")
        require(type(self.port) is int and 1 <= self.port <= 65535, "explicit replay port required")
        for digest in (self.schema_sha256, self.fixture_id, self.profile_id):
            require(isinstance(digest, str) and len(digest) == 64 and
                    all(c in "0123456789abcdef" for c in digest), "invalid review digest")
        require(len(self.binaries) == (1 if self.arm == "rust" else 2), "client launch shape")
        for path, digest in (*self.binaries, (self.policy, self.policy_sha256)):
            require(path.is_absolute() and path.resolve(strict=True) == path and
                    hashlib.sha256(path.read_bytes()).hexdigest() == digest, "client or sandbox identity")
        require(self.root.resolve(strict=True) == self.root and self.root.parent == Path("/private/tmp"),
                "noncanonical fixture root")
        for name in ("work", "profile", "sessions", "tmp", "home"):
            path = self.root / name
            require(path.is_dir() and path.resolve() == path, "fixture directory escaped")

    def verify_fresh(self):
        self.verify()
        for name in ("work", "sessions", "tmp", "home"):
            require(not any((self.root / name).iterdir()), "nonfresh fixture")
        require(not os.path.lexists(self.root / "profile/models.json"), "existing fixture models")

    def prepare(self):
        self.verify_fresh()
        with (self.root / "work" / replay.TARGET).open("xb") as f:
            f.write(replay.INITIAL)
        key = "fixture-" + secrets.token_hex(12)
        provider = {"api": "openai-completions", "baseUrl": f"http://127.0.0.1:{self.port}/v1",
                    "apiKey": key, "models": [{"id": "fixture", "name": "fixture", "input": ["text"],
                    "reasoning": False, "contextWindow": 128000, "maxTokens": 4096,
                    "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0}}]}
        with (self.root / "profile/models.json").open("x") as f:
            json.dump({"providers": {"replay": provider}}, f)
        return key

    def launch(self, key, session):
        self.verify()
        args = ["/usr/bin/sandbox-exec", "-f", str(self.policy), *(str(p) for p, _ in self.binaries),
                "--approve" if self.arm == "typescript" else "--trust", "--mode", "rpc",
                "--provider", "replay", "--model", "fixture", "--api-key", key,
                "--session-dir", str(self.root / "sessions"), "--tools", "read," + tool_name(self.arm)]
        if session:
            args += ["--session", session[0]]
        env = {"HOME": str(self.root / "home"), "TMPDIR": str(self.root / "tmp"),
               "PI_CODING_AGENT_DIR": str(self.root / "profile"), "PI_SKIP_VERSION_CHECK": "1",
               "PI_OFFLINE": "1", "LC_CTYPE": "C.UTF-8", "PATH": "/usr/bin:/bin", "TERM": "dumb"}
        return args, self.root / "work", env

    def persisted(self, identity, calls, results, sentinel, record):
        path = Path(identity[0])
        require(list((self.root / "sessions").rglob("*.jsonl")) == [path] and
                path.resolve(strict=True) == path and path.stat().st_size < TOTAL_LIMIT, "session path/count")
        # Resume appends to the same file. Preserve the exact first exit too.
        raw = path.read_bytes()
        record["session_sha256"] = hashlib.sha256(raw).hexdigest()
        record["session_jsonl"] = raw.decode("utf-8")
        header, *rows = [json.loads(line) for line in raw.splitlines()]
        require(header["type"] == "session" and header["id"] == identity[1] and
                Path(header["cwd"]) == self.root / "work", "session header identity")
        verify_history([r["message"] for r in rows if r["type"] == "message"], calls, results, sentinel)
        require(self.snapshot("exit") == replay.FINAL, "final fixture bytes")


class Pipe:
    def __init__(self, record, arm=None):
        self.arm = arm
        self.capacity_session = None
        self.record = record
        self.frames = record["frames"] = []
        self.inbox = queue.Queue()
        self.stop = threading.Event()
        self.threads = []
        self.stderr = bytearray()
        self.errors = []
        self.seq = 0

    def read(self):
        total = 0
        try:
            for _ in range(10000):
                line = self.proc.stdout.readline(LINE_LIMIT+1)
                if not line:
                    return
                total += len(line)
                require(line.endswith(b"\n") and len(line) <= LINE_LIMIT and total <= TOTAL_LIMIT,
                        "unbounded or incomplete stdout frame")
                frame = json.loads(line.decode("utf-8"))
                canonical(frame)  # Reject NaN/Infinity before they enter the evidence.
                require(isinstance(frame, dict) and isinstance(frame.get("type"), str), "invalid frame")
                received = time.monotonic()
                self.frames.append({"at_s": received-self.start, "frame": frame})
                # pi-fold emits fire-and-forget status changes even during EOF
                # shutdown. Retain them in the bounded raw log, not as replies.
                if frame["type"] == "extension_ui_request":
                    require(self.arm == "typescript" and frame.get("method") == "setStatus"
                            and frame.get("statusKey") == "pi-fold-active-context"
                            and isinstance(frame.get("statusText", ""), str)
                            and isinstance(frame.get("id"), str)
                            and set(frame) <= {"type", "id", "method", "statusKey", "statusText"},
                            "unexpected extension UI request")
                    require(str(uuid.UUID(frame["id"])) == frame["id"], "invalid status ID")
                    continue
                self.inbox.put((received, frame))
            raise Invalid("too many frames")
        except Exception as exc:
            self.errors.append(str(exc))
        finally:
            self.inbox.put(None)

    def drain(self):
        while chunk := self.proc.stderr.read1(4096):
            self.stderr.extend(chunk)
            del self.stderr[:-65536]

    def measure(self, sampler):
        try:
            while not self.stop.is_set():
                row = sampler(self.proc.pid)
                self.record["samples"].append({**row, "at_s": time.monotonic()-self.start})
                self.stop.wait(.1)
        except Exception as exc:
            self.errors.append(str(exc))

    def frame(self):
        remaining = self.deadline - time.monotonic()
        require(remaining > 0, "deadline exceeded")
        try:
            item = self.inbox.get(timeout=remaining)
        except queue.Empty as exc:
            raise Invalid("RPC deadline exceeded") from exc
        require(item is not None and not self.errors, f"EOF or reader failure: {self.errors}")
        _, frame = item
        require(frame["type"] not in ("error", "extension_error", "event_serialize_error") and
                frame.get("error") is None, "RPC event error")
        return item

    def request(self, kind, **params):
        self.seq += 1
        rid = f"rpc-{self.seq}"
        data = canonical({"id": rid, "type": kind, **params}).encode() + b"\n"
        require(len(data) < 512, "request exceeds atomic pipe write bound")
        sent = time.monotonic()
        self.record.setdefault("commands", []).append({"at_s": sent-self.start, "frame": json.loads(data)})
        require(os.write(self.proc.stdin.fileno(), data) == len(data), "short command write")
        while True:
            at, frame = self.frame()
            if frame["type"] == "response":
                require(at >= sent and frame.get("id") == rid and frame.get("command") == kind
                        and frame.get("success") is True,
                        "uncorrelated or failed response")
                return sent, at, frame.get("data")
            if (self.arm == "typescript" and kind == "get_state" and self.seq == 1
                    and frame["type"] == "entry_appended"):
                # Extension binding precedes the first get_state reply. Check
                # this startup record against the session in that actual reply.
                entry = frame.get("entry")
                require(set(frame) == {"type", "entry"} and isinstance(entry, dict)
                        and entry.get("type") == "custom" and "error" not in entry
                        and entry.get("customType") == "pi-fold-context-event", "unexpected startup entry")
                data = entry.get("data")
                require(self.capacity_session is None and isinstance(data, dict) and "error" not in data
                        and data.get("v") == 1 and data.get("kind") == "context.capacity"
                        and data.get("window_tokens") == 128000 and data.get("mode") == "descriptor"
                        and isinstance(data.get("session_id"), str) and data["session_id"],
                        "unexpected capacity record")
                self.capacity_session = data["session_id"]
                continue
            require(frame["type"] == "agent_settled" or (kind == "prompt" and
                    frame["type"] in ("agent_start", "turn_start", "message_start")),
                    f"unexpected {frame['type']} before {kind} acknowledgement")

    def state(self, settling=False):
        for _ in range(50):
            _, at, data = self.request("get_state")
            path, sid, model = data["sessionFile"], data["sessionId"], data["model"]
            require(isinstance(path, str) and Path(path).is_absolute() and isinstance(sid, str) and sid.strip(),
                    "missing session identity")
            require(self.capacity_session in (None, sid), "capacity record for another session")
            require((model["provider"], model["id"]) == ("replay", "fixture"), "wrong model")
            if data["isStreaming"] is False and data["isCompacting"] is False:
                return at, (path, sid)
            require(settling and type(data["isStreaming"]) is bool and type(data["isCompacting"]) is bool,
                    "invalid or busy initial state")
            time.sleep(.01)
        raise Invalid("did not settle")

    def turn(self, identity, prompt, expected):
        sent, ack, data = self.request("prompt", message=prompt, streamingBehavior="followUp")
        require(data.get("disposition") == "started", "prompt not started")
        self.record["ack_s"] = ack-sent
        deltas, events = [], []
        while True:
            at, event = self.frame()
            events.append(event)
            kind = event["type"]
            require(kind not in ("response", "agent_settled") and
                    not kind.startswith(("auto_retry_", "auto_compaction_", "failover_")),
                    f"unexpected {kind} during turn")
            if kind in ("message_update", "text_delta"):
                update = event if kind == "text_delta" else event["assistantMessageEvent"]
                require(update["type"] != "error", "assistant error")
                if update["type"] in ("text_delta", "textDelta") and update.get("delta"):
                    self.record.setdefault("first_text_s", at-sent)
                    deltas.append(update["delta"])
            if kind == "tool_execution_end":
                require(event["isError"] is False, "failed tool")
            if kind == "agent_end":
                require("".join(deltas) == expected, "missing or incorrect streamed completion")
                self.record["agent_end_s"] = at-sent
                break
        idle, after = self.state(settling=True)
        require(after == identity, "session changed during turn")
        self.record["settled_s"] = idle-sent
        return events

    def run(self, launch, sentinel, previous=None, *, sampler=sample, idle=IDLE_SECONDS):
        argv, cwd, env = launch
        self.record["samples"] = []
        self.start = time.monotonic()
        self.deadline = self.start + 30
        self.proc = subprocess.Popen(argv, cwd=cwd, env=env, start_new_session=True,
                                     stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        try:
            os.set_blocking(self.proc.stdin.fileno(), False)
            for target, args in ((self.read, ()), (self.drain, ()), (self.measure, (sampler,))):
                thread = threading.Thread(target=target, args=args, daemon=True)
                thread.start()
                self.threads.append(thread)
            ready, identity = self.state()
            self.record.update(ready_s=ready-self.start, identity=identity)
            if previous:
                old, calls, results = previous
                require(old == identity, "resumed another file or session")
                _, restored, data = self.request("get_messages")
                verify_history(data["messages"], calls, results)
                self.record["history_s"] = restored-self.start
                events = self.turn(identity, sentinel, RESUMED)
                require(not any(e["type"].startswith("tool_execution_") for e in events), "resume used tools")
            else:
                events = self.turn(identity, replay.FIXTURE_PROMPT, DONE)
            time.sleep(idle)
            self.stop.set()
            self.threads[-1].join(timeout=3)
            require(not self.threads[-1].is_alive(), "sampler did not stop")
            last = sampler(self.proc.pid)
            self.record["samples"].append({**last, "at_s": time.monotonic()-self.start})
            require(time.monotonic() < self.deadline, "phase deadline")
            self.record.update(metrics(self.record["samples"]))
            self.record["idle_interval_s"] = idle
        finally:
            self.close()
        require(not self.errors and self.record["exit"] == 0 and self.record["clean"],
                f"client or cleanup failure: {self.errors}")
        return identity, events

    def reap(self):
        # Do not use Popen.poll() before wait4: it would consume the status
        # and discard rusage. This driver is the client's only waiter.
        if self.proc.returncode is not None or self.record.get("lost_status"):
            return
        try:
            pid, status, usage = os.wait4(self.proc.pid, os.WNOHANG)
        except ChildProcessError:
            self.record["lost_status"] = True
            self.errors.append("lost root wait status and CPU accounting")
            return
        if pid:
            self.proc.returncode = os.waitstatus_to_exitcode(status)
            user, system = usage.ru_utime, usage.ru_stime
            if all(math.isfinite(t) and t >= 0 for t in (user, system)):
                self.record.update(root_user_s=user, root_system_s=system)
            else:
                self.errors.append("invalid wait4 CPU")

    def close(self):
        self.stop.set()
        p = self.proc
        p.stdin.close()
        for sig in (None, signal.SIGTERM, signal.SIGKILL):
            if sig:
                # Never signal a possibly reused group after reaping its leader.
                if p.returncode is not None or self.record.get("lost_status"):
                    self.errors.append("unable to confirm process-group exit")
                    break
                self.errors.append(f"required signal {sig.name} after stdin EOF")
                try:
                    os.killpg(p.pid, sig)
                except ProcessLookupError:
                    pass
                except PermissionError as exc:
                    self.errors.append(str(exc))
            until = time.monotonic() + (2 if not sig else 1)
            while time.monotonic() < until:
                self.reap()
                try:
                    os.killpg(p.pid, 0)
                except ProcessLookupError:
                    break
                except PermissionError:
                    # A denied query is not evidence of exit. Wait for ESRCH
                    # or invalidate this arm even if wait4 already returned.
                    self.record["group_query_denied"] = True
                time.sleep(.02)
            else:
                continue
            break
        else:
            self.errors.append("process group survived cleanup")
        for thread in self.threads:
            thread.join(timeout=3)
        if any(thread.is_alive() for thread in self.threads):
            self.errors.append("pipe or sampler thread survived")
        else:
            p.stdout.close()
            p.stderr.close()
        while not self.inbox.empty():
            extra = self.inbox.get_nowait()
            if extra and (extra[1].get("type") != "agent_settled" or extra[1].get("error")):
                self.errors.append("unexpected trailing frame")
        self.reap()
        if p.returncode is None:
            self.errors.append("unreaped client")
        self.record.update(exit=p.returncode, clean=not self.errors, errors=self.errors,
                           stderr=bytes(self.stderr).decode("utf-8", "replace"))


def run_arm(plan, record):
    key = plan.prepare()
    with Endpoint(plan) as server:
        record.update(provider=server.frames, sentinel=server.sentinel, snapshots=[])
        previous = None
        for phase in ("workflow", "resume"):
            record[phase] = {}
            launch = plan.launch(key, previous[0] if previous else None)
            try:
                identity, events = Pipe(record[phase], plan.arm).run(launch, server.sentinel, previous)
            finally:
                record["provider_failure"] = server.failure
                record["snapshots"] = [raw.hex() for raw in server.snapshot_bytes]
            require(not server.failure and len(server.frames) == (10 if previous else 8), "replay failure")
            calls, results = replay._events(server.workflow_messages)
            if not previous:
                verify_tools(plan.arm, events, calls, results)
            else:
                require(server.sentinel_seen, "missing sentinel")
            plan.persisted(identity, calls, results, server.sentinel if previous else None, record[phase])
            previous = identity, calls, results
        plan.verify()
    require(not server.failure and len(server.frames) == 10, "late replay failure")
    record["ok"] = True


def external_pi_cli(package: Path, latest_version: str) -> Path:
    """Check a reviewed installation against the wrapper's fresh registry lookup."""
    package = package.resolve(strict=True)
    checkout = Path(__file__).resolve().parents[2]
    require(not package.is_relative_to(checkout), "use an external Pi installation")
    manifest = json.loads((package / "package.json").read_bytes())
    require(manifest.get("name") == "@earendil-works/pi-coding-agent", "wrong Pi package")
    require(isinstance(latest_version, str) and latest_version and
            manifest.get("version") == latest_version, "installed Pi does not match latest release")
    entry = manifest.get("bin", {}).get("pi")
    require(isinstance(entry, str) and entry, "missing Pi CLI entry point")
    cli = (package / entry).resolve(strict=True)
    require(cli.is_file() and cli.is_relative_to(package) and not cli.is_relative_to(checkout),
            "Pi CLI must belong to the external package")
    return cli


def paired(plans, destination, *, typescript_package: Path, latest_version: str):
    """One pair qualifies each plan shape before separate measurement authority.

    A caller must own the approved lease and evidence directory. Stop on first
    failure rather than silently retrying or consuming unused client slots.
    """
    require(1 <= len(plans) <= 50, "invalid pair count")
    seen, identities = set(), {}
    # Refuse mismatched or malformed plans before consuming any client slot.
    raw_paths = {}
    cli = external_pi_cli(typescript_package, latest_version)
    for i, pair in enumerate(plans):
        require(set(pair) == set(ARMS), "missing or extra arm")
        require(pair["rust"].fixture_id == pair["typescript"].fixture_id, "fixture mismatch")
        require(pair["rust"].port == pair["typescript"].port, "different replay ports")
        for arm, plan in pair.items():
            require(plan.arm == arm and plan.root not in seen, "wrong arm or reused workspace")
            plan.verify_fresh()
            if arm == "typescript":
                require(plan.binaries[1][0] == cli, "plan does not use the reviewed external Pi CLI")
            raw = destination.with_name(f"{destination.name}.{i:02}.{arm}.json")
            require(not os.path.lexists(raw), "existing raw evidence")
            raw_paths[i, arm] = raw
            seen.add(plan.root)
            identity = (plan.binaries, plan.schema_sha256, plan.profile_id, plan.fixture_id, plan.port)
            require(identities.setdefault(arm, identity) == identity, "build or fixture changed")
    output = {"schema": "pi.headless-rpc.v1", "scope": SCOPE, "pairs": [], "complete": False,
              "typescript_version": latest_version, "comparison_allowed": False}
    with destination.open("x") as result:
        try:
            for i, pair in enumerate(plans):
                order = ARMS if i % 2 == 0 else ARMS[::-1]
                group = {"order": order, "arms": {}}
                output["pairs"].append(group)
                for arm in order:
                    plan = pair[arm]
                    record = group["arms"][arm] = {"ok": False, "root": str(plan.root),
                        "build": [digest for _, digest in plan.binaries], "policy": plan.policy_sha256,
                        "fixture": plan.fixture_id, "profile": plan.profile_id, "schemas": plan.schema_sha256}
                    # Release bulky frames before the next arm; keep the raw
                    # artifact even if an incomplete arm ends the whole run.
                    raw = raw_paths[i, arm]
                    record["raw"] = raw.name
                    with raw.open("xb") as stream:
                        try:
                            run_arm(plan, record)
                        except Exception as exc:
                            record.update(ok=False, failure=str(exc))
                            raise
                        finally:
                            payload = json.dumps(record, allow_nan=False).encode()
                            stream.write(payload)
                            record["raw_sha256"] = hashlib.sha256(payload).hexdigest()
                            del payload
                            record.pop("provider", None)
                            for phase in ("workflow", "resume"):
                                for field in ("frames", "commands", "samples", "stderr", "session_jsonl"):
                                    record.get(phase, {}).pop(field, None)
            output["complete"] = True
        except Exception as exc:
            output["failure"] = str(exc)
            raise
        finally:
            json.dump(output, result, allow_nan=False)
    return output


def self_test():
    """Use only a Python pipe peer and fabricated observations. No sockets or ps."""
    fake = '''import json, sys
for line in sys.stdin:
    req = json.loads(line)
    kind = req['type']
    data = {'get_state': {'model': {'id':'fixture','provider':'replay'},'sessionId':'s',
        'sessionFile':'/fake/s.jsonl','isStreaming':False,'isCompacting':False},
        'get_messages': {'messages':json.loads(sys.argv[1])}, 'prompt':{'disposition':'started'}}[kind]
    print(json.dumps(dict(type='response',id=req['id'],command=kind,success=True,data=data)),flush=True)
    if kind == 'prompt':
        for event in json.loads(sys.argv[2]): print(json.dumps(event),flush=True)
'''
    def launch(history, events):
        return [sys.executable, "-IB", "-c", fake, canonical(history), canonical(events)], Path.cwd(), {}

    def fabricated(pid):
        return dict(pid=pid, group=pid, started="synthetic", scope="synthetic", rss_bytes=1, cpu_seconds=0)

    def reject(fn, *args):
        try:
            fn(*args)
        except (Invalid, replay.ReplayError):
            return
        raise AssertionError("accepted corrupt evidence")

    reject(external_pi_cli, Path(__file__).resolve().parent, "1.0.0")
    with tempfile.TemporaryDirectory() as tmp:
        package = Path(tmp).resolve()
        cli = package / "pi.js"
        cli.touch()
        metadata = {"name": "@earendil-works/pi-coding-agent", "version": "1.0.0",
                    "bin": {"pi": cli.name}}
        (package / "package.json").write_text(canonical(metadata))
        require(external_pi_cli(package, "1.0.0") == cli, "external CLI selection")
        reject(external_pi_cli, package, "1.1.0")
        metadata["bin"]["pi"] = str(Path(__file__).resolve())
        (package / "package.json").write_text(canonical(metadata))
        reject(external_pi_cli, package, "1.0.0")

    def terminal(reply):
        return [{"type": "message_update", "assistantMessageEvent": {"type": "text_delta", "delta": reply}},
                {"type": "agent_end"}]

    def bad_peer(code, observed):
        argv, cwd, env = launch([], terminal(DONE))
        argv[3] = code
        Pipe(observed).run((argv, cwd, env), "sentinel", sampler=fabricated, idle=0)

    for peer in (fake.replace("id=req['id']", "id='wrong'"),
                 fake.replace("'sessionFile':'/fake/s.jsonl'", "'sessionFile':None"),
                 fake.replace("'disposition':'started'", "'disposition':'queued'"),
                 fake.replace("success=True", "success=False"),
                 fake.replace("for event in json.loads", "print('{\"type\":\"auto_retry_start\"}');\n        for event in json.loads"),
                 fake.replace("print(json.dumps(dict", "print('not JSON');print(json.dumps(dict")):
        observed = {}
        reject(bad_peer, peer, observed)
        require(observed["exit"] is not None, "synthetic client left alive")

    status = dict(type="extension_ui_request", id=str(uuid.uuid4()), method="setStatus",
                  statusKey="pi-fold-active-context")
    capacity = dict(type="entry_appended", entry=dict(type="custom", customType="pi-fold-context-event",
                    data=dict(v=1, kind="context.capacity", session_id="s", window_tokens=128000, mode="descriptor")))

    def startup(notices, tail, arm="typescript", peer=fake):
        argv, cwd, env = launch([], terminal(DONE))
        argv[3] = "".join(f"print({canonical(f)!r},flush=True)\n" for f in notices) + peer + (
            f"\nprint({canonical(tail)!r},flush=True)\n")
        observed = {}
        Pipe(observed, arm).run((argv, cwd, env), "sentinel", sampler=fabricated, idle=0)
        frames = [row["frame"] for row in observed["frames"]]
        require(frames[:len(notices)] == notices and frames[-1] == tail, "missing raw startup/shutdown events")

    startup([status, capacity], status)
    reject(startup, [status], status, "rust")
    reject(startup, [capacity], status, "typescript", fake.replace("'sessionId':'s'", "'sessionId':'other'"))
    reject(startup, [status, capacity], status, "typescript", fake.replace("id=req['id']", "id='wrong'"))
    reject(startup, [capacity, capacity], status)
    reject(startup, [dict(type="entry_appended", entry={"type": "message"})], status)
    for invalid in ({**status, "method": "confirm"}, {**status, "statusKey": "other"},
                    {**status, "error": "failed"}, {"type": "extension_error"}):
        reject(startup, [invalid], status)
        reject(startup, [status], invalid)

    for arm in ARMS:
        edit = tool_name(arm)
        history = [{"role": "user", "content": replay.FIXTURE_PROMPT}]
        events, calls, results = [], [], []
        for i, (name, anchor, line) in enumerate((("read", None, None), (edit, "2#ZJ", "state=review"),
                                                  (edit, "2#RX", "state=final"))):
            cid = f"c{i}"
            args = replay._args(name, anchor, line, arm)
            tag = ("ZJ", "RX", "XS")[i]
            raw = "2#ZJ:state=draft" if not i else (f"{replay.RUST_HEADING}\n2#{tag}" if arm == "rust"
                                                   else f"--- Anchors 1-3 ---\n2#{tag}:{line}")
            content = [{"type": "text", "text": raw}]
            calls.append(dict(id=cid, tool=name, args=args))
            results.append(dict(id=cid, tool=name, raw=raw))
            events.extend([dict(type="tool_execution_start", toolName=name, toolCallId=cid, args=args),
                           dict(type="tool_execution_end", toolName=name, toolCallId=cid, isError=False,
                                result={"content": content})])
            history.extend([dict(role="assistant", content=[dict(type="toolCall", id=cid, name=name, arguments=args)]),
                            dict(role="toolResult", toolName=name, toolCallId=cid, isError=False, content=content)])
        history.append(dict(role="assistant", content=DONE))
        record = {}
        identity, observed = Pipe(record).run(launch([], events+terminal(DONE)), "sentinel",
                                              sampler=fabricated, idle=0)
        require(record["root_user_s"] >= 0 and record["root_system_s"] >= 0, "missing wait4")
        captured = [row["frame"] for row in record["frames"]]
        require(captured[0]["command"] == captured[-1]["command"] == "get_state" and
                captured[1]["command"] == "prompt" and captured[2:-1] == observed,
                "missing RPC evidence")
        verify_tools(arm, observed, calls, results)
        Pipe({}).run(launch(history, terminal(RESUMED)), "sentinel", (identity, calls, results), sampler=fabricated, idle=0)
        reject(verify_tools, arm, events[:-2], calls, results)
        reject(verify_tools, arm, events[::-1], calls, results)
        reject(verify_history, history[:-1], calls, results)
        reject(verify_tools, arm, [events[0], {**events[1], "isError": True}, *events[2:]], calls, results)
        reject(verify_history, [*history[:-1], {"role": "assistant", "content": "wrong"}], calls, results)
        reject(metrics, [{**fabricated(1), "cpu_seconds": float("nan")}])
        reject(metrics, [fabricated(1), fabricated(2)])
        calls[2]["args"]["edits"][0]["pos"] = "2#ZJ"
        reject(verify_tools, arm, events, calls, results)
    print("PASS synthetic only: two dialects, fresh anchors, restart/history, bad order/count/identity/CPU")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--self-test", action="store_true", required=True)
    parser.parse_args()
    self_test()
