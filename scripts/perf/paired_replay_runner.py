#!/usr/bin/env python3
"""Synthetic OpenAI Chat capture plus isolated PTY lifecycle controls.

Only synthetic tests are runnable; no real-client mode is exposed.
"""
from __future__ import annotations
import argparse, importlib.util, json, re, os, pty, select, signal, subprocess, sys, termios, time, http.server, threading, http.client
from collections import deque
from pathlib import Path
from typing import Any, Mapping, Sequence

SCHEMA = "pi.daily-workflow-replay.capture.v1"
PROVIDER = "openai-chat-completions"
INITIAL = b"header\nstate=draft\nfooter\n"
INTERMEDIATE = b"header\nstate=review\nfooter\n"
FINAL = b"header\nstate=final\nfooter\n"
TARGET = "fixture.txt"
ALPHABET = "ZPMQVRWSNKTXJBYH"
READ_TAG = re.compile(rf"(?m)^2#([{ALPHABET}]{{2,4}}):state=draft$")
TS_HEADING = re.compile(r"^--- Anchors (\d+)-(\d+) ---$")
RUST_HEADING = "Anchors (post-edit; use these fresh tags):"
TAG_ONLY = re.compile(rf"^2#([{ALPHABET}]{{2,4}})$")
TS_TAG = re.compile(rf"^2#([{ALPHABET}]{{2,4}}):state=(review|final)$")

class ReplayError(ValueError):
    pass


def _tool(name: str, params: dict[str, Any]) -> dict[str, Any]:
    return {"type":"function", "function":{"name":name,"description":"synthetic fixture schema","parameters":params}}


def schemas(dialect: str) -> list[dict[str, Any]]:
    read_props = {"path":{"type":"string"}}
    if dialect == "rust": read_props["hashline"] = {"type":"boolean"}
    elif dialect != "typescript": raise ReplayError("dialect must be rust or typescript")
    # Source-verified against installed pi-hashline-edit@0.9.0: edit.ts:79-99,
    # 167-183, 583-592. Runtime advertisement remains unverified; the endpoint
    # validates each request's actual tools[] before replaying a decision.
    edit = {"type":"object","properties":{"path":{"type":"string"},"edits":{"type":"array","items":{
        "type":"object","properties":{"op":{"type":"string","enum":["replace","prepend","append"]},
        "pos":{"type":"string"},"end":{"type":"string"},"lines":{"type":"array","items":{"type":"string"}}},
        "required":["op","pos","lines"]}}},"required":["path","edits"]}
    read = {"type":"object","properties":read_props,"required":["path"]}
    return [_tool("read",read),_tool("hashline_edit" if dialect=="rust" else "edit",edit)]


def _args(name: str, anchor: str | None, replacement: str | None, dialect: str) -> dict[str, Any]:
    if name == "read": return {"path":TARGET, **({"hashline":True} if dialect=="rust" else {})}
    return {"path":TARGET,"edits":[{"op":"replace","pos":anchor,"lines":[replacement]}]}


def _call(cid: str, name: str, args: dict[str, Any]) -> dict[str, Any]:
    return {"role":"assistant","content":"","tool_calls":[{"id":cid,"type":"function","function":{"name":name,"arguments":json.dumps(args,separators=(",",":"))}}]}


def _result(cid: str, text: str) -> dict[str, Any]:
    # OpenAI Chat has no result status; do not invent isError/status.
    return {"role":"tool","tool_call_id":cid,"content":text}


def _events(messages: list[dict[str, Any]]) -> tuple[list[dict[str, Any]],list[dict[str, Any]]]:
    calls=[]; results=[]; pending=None; seen=set()
    for m in messages:
        if not isinstance(m,dict): raise ReplayError("provider message must be an object")
        if m.get("role")=="assistant" and "tool_calls" in m:
            if pending is not None: raise ReplayError("call before prior matching result")
            batch=m["tool_calls"]
            if not isinstance(batch,list) or len(batch)!=1: raise ReplayError("require one tool call per turn")
            item=batch[0]; cid=item.get("id"); fn=item.get("function")
            if not isinstance(cid,str) or not cid or cid in seen or not isinstance(fn,dict): raise ReplayError("call ID must be unique in this session")
            try: args=json.loads(fn["arguments"])
            except (KeyError,TypeError,json.JSONDecodeError) as e: raise ReplayError("tool arguments must be raw JSON") from e
            if not isinstance(args,dict): raise ReplayError("tool args must be an object")
            pending={"id":cid,"tool":fn.get("name"),"args":args}; calls.append(pending); seen.add(cid)
        elif m.get("role")=="tool":
            if pending is None or m.get("tool_call_id")!=pending["id"]: raise ReplayError("result ID must match preceding call")
            if not isinstance(m.get("content"),str): raise ReplayError("tool result text must be preserved")
            if any(k in m for k in ("status","isError","is_error")): raise ReplayError("do not fabricate OpenAI tool status")
            results.append({"id":pending["id"],"tool":pending["tool"],"raw":m["content"]}); pending=None
        elif pending is not None: raise ReplayError("non-tool message interrupted call/result pair")
    if pending is not None: raise ReplayError("missing matching tool result")
    return calls,results


def _tag_read(raw: str) -> str:
    tags=READ_TAG.findall(raw)
    if len(tags)!=1: raise ReplayError("read result needs exactly one line-2 draft hashline tag")
    return "2#"+tags[0]


def _tag_edit(raw: str, dialect: str, state: str) -> str:
    tags=[]; lines=raw.splitlines()
    if dialect=="rust":
        try: start=lines.index(RUST_HEADING)+1
        except ValueError as e: raise ReplayError("Rust edit result lacks fresh-tag heading") from e
        for line in lines[start:]:
            m=TAG_ONLY.fullmatch(line)
            if m: tags.append("2#"+m.group(1))
    else:
        block=False
        for line in lines:
            h=TS_HEADING.fullmatch(line)
            if h:
                lo,hi=map(int,h.groups()); block=lo<=2<=hi; continue
            if block:
                m=TS_TAG.fullmatch(line)
                if m and m.group(2)==state: tags.append("2#"+m.group(1))
    if len(tags)!=1: raise ReplayError(f"edit output needs one fresh line-2 {state} tag in its dialect block")
    return tags[0]


FIXTURE_PROMPT = "Read fixture.txt and make two anchored edits."
SENTINEL_PROMPT = "daily-workflow-resume-sentinel-unique"
REQUEST_LIMIT = 128 * 1024
DIAGNOSTIC_LIMIT = 2048


def _json_schema_accepts(value: Any, schema: dict[str, Any]) -> bool:
    typ = schema.get("type")
    if typ == "object":
        if not isinstance(value, dict) or not set(schema.get("required", ())) <= value.keys():
            return False
        props = schema.get("properties", {})
        return all(k in props and _json_schema_accepts(v, props[k]) for k, v in value.items())
    if typ == "array":
        return isinstance(value, list) and all(_json_schema_accepts(v, schema.get("items", {})) for v in value)
    if typ == "string":
        return isinstance(value, str) and ("enum" not in schema or value in schema["enum"])
    if typ == "boolean":
        return type(value) is bool
    return True


def _advertised_tools(body: dict[str, Any], dialect: str) -> tuple[str, dict[str, Any], dict[str, Any]]:
    tools = body.get("tools")
    if not isinstance(tools, list):
        raise ReplayError("request must advertise function tool schemas")
    found = {}
    for entry in tools:
        fn = entry.get("function") if isinstance(entry, dict) else None
        if not isinstance(fn, dict) or not isinstance(fn.get("name"), str) or not isinstance(fn.get("parameters"), dict):
            raise ReplayError("malformed advertised function schema")
        if fn["name"] in found:
            raise ReplayError("duplicate advertised tool name")
        found[fn["name"]] = fn["parameters"]
    edit_name = "hashline_edit" if dialect == "rust" else "edit"
    if set(found) != {"read", edit_name}:
        raise ReplayError("only advertised read and dialect edit tools are allowed")
    read_schema, edit_schema = found["read"], found[edit_name]
    rp = read_schema.get("properties", {})
    ep = edit_schema.get("properties", {})
    item = ep.get("edits", {}).get("items", {}) if isinstance(ep.get("edits"), dict) else {}
    ip = item.get("properties", {}) if isinstance(item, dict) else {}
    if (read_schema.get("type") != "object" or "path" not in read_schema.get("required", ())
            or rp.get("path", {}).get("type") != "string"):
        raise ReplayError("advertised read schema lacks required path")
    if dialect == "rust" and rp.get("hashline", {}).get("type") != "boolean":
        raise ReplayError("Rust read schema does not advertise hashline boolean")
    if (edit_schema.get("type") != "object" or not {"path", "edits"} <= set(edit_schema.get("required", ()))
            or not {"op", "pos", "lines"} <= set(item.get("required", ()) if isinstance(item, dict) else ())
            or ip.get("op", {}).get("enum") is None):
        raise ReplayError("advertised edit schema does not support anchored replace")
    return edit_name, read_schema, edit_schema


class OpenAIReplayEndpoint:
    """Small localhost-only Chat Completions SSE endpoint with one arm/session state."""
    def __init__(self, *, arm: str, dialect: str, session_id: str,
                 snapshot_callback: Any, request_limit: int = REQUEST_LIMIT,
                 diagnostic_limit: int = DIAGNOSTIC_LIMIT, port: int | None = None):
        if dialect not in ("rust", "typescript") or not arm or not session_id:
            raise ReplayError("arm, session_id, and supported dialect are required")
        if request_limit < 1024 or diagnostic_limit < 128:
            raise ReplayError("request and diagnostic bounds are too small")
        # Synthetic tests can omit the port. An explicit policy endpoint must
        # bind exactly or fail, never fall back to an OS-selected port.
        if port is not None and (type(port) is not int or not 1 <= port <= 65535):
            raise ReplayError("explicit replay port must be an integer in 1..65535")
        self.arm, self.dialect, self.session_id = arm, dialect, session_id
        self.snapshot_callback = snapshot_callback
        self.request_limit, self.diagnostic_limit = request_limit, diagnostic_limit
        self.frames: list[dict[str, Any]] = []
        self.advertised_tools: list[dict[str, Any]] | None = None
        self.snapshot_bytes: list[bytes] = []
        self.expected_prefix: list[dict[str, Any]] | None = None
        self.initial_messages: list[dict[str, Any]] | None = None
        self.workflow_messages: list[dict[str, Any]] | None = None
        self.resume_messages: list[dict[str, Any]] | None = None
        self.final_message: dict[str, Any] | None = None
        self.call_history: list[dict[str, Any]] = []
        self.result_history: list[dict[str, Any]] = []
        self.completed = False
        self.sentinel_seen = False
        self.failure: str | None = None
        endpoint = self

        class Handler(http.server.BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"
            server_version = "synthetic-openai-replay/1"

            def do_POST(self) -> None:
                if self.path != "/v1/chat/completions":
                    self.send_error(404)
                    return
                try:
                    raw_len = self.headers.get("Content-Length")
                    if raw_len is None or not raw_len.isdecimal():
                        raise ReplayError("Content-Length is required")
                    length = int(raw_len)
                    if not 0 < length <= endpoint.request_limit:
                        raise ReplayError("request body exceeds configured size bound")
                    raw = self.rfile.read(length)
                    if len(raw) != length:
                        raise ReplayError("truncated request body")
                    body = json.loads(raw)
                    status, stream = endpoint._handle(body)
                    encoded = stream.encode("utf-8")
                    self.send_response(status)
                    self.send_header("Content-Type", "text/event-stream; charset=utf-8" if status == 200 else "application/json")
                    self.send_header("Cache-Control", "no-cache")
                    self.send_header("Content-Length", str(len(encoded)))
                    self.end_headers()
                    self.wfile.write(encoded)
                except Exception as exc:
                    endpoint.failure = str(exc)[:endpoint.diagnostic_limit]
                    detail = json.dumps({"error": endpoint.failure}, separators=(",", ":")).encode()
                    self.send_response(400)
                    self.send_header("Content-Type", "application/json")
                    self.send_header("Content-Length", str(len(detail)))
                    self.end_headers()
                    self.wfile.write(detail)

            def do_GET(self) -> None:
                self.send_error(405)

            def log_message(self, *_: Any) -> None:
                return

        class LoopbackServer(http.server.ThreadingHTTPServer):
            allow_reuse_port = False

        self.http = LoopbackServer(("127.0.0.1", 0 if port is None else port), Handler)
        self.thread: threading.Thread | None = None

    @property
    def url(self) -> str:
        return f"http://127.0.0.1:{self.http.server_port}/v1/chat/completions"

    def start(self) -> "OpenAIReplayEndpoint":
        if self.thread is not None:
            raise ReplayError("endpoint already started")
        self.thread = threading.Thread(target=self.http.serve_forever, daemon=True)
        self.thread.start()
        return self

    def close(self) -> None:
        # shutdown() blocks forever if serve_forever() has not been started.
        if self.thread is not None:
            self.http.shutdown()
            self.thread.join(timeout=2)
            self.thread = None
        self.http.server_close()

    def __enter__(self) -> "OpenAIReplayEndpoint":
        return self.start()

    def __exit__(self, *_: Any) -> None:
        self.close()

    def _snapshot(self, boundary: str, expected: bytes) -> None:
        actual = self.snapshot_callback(boundary)
        if not isinstance(actual, bytes) or actual != expected:
            raise ReplayError(f"workspace bytes mismatch at {boundary}")
        if boundary in ("initial", "after_first_edit", "after_second_edit"):
            index = {"initial": 0, "after_first_edit": 1, "after_second_edit": 2}[boundary]
            while len(self.snapshot_bytes) <= index:
                self.snapshot_bytes.append(b"")
            self.snapshot_bytes[index] = actual

    def _request_events(self, body: dict[str, Any]) -> tuple[list[dict[str, Any]], list[dict[str, Any]], str, dict[str, Any]]:
        if not isinstance(body, dict) or body.get("stream") is not True:
            raise ReplayError("only stream:true Chat Completions requests are supported")
        if not isinstance(body.get("model"), str) or not body["model"]:
            raise ReplayError("request model is required")
        messages = body.get("messages")
        if not isinstance(messages, list) or not messages or any(not isinstance(m, dict) for m in messages):
            raise ReplayError("messages must be a non-empty object array")
        edit_name, read_schema, edit_schema = _advertised_tools(body, self.dialect)
        calls, results = _events(messages)
        return calls, results, edit_name, {"read": read_schema, edit_name: edit_schema}

    def _handle(self, body: dict[str, Any]) -> tuple[int, str]:
        calls, results, edit_name, schemas_by_name = self._request_events(body)
        messages = body["messages"]
        tools = body.get("tools")
        if self.advertised_tools is None:
            self.advertised_tools = json.loads(json.dumps(tools))
        elif tools != self.advertised_tools:
            raise ReplayError("advertised tool schemas changed within arm/session")
        if len(self.frames) >= 12:
            raise ReplayError("request/frame count limit exceeded")
        self.frames.append({"direction": "request", "body": body})
        users = [m.get("content") for m in messages if m.get("role") == "user"]
        if not users or users[0] != FIXTURE_PROMPT:
            raise ReplayError("only the exact fixture prompt and resume sentinel are accepted")
        if self.initial_messages is None:
            if len(users) != 1 or calls or results:
                raise ReplayError("first request must contain only the fixture prompt")
            self.initial_messages = list(messages)
            self._snapshot("initial", INITIAL)
            args = _args("read", None, None, self.dialect)
            self._validate_call_schema(args, schemas_by_name["read"])
            return 200, self._tool_sse(body["model"], "read", args, "read")
        if self.completed and self._is_sentinel_request(messages, calls, results):
            self._snapshot("resume", FINAL)
            self.resume_messages = list(messages)
            self.sentinel_seen = True
            reply = {"role": "assistant", "content": "Resume sentinel captured."}
            return 200, self._text_sse(body["model"], reply["content"])
        if self.completed:
            raise ReplayError("only one resume sentinel request is allowed after completion")
        if len(users) != 1 or users[0] != FIXTURE_PROMPT:
            raise ReplayError("unknown user prompt before workflow completion")
        if len(calls) != len(results):
            raise ReplayError("every tool call must have its matching role=tool result before replay")
        stage = len(results)
        if stage > 3:
            raise ReplayError("extra tool activity is forbidden")
        expected_names = [] if stage == 0 else ["read"] + [edit_name] * (stage - 1)
        if [call["tool"] for call in calls] != expected_names:
            raise ReplayError("unexpected calls, extra read, or changed chronological tool history")
        if stage == 0:
            if calls or results or self.expected_prefix is not None:
                raise ReplayError("initial request already has tool history")
            args = _args("read", None, None, self.dialect)
            self._snapshot("initial", INITIAL)
            return 200, self._tool_sse(body["model"], "read", args, "read")
        if self.expected_prefix is None or messages[:-1] != self.expected_prefix:
            raise ReplayError("request changed or reordered prior messages")
        latest = results[-1]
        if latest["id"] != calls[-1]["id"] or messages[-1].get("role") != "tool":
            raise ReplayError("latest tool result does not match latest tool_call_id")
        if stage == 1:
            self._snapshot("after_read", INITIAL)
            anchor = _tag_read(latest["raw"])
            args = _args(edit_name, anchor, "state=review", self.dialect)
            self._validate_call_schema(args, schemas_by_name[edit_name])
            return 200, self._tool_sse(body["model"], edit_name, args, "edit-1")
        if stage == 2:
            self._snapshot("after_first_edit", INTERMEDIATE)
            read_anchor = _tag_read(results[0]["raw"])
            fresh = _tag_edit(latest["raw"], self.dialect, "review")
            if fresh == read_anchor:
                raise ReplayError("first edit result must provide a distinct fresh line-2 anchor")
            args = _args(edit_name, fresh, "state=final", self.dialect)
            self._validate_call_schema(args, schemas_by_name[edit_name])
            return 200, self._tool_sse(body["model"], edit_name, args, "edit-2")
        if stage == 3:
            self._snapshot("after_second_edit", FINAL)
            original = _tag_read(results[0]["raw"])
            fresh = _tag_edit(results[1]["raw"], self.dialect, "review")
            _tag_edit(latest["raw"], self.dialect, "final")
            expected_args = [_args(edit_name, original, "state=review", self.dialect),
                             _args(edit_name, fresh, "state=final", self.dialect)]
            if [c["args"] for c in calls[1:]] != expected_args:
                raise ReplayError("call arguments do not match runtime anchors or exact one-replace schema")
            self.workflow_messages = list(messages)
            self.completed = True
            self.final_message = {"role": "assistant", "content": "Fixture edits complete."}
            return 200, self._text_sse(body["model"], self.final_message["content"])
        raise ReplayError("unsupported replay stage")

    def _validate_call_schema(self, args: dict[str, Any], schema: dict[str, Any]) -> None:
        if not _json_schema_accepts(args, schema):
            raise ReplayError("generated decision does not satisfy client-advertised schema")

    def _is_sentinel_request(self, messages: list[dict[str, Any]], calls: list[dict[str, Any]],
                             results: list[dict[str, Any]]) -> bool:
        if self.workflow_messages is None or self.final_message is None:
            return False
        expected = self.workflow_messages + [self.final_message, {"role": "user", "content": SENTINEL_PROMPT}]
        return messages == expected and len(calls) == 3 and len(results) == 3

    def _tool_sse(self, model: str, name: str, args: dict[str, Any], suffix: str) -> str:
        call_id = f"{self.session_id}-{suffix}"
        message = {"role": "assistant", "content": "", "tool_calls": [{"id": call_id, "type": "function",
            "function": {"name": name, "arguments": json.dumps(args, separators=(",", ":"))}}]}
        # Next provider request must preserve this exact assistant call and result pair.
        self.call_history.append(message)
        self.expected_prefix = self._last_request_messages + [message]
        argument_text = message["tool_calls"][0]["function"]["arguments"]
        chunks = [
            {"choices": [{"index": 0, "delta": {"role": "assistant"}, "finish_reason": None}]},
            {"choices": [{"index": 0, "delta": {"tool_calls": [{"index": 0, "id": call_id,
                "type": "function", "function": {"name": name, "arguments": argument_text[:len(argument_text)//2]}}]},
                "finish_reason": None}]},
            {"choices": [{"index": 0, "delta": {"tool_calls": [{"index": 0,
                "function": {"arguments": argument_text[len(argument_text)//2:]}}]}, "finish_reason": None}]},
            {"choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}]},
        ]
        stream = self._encode_sse(model, chunks)
        self.frames.append({"direction": "response", "sse": stream})
        return stream

    def _text_sse(self, model: str, text: str) -> str:
        chunks = [
            {"choices": [{"index": 0, "delta": {"role": "assistant"}, "finish_reason": None}]},
            {"choices": [{"index": 0, "delta": {"content": text}, "finish_reason": None}]},
            {"choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]},
        ]
        stream = self._encode_sse(model, chunks)
        self.frames.append({"direction": "response", "sse": stream})
        return stream

    def _encode_sse(self, model: str, chunks: list[dict[str, Any]]) -> str:
        output = []
        for chunk in chunks:
            chunk.update({"id": "chatcmpl-synthetic", "object": "chat.completion.chunk",
                          "created": 0, "model": model})
            output.append("data: " + json.dumps(chunk, separators=(",", ":")) + "\n\n")
        output.append("data: [DONE]\n\n")
        return "".join(output)

    @property
    def _last_request_messages(self) -> list[dict[str, Any]]:
        return self.frames[-1]["body"]["messages"]

    def capture(self) -> dict[str, Any]:
        if not self.sentinel_seen or self.workflow_messages is None or self.resume_messages is None:
            raise ReplayError("capture unavailable until workflow and resume sentinel complete")
        return {"schema": SCHEMA, "evidence": "synthetic_test_only", "dialect": self.dialect,
                "provider": PROVIDER,
                "workflow": {"messages": self.workflow_messages,
                             "snapshots_hex": [value.hex() for value in self.snapshot_bytes]},
                "resume": {"sentinel": SENTINEL_PROMPT, "messages": self.resume_messages,
                           "snapshot_hex": FINAL.hex()},
                "raw_request_frames": self.frames,
                "wire_status_note": "OpenAI Chat tool-result messages have no status; status is unknown."}


class PtyLifecycleError(RuntimeError):
    pass


class _PtyChild:
    """One bounded PTY child; kernel ECHO is disabled before launch."""
    def __init__(self, argv: Sequence[str], cwd: Path, env: Mapping[str, str], timeout: float, cap: int):
        if not argv or any(not isinstance(a, str) for a in argv) or not cwd.is_dir():
            raise PtyLifecycleError("require argv and an existing explicit cwd")
        if not all(isinstance(k, str) and isinstance(v, str) for k, v in env.items()):
            raise PtyLifecycleError("env must be an explicit string mapping")
        self.argv, self.cwd, self.env = list(argv), str(cwd.resolve()), dict(env)
        self.timeout, self.cap = timeout, cap
        self.output: deque[bytes] = deque()
        self.size = 0
        self.master = self.slave = -1
        self.proc: subprocess.Popen[bytes] | None = None
        self.pgid: int | None = None
        self.session_id: int | None = None

    def start(self) -> None:
        self.master, self.slave = pty.openpty()
        attrs = termios.tcgetattr(self.slave)
        attrs[3] &= ~(termios.ECHO | termios.ECHONL)
        termios.tcsetattr(self.slave, termios.TCSANOW, attrs)
        self.proc = subprocess.Popen(self.argv, cwd=self.cwd, env=self.env, stdin=self.slave,
            stdout=self.slave, stderr=self.slave, close_fds=True, start_new_session=True)
        # start_new_session creates a group/session whose ID is the child's PID.
        # Retain that owned group identity even if the child exits immediately.
        self.pgid = self.proc.pid
        self.session_id = self.proc.pid
        try:
            actual_pgid = os.getpgid(self.proc.pid)
            actual_session_id = os.getsid(self.proc.pid)
        except ProcessLookupError:
            pass
        else:
            if actual_pgid != self.pgid or actual_session_id != self.session_id:
                raise PtyLifecycleError("PTY child did not establish its own process group and session")
        os.close(self.slave)
        self.slave = -1

    def _append(self, data: bytes) -> None:
        self.output.append(data)
        self.size += len(data)
        while self.size > self.cap and self.output:
            self.size -= len(self.output.popleft())

    def _read_until(self, needle: bytes, deadline: float) -> bytes:
        while time.monotonic() < deadline:
            if self.proc is not None and self.proc.poll() is not None:
                raise PtyLifecycleError(f"child exited early ({self.proc.returncode})")
            ready, _, _ = select.select([self.master], [], [], min(.05, max(0, deadline-time.monotonic())))
            if ready:
                try:
                    data = os.read(self.master, 4096)
                except OSError as e:
                    raise PtyLifecycleError("PTY closed while waiting") from e
                if data:
                    self._append(data)
                current = b"".join(self.output)
                if needle in current:
                    return current
        raise PtyLifecycleError(f"timed out waiting for editor response {needle!r}")

    def probe_and_clear(self, prompt: bytes, token: bytes) -> None:
        if not prompt or not token or b"\n" in token or b"\r" in token:
            raise PtyLifecycleError("prompt and non-submitting probe token are required")
        self._read_until(prompt, time.monotonic()+self.timeout)
        before = b"".join(self.output)
        os.write(self.master, token)
        ack = b"EDITOR_ACK:" + token + b"\n"
        after = self._read_until(ack, time.monotonic()+self.timeout)
        delta = after[len(before):]
        if token in delta.replace(ack, b""):
            raise PtyLifecycleError("probe was echoed outside editor acknowledgement")
        os.write(self.master, b"\x7f" * len(token))
        cleared = self._read_until(b"EDITOR_CLEAR:empty\n", time.monotonic()+self.timeout)
        if b"UNEXPECTED_SUBMIT" in cleared:
            raise PtyLifecycleError("probe cleanup submitted a prompt")

    def quit_cleanly(self) -> None:
        if self.proc is None:
            raise PtyLifecycleError("child is not running")
        os.write(self.master, b"\x03")
        try:
            code = self.proc.wait(timeout=self.timeout)
        except subprocess.TimeoutExpired as e:
            raise PtyLifecycleError("child did not quit cleanly") from e
        if code != 0:
            raise PtyLifecycleError(f"child exited with status {code}")

    def _owned_group_exists(self) -> bool:
        if self.pgid is None:
            return False
        try:
            os.killpg(self.pgid, 0)
        except ProcessLookupError:
            return False
        except PermissionError as error:
            raise PtyLifecycleError("cannot observe owned PTY process group") from error
        return True

    def _signal_owned_group(self, signal_number: int) -> None:
        if self.pgid is None:
            return
        try:
            os.killpg(self.pgid, signal_number)
        except ProcessLookupError:
            return

    def _wait_for_owned_group_exit(self, timeout: float) -> bool:
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            if not self._owned_group_exists():
                return True
            time.sleep(0.02)
        return not self._owned_group_exists()

    def close(self) -> None:
        try:
            if self.proc is not None and self.pgid is not None and self.session_id == self.pgid:
                # start_new_session makes this process group ours; signal it even
                # when Popen.poll()/wait() already observed the root exit.
                if self._owned_group_exists():
                    self._signal_owned_group(signal.SIGTERM)
                    if self.proc.poll() is None:
                        try:
                            self.proc.wait(timeout=0.5)
                        except subprocess.TimeoutExpired:
                            pass
                    if not self._wait_for_owned_group_exit(0.5):
                        self._signal_owned_group(signal.SIGKILL)
                        if self.proc.poll() is None:
                            try:
                                self.proc.wait(timeout=1.0)
                            except subprocess.TimeoutExpired:
                                pass
                        self._wait_for_owned_group_exit(1.0)
                # Reap the direct root even when the process group was already
                # absent; a completed root wait plus observed-empty group is
                # required before forgetting the group ID for idempotent close.
                try:
                    self.proc.wait(timeout=1.0)
                except subprocess.TimeoutExpired as error:
                    raise PtyLifecycleError("PTY root did not exit during bounded cleanup") from error
                if self._owned_group_exists():
                    raise PtyLifecycleError(
                        "owned PTY process group remained observable after SIGKILL; descendants may be unobservable")
                self.pgid = None
                self.session_id = None
        finally:
            for fd in (self.master, self.slave):
                if fd >= 0:
                    try:
                        os.close(fd)
                    except OSError:
                        pass
            self.master = self.slave = -1


def exercise_synthetic_pty_lifecycle(argv: Sequence[str], *, cwd: Path, env: Mapping[str, str],
        prompt: bytes = b"EDITOR_PROMPT>", timeout: float = 3.0, diagnostic_bytes: int = 8192) -> list[str]:
    """Two caller-configured synthetic child sessions; no inherited env or Pi profile."""
    if timeout <= 0 or diagnostic_bytes < 128:
        raise PtyLifecycleError("invalid timeout/diagnostic bound")
    tokens = [b"probe-" + os.urandom(8).hex().encode(), b"probe-" + os.urandom(8).hex().encode()]
    if tokens[0] == tokens[1]:
        raise PtyLifecycleError("readiness probes must be distinct")
    reports = []
    for index, token in enumerate(tokens, 1):
        child = _PtyChild(argv, cwd, env, timeout, diagnostic_bytes)
        try:
            child.start()
            child.probe_and_clear(prompt, token)
            child.quit_cleanly()
            reports.append(f"process-{index}: prompt + editor ACK + clear + clean exit")
        except Exception as e:
            tail = b"".join(child.output)[-diagnostic_bytes:].decode("utf-8", "replace")
            raise PtyLifecycleError(f"process-{index} failed: {e}; bounded PTY tail={tail!r}") from e
        finally:
            child.close()
    return reports


def _fake_editor_source() -> str:
    return ("import os,tty\n"
        "tty.setraw(0)\n"
        "os.write(1,b'EDITOR_PROMPT>')\n"
        "buf=bytearray()\n"
        "while True:\n"
        " c=os.read(0,1)\n"
        " if c==b'\\x03': break\n"
        " if c==b'\\x7f':\n"
        "  if buf: buf.pop()\n"
        "  if not buf: os.write(1,b'EDITOR_CLEAR:empty\\n')\n"
        " elif c in (b'\\r',b'\\n'): os.write(1,b'UNEXPECTED_SUBMIT\\n'); buf.clear()\n"
        " else:\n"
        "  buf.extend(c)\n"
        "  os.write(1,b'EDITOR_ACK:'+bytes(buf)+b'\\n')\n")


def _test_pty_lifecycle() -> None:
    import sys
    import tempfile
    with tempfile.TemporaryDirectory(prefix="paired-replay-pty-") as root:
        reports = exercise_synthetic_pty_lifecycle([sys.executable, "-c", _fake_editor_source()],
            cwd=Path(root), env={"PATH": os.defpath, "PYTHONIOENCODING": "utf-8"})
    assert len(reports) == 2 and "process-2" in reports[1]
    print("PASS synthetic PTY: ECHO off, editor ACK, clear without submit, clean quit/reopen")
def _test_timeout_cleanup() -> None:
    import sys
    import tempfile
    with tempfile.TemporaryDirectory(prefix="paired-replay-timeout-") as root:
        pid_file = Path(root) / "pid"
        source = "import os,sys,time; open(sys.argv[1],'w').write(str(os.getpid())); os.write(1,b'EDITOR_PROMPT>'); time.sleep(30)"
        try:
            exercise_synthetic_pty_lifecycle([sys.executable, "-c", source, str(pid_file)],
                cwd=Path(root), env={"PATH": os.defpath}, timeout=.25)
        except PtyLifecycleError:
            pass
        else:
            raise AssertionError("banner without editor ACK passed readiness")
        pid = int(pid_file.read_text())
        try:
            os.kill(pid, 0)
        except ProcessLookupError:
            pass
        else:
            raise AssertionError("timed-out synthetic child was left running")
    print("PASS PTY negative control: banner alone rejected and timed-out child reaped")


def _wait_for_test_file(path: Path, timeout: float = 2.0) -> str:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if path.is_file():
            return path.read_text().strip()
        time.sleep(0.01)
    raise AssertionError(f"synthetic child did not create lifecycle marker: {path.name}")


def _assert_test_process_owned(child: _PtyChild, pid: int) -> None:
    if child.pgid is None or child.session_id != child.pgid:
        raise AssertionError("test child lacks an owned PTY group identity")
    if os.getpgid(pid) != child.pgid or os.getsid(pid) != child.session_id:
        raise AssertionError("synthetic helper escaped its root-owned process group/session")


def _test_owned_group_cleanup() -> None:
    import sys
    import tempfile

    helper_source = ("import os,sys,time; "
        "open(sys.argv[1],'w').write(str(os.getpid())); time.sleep(30)")
    with tempfile.TemporaryDirectory(prefix="paired-replay-group-exit-") as root:
        root_path = Path(root)
        pid_file = root_path / "helper.pid"
        root_source = ("import os,subprocess,sys,time; "
            "subprocess.Popen([sys.executable,'-c',sys.argv[2],sys.argv[1]]); "
            "deadline=time.monotonic()+2; "
            "exec('while not os.path.exists(sys.argv[1]) and time.monotonic()<deadline: time.sleep(.01)'); "
            "os._exit(0)")
        child = _PtyChild([sys.executable, "-c", root_source, str(pid_file), helper_source],
            root_path, {"PATH": os.defpath}, 2.0, 1024)
        try:
            child.start()
            helper_pid = int(_wait_for_test_file(pid_file))
            _assert_test_process_owned(child, helper_pid)
            if child.proc is None or child.proc.wait(timeout=2.0) != 0:
                raise AssertionError("synthetic root did not exit before cleanup")
            signal_attempts: list[int] = []
            signal_owned_group = child._signal_owned_group
            def record_group_signal(signal_number: int) -> None:
                signal_attempts.append(signal_number)
                signal_owned_group(signal_number)
            child._signal_owned_group = record_group_signal
            child.close()
            if child.pgid is not None or child.session_id is not None:
                raise AssertionError("completed cleanup did not clear owned group identity")
            first_close_signals = len(signal_attempts)
            if first_close_signals == 0:
                raise AssertionError("first close did not signal the live owned helper group")
            child.close()
            if len(signal_attempts) != first_close_signals:
                raise AssertionError("repeated close attempted to signal a cleared group ID")
            if child._owned_group_exists():
                raise AssertionError("helper survived cleanup after its root exited")
            print(
                f"PASS owned-group cleanup: exited root/helper {helper_pid} removed; "
                "close-twice made no second signal")
        finally:
            child.close()

    with tempfile.TemporaryDirectory(prefix="paired-replay-group-term-") as root:
        root_path = Path(root)
        pid_file = root_path / "helper.pid"
        stubborn_helper = ("import os,signal,sys,time; signal.signal(signal.SIGTERM,signal.SIG_IGN); "
            "open(sys.argv[1],'w').write(str(os.getpid())); time.sleep(30)")
        root_source = ("import os,signal,subprocess,sys,time; "
            "signal.signal(signal.SIGTERM,lambda *_: os._exit(0)); "
            "subprocess.Popen([sys.executable,'-c',sys.argv[2],sys.argv[1]]); "
            "deadline=time.monotonic()+2; "
            "exec('while not os.path.exists(sys.argv[1]) and time.monotonic()<deadline: time.sleep(.01)'); "
            "time.sleep(30)")
        child = _PtyChild([sys.executable, "-c", root_source, str(pid_file), stubborn_helper],
            root_path, {"PATH": os.defpath}, 2.0, 1024)
        try:
            child.start()
            helper_pid = int(_wait_for_test_file(pid_file))
            _assert_test_process_owned(child, helper_pid)
            if child.proc is None:
                raise AssertionError("synthetic root was not started")
            os.kill(child.proc.pid, signal.SIGTERM)
            if child.proc.wait(timeout=2.0) != 0 or not child._owned_group_exists():
                raise AssertionError("TERM control did not leave the helper in the owned group")
            child.close()
            if child._owned_group_exists():
                raise AssertionError("TERM-ignoring helper survived owned-group escalation")
            print(f"PASS owned-group cleanup: root exited on TERM; helper {helper_pid} removed by escalation")
        finally:
            child.close()

    with tempfile.TemporaryDirectory(prefix="paired-replay-group-normal-") as root:
        root_path = Path(root)
        done_file = root_path / "helper.done"
        helper_source = ("import sys,time; time.sleep(.05); "
            "open(sys.argv[1],'w').write('done')")
        root_source = ("import subprocess,sys; "
            "child=subprocess.Popen([sys.executable,'-c',sys.argv[2],sys.argv[1]]); "
            "raise SystemExit(child.wait())")
        child = _PtyChild([sys.executable, "-c", root_source, str(done_file), helper_source],
            root_path, {"PATH": os.defpath}, 2.0, 1024)
        try:
            child.start()
            if child.proc is None or child.proc.wait(timeout=2.0) != 0:
                raise AssertionError("normal synthetic root/helper did not exit")
            if _wait_for_test_file(done_file) != "done":
                raise AssertionError("normal helper completion marker was not observed")
            child.close()
            if child._owned_group_exists():
                raise AssertionError("normal root/helper group remained live")
            print("PASS owned-group cleanup: normally exiting root/helper group observed empty")
        finally:
            child.close()


class _SyntheticWorkspace:
    def __init__(self, dialect: str):
        self.dialect = dialect
        self.data = INITIAL
        self.anchor = "2#VR"

    def snapshot(self, boundary: str) -> bytes:
        return self.data

    def execute(self, name: str, args: dict[str, Any]) -> str:
        if name == "read":
            if args != _args("read", None, None, self.dialect):
                raise ReplayError("synthetic client received unexpected read arguments")
            if self.dialect == "rust":
                return "1#ZP:header\n2#VR:state=draft\n3#WS:footer"
            return "1#ZP:header\n2#VR:state=draft\n3#WS:footer"
        edits = args.get("edits")
        if args.get("path") != TARGET or not isinstance(edits, list) or len(edits) != 1:
            raise ReplayError("synthetic executor requires exactly one fixture edit")
        edit = edits[0]
        if edit.get("op") != "replace" or edit.get("pos") != self.anchor:
            raise ReplayError("synthetic executor rejected stale/malformed anchor")
        lines = edit.get("lines")
        if not isinstance(lines, list) or len(lines) != 1:
            raise ReplayError("synthetic executor requires one replacement line")
        replacement = lines[0]
        if self.data == INITIAL and replacement == "state=review":
            self.data, self.anchor = INTERMEDIATE, "2#MQ"
            if self.dialect == "rust":
                return f"Successfully applied hashline edits.\n{RUST_HEADING}\n1#ZP\n2#MQ\n3#WS"
            return "Successfully applied edit.\n--- Anchors 1-3 ---\n1#ZP:header\n2#MQ:state=review\n3#WS:footer"
        if self.data == INTERMEDIATE and replacement == "state=final" and self.anchor == "2#MQ":
            self.data, self.anchor = FINAL, "2#BY"
            if self.dialect == "rust":
                return f"Successfully applied hashline edits.\n{RUST_HEADING}\n1#ZP\n2#BY\n3#WS"
            return "Successfully applied edit.\n--- Anchors 1-3 ---\n1#ZP:header\n2#BY:state=final\n3#WS:footer"
        raise ReplayError("synthetic executor rejected out-of-order edit")


def _http_chat(endpoint: OpenAIReplayEndpoint, body: dict[str, Any]) -> tuple[int, dict[str, Any] | str, str]:
    conn = http.client.HTTPConnection("127.0.0.1", endpoint.http.server_port, timeout=3)
    encoded = json.dumps(body, separators=(",", ":")).encode()
    conn.request("POST", "/v1/chat/completions", encoded,
        {"Content-Type": "application/json", "Accept": "text/event-stream"})
    response = conn.getresponse()
    raw = response.read(REQUEST_LIMIT + 1)
    status = response.status
    content_type = response.getheader("Content-Type", "")
    conn.close()
    if len(raw) > REQUEST_LIMIT:
        raise ReplayError("synthetic HTTP response exceeded bound")
    if status != 200:
        return status, raw.decode("utf-8", "replace")[:DIAGNOSTIC_LIMIT], content_type
    if not content_type.startswith("text/event-stream"):
        raise ReplayError("success response was not SSE")
    chunks = []
    saw_done = False
    for frame in raw.decode("utf-8").split("\n\n"):
        if not frame:
            continue
        data_lines = [line[6:] for line in frame.splitlines() if line.startswith("data: ")]
        if len(data_lines) != 1:
            raise ReplayError("malformed OpenAI SSE data frame")
        if data_lines[0] == "[DONE]":
            saw_done = True
            continue
        chunks.append(json.loads(data_lines[0]))
    if not saw_done:
        raise ReplayError("OpenAI SSE stream ended without [DONE]")
    message: dict[str, Any] = {"role": "assistant", "content": ""}
    calls: dict[int, dict[str, Any]] = {}
    finish = None
    for chunk in chunks:
        choices = chunk.get("choices")
        if not isinstance(choices, list) or len(choices) != 1:
            raise ReplayError("SSE choice shape must be one choice")
        choice = choices[0]
        delta = choice.get("delta", {})
        if delta.get("role"):
            message["role"] = delta["role"]
        if isinstance(delta.get("content"), str):
            message["content"] += delta["content"]
        for item in delta.get("tool_calls", []):
            index = item["index"]
            current = calls.setdefault(index, {"id": "", "type": "function", "function": {"name": "", "arguments": ""}})
            if item.get("id"):
                current["id"] += item["id"]
            if item.get("type"):
                current["type"] = item["type"]
            fn = item.get("function", {})
            current["function"]["name"] += fn.get("name", "")
            current["function"]["arguments"] += fn.get("arguments", "")
        if choice.get("finish_reason") is not None:
            finish = choice["finish_reason"]
    if calls:
        if set(calls) != {0} or finish != "tool_calls":
            raise ReplayError("tool SSE must finish one indexed tool_calls delta")
        message["tool_calls"] = [calls[0]]
    elif finish != "stop":
        raise ReplayError("text SSE must finish with stop")
    return status, message, content_type


def _synthetic_http_arm(dialect: str) -> dict[str, Any]:
    workspace = _SyntheticWorkspace(dialect)
    endpoint = OpenAIReplayEndpoint(arm=dialect, dialect=dialect,
        session_id=f"synthetic-{dialect}", snapshot_callback=workspace.snapshot)
    messages = [{"role": "system", "content": "synthetic test"}, {"role": "user", "content": FIXTURE_PROMPT}]
    with endpoint:
        for _ in range(4):
            body = {"model": "synthetic-daily-workflow", "messages": messages, "tools": schemas(dialect),
                    "tool_choice": "auto", "parallel_tool_calls": False, "stream": True}
            status, response, _ = _http_chat(endpoint, body)
            assert status == 200 and isinstance(response, dict)
            messages.append(response)
            if "tool_calls" not in response:
                break
            call = response["tool_calls"][0]
            args = json.loads(call["function"]["arguments"])
            result = workspace.execute(call["function"]["name"], args)
            messages.append(_result(call["id"], result))
        assert workspace.data == FINAL
        messages.append({"role": "user", "content": SENTINEL_PROMPT})
        body = {"model": "synthetic-daily-workflow", "messages": messages, "tools": schemas(dialect),
                "tool_choice": "auto", "parallel_tool_calls": False, "stream": True}
        status, response, _ = _http_chat(endpoint, body)
        assert status == 200 and isinstance(response, dict) and "sentinel" in response.get("content", ""), (status, response, endpoint.failure)
        capture = endpoint.capture()
    assert len(capture["raw_request_frames"]) == 10
    return capture


def _test_broken_http_sequence() -> None:
    workspace = _SyntheticWorkspace("rust")
    endpoint = OpenAIReplayEndpoint(arm="bad", dialect="rust", session_id="bad-session",
        snapshot_callback=workspace.snapshot)
    messages = [{"role": "system", "content": "synthetic"}, {"role": "user", "content": FIXTURE_PROMPT}]
    with endpoint:
        body = {"model": "synthetic", "messages": messages, "tools": schemas("rust"), "stream": True}
        status, response, _ = _http_chat(endpoint, body)
        assert status == 200 and isinstance(response, dict)
        call = response["tool_calls"][0]
        messages.extend([response, _result("wrong-tool-call-id", "1#ZP:header\n2#VR:state=draft\n3#WS:footer")])
        body["messages"] = messages
        status, detail, _ = _http_chat(endpoint, body)
        assert status == 400 and "result" in str(detail), (status, detail, endpoint.failure)
    print("PASS HTTP negative control: unmatched role=tool id rejected")


def _test_policy_port() -> None:
    import errno

    def endpoint(port: int | None = None) -> OpenAIReplayEndpoint:
        return OpenAIReplayEndpoint(arm="port", dialect="rust", session_id="port",
                                    snapshot_callback=_SyntheticWorkspace("rust").snapshot, port=port)

    for invalid in (0, -1, 65536, True, "61249"):
        try:
            unexpected = endpoint(invalid)
        except ReplayError:
            continue
        unexpected.close()
        raise AssertionError("invalid explicit port was accepted")

    # Exercise a disposable port, not the native policy listener.
    reserved = endpoint()
    port = reserved.http.server_port
    try:
        try:
            unexpected = endpoint(port)
        except OSError as exc:
            assert exc.errno == errno.EADDRINUSE, exc
        else:
            unexpected.close()
            raise AssertionError("occupied loopback port did not fail closed")
    finally:
        reserved.close()
    with endpoint(port) as bound:
        assert bound.http.server_address == ("127.0.0.1", port)
        assert bound.url == f"http://127.0.0.1:{port}/v1/chat/completions"
        status, _, _ = _http_chat(bound, {"model": "synthetic", "stream": True,
            "tools": schemas("rust"), "messages": [{"role": "user", "content": FIXTURE_PROMPT}]})
        assert status == 200, bound.failure
    print("PASS explicit numeric loopback port: exact bind, conflict refused, SSE response")


def _test_openai_http_endpoint() -> None:
    _test_policy_port()
    for dialect in ("rust", "typescript"):
        capture = _synthetic_http_arm(dialect)
        assert capture["evidence"] == "synthetic_test_only"
        assert capture["workflow"]["snapshots_hex"] == [INITIAL.hex(), INTERMEDIATE.hex(), FINAL.hex()]
        assert capture["resume"]["snapshot_hex"] == FINAL.hex()
        print(f"PASS loopback OpenAI SSE {dialect}: read/edit/edit, observed bytes, resume sentinel")
    _test_broken_http_sequence()

def _test_validator_interop(validator_path: Path) -> None:
    """Validate producer captures structurally, then prove captured mode refuses them."""
    import tempfile

    path = validator_path.expanduser().resolve(strict=True)
    if not path.is_file():
        raise ReplayError("interop validator path must name a regular file")
    spec = importlib.util.spec_from_file_location("paired_replay_preflight", path)
    if spec is None or spec.loader is None:
        raise ReplayError("could not load explicit interop validator path")
    validator = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = validator
    spec.loader.exec_module(validator)

    with tempfile.TemporaryDirectory(prefix="paired-replay-interop-") as root:
        for dialect in ("rust", "typescript"):
            capture = _synthetic_http_arm(dialect)
            if capture.get("schema") != SCHEMA or capture.get("evidence") != "synthetic_test_only":
                raise ReplayError(f"{dialect} producer did not return an exact synthetic v1 capture")
            result = validator.validate_capture(capture, allow_synthetic=True)
            expected = ["openai_chat_completions_wire_has_no_status"] * 3
            if result.get("workflow_status_provenance") != expected:
                raise ReplayError(f"{dialect} structural validation changed wire-status provenance")

            trace = Path(root) / f"{dialect}.capture.json"
            trace.write_text(json.dumps(capture, separators=(",", ":")), encoding="utf-8")
            rejected = subprocess.run(
                [sys.executable, "-B", str(path), "--trace", str(trace)],
                check=False, capture_output=True, text=True, timeout=10,
                env={"PATH": os.defpath, "PYTHONDONTWRITEBYTECODE": "1"},
            )
            diagnostic = rejected.stdout + rejected.stderr
            if rejected.returncode != 1 or "synthetic fixture data is not accepted as captured evidence" not in diagnostic:
                raise ReplayError(f"{dialect} normal validator did not reject synthetic evidence: {diagnostic[-DIAGNOSTIC_LIMIT:]}")
            print(f"PASS validator interop {dialect}: observed synthetic v1 structurally valid; captured mode rejected")


def self_test() -> None:
    _test_pty_lifecycle()
    _test_timeout_cleanup()
    _test_owned_group_cleanup()
    _test_openai_http_endpoint()
    print("PASS synthetic replay only; no external provider or real client")


def main() -> int:
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--self-test", action="store_true")
    p.add_argument("--interop-validator", type=Path,
                   help="opt-in explicit path to paired_replay_preflight.py for synthetic producer interoperability")
    a = p.parse_args()
    if not a.self_test:
        p.error("only --self-test is supported; live-client execution is intentionally disabled")
    if a.interop_validator is not None and not a.interop_validator.is_file():
        p.error("--interop-validator must name an existing validator file")
    try:
        self_test()
        if a.interop_validator is not None:
            _test_validator_interop(a.interop_validator)
    except (ReplayError, AssertionError, TypeError, ValueError, KeyError) as e:
        print(f"FAIL: {e}")
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
