#!/usr/bin/env python3
"""Validate raw, versioned paired-replay captures; this is not a runner.

Capture schema: pi.daily-workflow-replay.capture.v1. Required top-level fields:
`schema`, `evidence` (`captured` in CLI use), `dialect` (`rust` or
`typescript`), `provider` (`openai-chat-completions`), `workflow.messages`
(the untouched provider request `messages` array after the two edits), and
`workflow.snapshots_hex` (initial/intermediate/final bytes observed immediately
around writes); `resume.sentinel`, `resume.messages` (the untouched provider
request messages containing that sentinel and resumed history), and
`resume.snapshot_hex` (the resumed workspace bytes). This preserves provider
messages rather than pretending they are a private session transcript.

The validator derives calls from assistant `tool_calls` and results from
subsequent `{role: "tool", tool_call_id, content}` messages. For Chat
Completions those result messages carry no status; status is recorded as
unknown with explicit no-status provenance, never fabricated as success.
Exact expected tool output/anchors, matching IDs/order, and observed bytes are
the independent correctness evidence. If an explicit wire status exists, it
must be well-formed and non-error. Unsupported provider message formats fail.
"""
from __future__ import annotations

import argparse
import json
import math
import re
import sys
from dataclasses import dataclass
from pathlib import Path
from typing import Any, BinaryIO, Callable
from io import BytesIO

SCHEMA = "pi.daily-workflow-replay.capture.v1"
PROVIDER = "openai-chat-completions"
INITIAL = b"header\nstate=draft\nfooter\n"
INTERMEDIATE = b"header\nstate=review\nfooter\n"
FINAL = b"header\nstate=final\nfooter\n"
TARGET = "fixture.txt"
HASH_ALPHABET = "ZPMQVRWSNKTXJBYH"
_TAG_WITH_TEXT = re.compile(rf"^\s*(\d+)#([{HASH_ALPHABET}]{{2,4}}):(.*)$")
_TAG_ONLY = re.compile(rf"^\s*(\d+)#([{HASH_ALPHABET}]{{2,4}})\s*$")
_TS_ANCHORS = re.compile(r"^--- Anchors (\d+)-(\d+) ---$")
_RUST_ANCHORS = "Anchors (post-edit; use these fresh tags):"
MAX_CAPTURE_BYTES = 4 * 1024 * 1024


class PreflightError(ValueError):
    """Captured replay evidence is incomplete or inconsistent."""


def _decode_json(text: str, label: str) -> Any:
    """Do not let last-key-wins parsing hide a failed result or stale anchor."""
    def unique_object(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
        obj = {}
        for key, value in pairs:
            if key in obj:
                raise PreflightError(f"{label} contains a duplicate JSON key")
            obj[key] = value
        return obj

    def finite_number(token: str) -> float:
        value = float(token)
        if not math.isfinite(value):
            raise PreflightError(f"{label} contains a non-finite number")
        return value

    try:
        return json.loads(text, object_pairs_hook=unique_object,
                          parse_float=finite_number, parse_constant=finite_number)
    except PreflightError:
        raise
    except (ValueError, RecursionError) as error:
        raise PreflightError(f"{label} is invalid or too deeply nested") from error


def _load_capture(stream: BinaryIO) -> Any:
    """Read an untrusted capture with a strict byte limit before decoding."""
    raw_capture = stream.read(MAX_CAPTURE_BYTES + 1)
    if len(raw_capture) > MAX_CAPTURE_BYTES:
        raise PreflightError(f"capture exceeds {MAX_CAPTURE_BYTES}-byte input cap")
    try:
        text = raw_capture.decode("utf-8")
    except UnicodeDecodeError as error:
        raise PreflightError("capture is not valid UTF-8") from error
    return _decode_json(text, "capture")


@dataclass(frozen=True)
class WireEvent:
    kind: str
    call_id: str
    tool: str
    payload: Any
    raw: str
    status: str | None
    status_provenance: str

    def semantic_key(self) -> tuple[Any, ...]:
        return (self.kind, self.call_id, self.tool, self.payload, self.raw,
                self.status, self.status_provenance)


def _wire_status(message: dict[str, Any]) -> tuple[str | None, str]:
    """Read only actual wire status; absent OpenAI tool status remains unknown."""
    fields = [key for key in ("isError", "is_error", "status") if key in message]
    if len(fields) > 1:
        raise PreflightError("tool message has conflicting status fields")
    if not fields:
        return None, "openai_chat_completions_wire_has_no_status"
    key = fields[0]
    value = message[key]
    if key in ("isError", "is_error"):
        if type(value) is not bool:
            raise PreflightError(f"wire {key} status must be boolean")
        return ("error" if value else "success"), f"wire_field:{key}"
    if value not in ("success", "error"):
        raise PreflightError("wire status must be 'success' or 'error'")
    return value, "wire_field:status"


def _decode_messages(messages: Any) -> list[WireEvent]:
    """Derive chronological calls/results directly from raw Chat Completions messages."""
    if not isinstance(messages, list):
        raise PreflightError("raw provider messages must be an array")
    events: list[WireEvent] = []
    pending: WireEvent | None = None
    seen_ids: set[str] = set()
    for index, message in enumerate(messages):
        if not isinstance(message, dict) or not isinstance(message.get("role"), str):
            raise PreflightError(f"provider message {index} is malformed")
        role = message["role"]
        if role == "assistant" and "tool_calls" in message:
            if pending is not None:
                raise PreflightError("assistant issued another call before prior tool result")
            calls = message["tool_calls"]
            if not isinstance(calls, list) or len(calls) != 1 or not isinstance(calls[0], dict):
                raise PreflightError("replay requires one assistant tool call per turn")
            call = calls[0]
            if call.get("type") != "function":
                raise PreflightError("assistant tool call type must be 'function'")
            call_id = call.get("id")
            function = call.get("function")
            if not isinstance(call_id, str) or not call_id or call_id in seen_ids:
                raise PreflightError("assistant tool call ID is missing or reused")
            if not isinstance(function, dict) or not isinstance(function.get("name"), str):
                raise PreflightError("assistant function call is malformed")
            arguments_raw = function.get("arguments")
            if not isinstance(arguments_raw, str):
                raise PreflightError("assistant tool arguments must preserve the raw JSON string")
            arguments = _decode_json(arguments_raw, "assistant tool arguments")
            if not isinstance(arguments, dict):
                raise PreflightError("assistant tool arguments must decode to an object")
            seen_ids.add(call_id)
            pending = WireEvent("call", call_id, function["name"],
                                {"arguments": arguments, "arguments_raw": arguments_raw},
                                "", None, "assistant_tool_call_in_raw_request")
            continue
        if role == "tool":
            if pending is None:
                raise PreflightError("tool result has no immediately preceding assistant call")
            call_id = message.get("tool_call_id")
            if call_id != pending.call_id:
                raise PreflightError("wire tool_call_id does not match preceding assistant call")
            content = message.get("content")
            if not isinstance(content, str):
                raise PreflightError("Chat Completions tool result content must be raw text")
            status, provenance = _wire_status(message)
            if status == "error":
                raise PreflightError(f"wire tool result {call_id} reports failure")
            events.extend((pending, WireEvent("result", call_id, pending.tool, None,
                                              content, status, provenance)))
            pending = None
            continue
        if pending is not None:
            raise PreflightError("non-tool provider message interrupted a pending call/result pair")
        if events or seen_ids:
            raise PreflightError("only consecutive assistant-call/tool-result pairs may follow the request preamble")
        if role not in ("system", "developer", "user"):
            raise PreflightError(f"unsupported provider message role in request preamble: {role!r}")
    if pending is not None:
        raise PreflightError(f"missing wire result for tool call {pending.call_id}")
    if len(events) != 6:
        raise PreflightError(f"expected three actual call/result pairs, found {len(events) // 2}")
    return events


def _line2_read_anchor(raw: str) -> str:
    tags = []
    for line in raw.splitlines():
        match = _TAG_WITH_TEXT.fullmatch(line)
        if match and int(match.group(1)) == 2 and match.group(3) == "state=draft":
            tags.append(f"2#{match.group(2)}")
    if len(tags) != 1:
        raise PreflightError(f"expected one line-2 draft tag in actual read output, found {len(tags)}")
    return tags[0]


def _line2_post_edit_anchor(raw: str, state: str, dialect: str) -> str:
    """Parse dialect-specific fresh tags, never tags in unrelated prose."""
    tags: list[str] = []
    if dialect == "rust":
        lines = raw.splitlines()
        try:
            heading = lines.index(_RUST_ANCHORS)
        except ValueError as error:
            raise PreflightError("Rust edit result lacks its post-edit fresh-tags heading") from error
        for line in lines[heading + 1:]:
            match = _TAG_ONLY.fullmatch(line)
            if match and int(match.group(1)) == 2:
                tags.append(f"2#{match.group(2)}")
    else:
        in_relevant_block = False
        for line in raw.splitlines():
            heading = _TS_ANCHORS.fullmatch(line)
            if heading:
                start, end = map(int, heading.groups())
                in_relevant_block = start <= 2 <= end
                continue
            if in_relevant_block:
                match = _TAG_WITH_TEXT.fullmatch(line)
                if match and int(match.group(1)) == 2 and match.group(3) == state:
                    tags.append(f"2#{match.group(2)}")
    if len(tags) != 1:
        raise PreflightError(f"expected one line-2 {state!r} fresh tag in {dialect} edit output, found {len(tags)}")
    return tags[0]


def _validate_read(call: WireEvent, dialect: str) -> None:
    args = call.payload["arguments"]
    expected = {"path": TARGET, "hashline": True} if dialect == "rust" else {"path": TARGET}
    if args != expected or (dialect == "rust" and args.get("hashline") is not True):
        raise PreflightError(f"read tool arguments must be exactly {expected!r}; got {args!r}")


def _validate_edit(call: WireEvent, anchor: str, replacement: str, tool: str) -> None:
    args = call.payload["arguments"]
    expected = {"path": TARGET, "edits": [{"op": "replace", "pos": anchor, "lines": [replacement]}]}
    if args != expected:
        raise PreflightError(f"{tool} raw arguments must be exactly {expected!r}; got {args!r}")


def _require_bytes(values: Any, expected: list[bytes], label: str) -> None:
    if not isinstance(values, list) or any(not isinstance(item, str) for item in values):
        raise PreflightError(f"{label} snapshots_hex must be an array of hex strings")
    try:
        actual = [bytes.fromhex(item) for item in values]
    except ValueError as error:
        raise PreflightError(f"{label} snapshot is not valid hex: {error}") from error
    if actual != expected:
        raise PreflightError(f"{label} bytes do not match exact fixture states")


def _check_workflow(messages: Any, dialect: str) -> tuple[list[WireEvent], list[str]]:
    if dialect not in ("rust", "typescript"):
        raise PreflightError("dialect must be rust or typescript")
    events = _decode_messages(messages)
    calls = [events[index] for index in (0, 2, 4)]
    results = [events[index] for index in (1, 3, 5)]
    edit_tool = "hashline_edit" if dialect == "rust" else "edit"
    if [call.tool for call in calls] != ["read", edit_tool, edit_tool]:
        raise PreflightError(f"expected exactly read, {edit_tool}, {edit_tool}; extra/missing calls are invalid")
    _validate_read(calls[0], dialect)
    original = _line2_read_anchor(results[0].raw)
    _validate_edit(calls[1], original, "state=review", edit_tool)
    fresh = _line2_post_edit_anchor(results[1].raw, "state=review", dialect)
    if fresh == original:
        raise PreflightError("first edit result reused its original anchor")
    _validate_edit(calls[2], fresh, "state=final", edit_tool)
    final_anchor = _line2_post_edit_anchor(results[2].raw, "state=final", dialect)
    if final_anchor == fresh:
        raise PreflightError("second edit result reused its pre-edit anchor")
    # Unknown wire status is deliberately retained. Expected tool output and
    # observed bytes below establish success for this fixture, not a status bit.
    return events, [original, fresh, final_anchor]


def _user_text(message: dict[str, Any]) -> str:
    content = message.get("content")
    if isinstance(content, str):
        return content
    if isinstance(content, list):
        return "\n".join(part["text"] for part in content
                         if isinstance(part, dict) and isinstance(part.get("text"), str))
    return ""


def validate_capture(capture: Any, *, allow_synthetic: bool = False) -> dict[str, Any]:
    """Validate a trusted, already-materialized capture object structurally.

    Untrusted files must go through `_load_capture`, which enforces the byte cap
    before decoding; callers supplying Python objects are responsible for their
    in-memory size before calling this function.
    """
    if not isinstance(capture, dict) or capture.get("schema") != SCHEMA:
        raise PreflightError(f"capture schema must be {SCHEMA}")
    evidence = capture.get("evidence")
    if evidence != "captured" and not (allow_synthetic and evidence == "synthetic_test_only"):
        raise PreflightError("synthetic fixture data is not accepted as captured evidence")
    if capture.get("provider") != PROVIDER:
        raise PreflightError(f"only raw {PROVIDER} message format is supported; other formats are unknown")
    dialect = capture.get("dialect")
    workflow = capture.get("workflow")
    resume = capture.get("resume")
    if not isinstance(workflow, dict) or not isinstance(resume, dict):
        raise PreflightError("capture requires workflow and resume records")
    _require_bytes(workflow.get("snapshots_hex"), [INITIAL, INTERMEDIATE, FINAL], "workflow")
    events, anchors = _check_workflow(workflow.get("messages"), dialect)
    sentinel = resume.get("sentinel")
    resume_messages = resume.get("messages")
    if not isinstance(sentinel, str) or not sentinel:
        raise PreflightError("resume sentinel must be a non-empty unique string")
    if not isinstance(resume_messages, list):
        raise PreflightError("resume.messages must preserve raw provider request messages")
    if (not resume_messages or resume_messages[-1] != {"role": "user", "content": sentinel}
            or json.dumps(resume_messages, ensure_ascii=False).count(sentinel) != 1):
        raise PreflightError("resume sentinel must occur exactly once as the final user message")
    workflow_messages = workflow.get("messages")
    if not isinstance(workflow_messages, list):
        raise PreflightError("workflow.messages must preserve raw provider request messages")
    # The runner's observed v1 resume shape preserves the exact request prefix,
    # then appends one assistant text completion and the unique sentinel user
    # message. v1 has no captured completion field, so validate its envelope
    # strictly but report its content as unbound.
    # Python container equality treats true and 1 as interchangeable. JSON does not.
    prefix = resume_messages[:len(workflow_messages)]
    if json.dumps(prefix, sort_keys=True) != json.dumps(workflow_messages, sort_keys=True):
        raise PreflightError("resumed request does not preserve the exact original raw workflow message block")
    completion_index = len(workflow_messages)
    if len(resume_messages) != completion_index + 2:
        raise PreflightError("resume must append exactly one completion and one sentinel message")
    completion = resume_messages[completion_index]
    if (not isinstance(completion, dict) or set(completion) != {"role", "content"}
            or completion.get("role") != "assistant" or not isinstance(completion.get("content"), str)
            or not completion["content"]):
        raise PreflightError("resume completion must have the exact unbound assistant-text envelope")
    resumed_events, resumed_anchors = _check_workflow(resume_messages[:completion_index], dialect)
    if [event.semantic_key() for event in resumed_events] != [event.semantic_key() for event in events]:
        raise PreflightError("resumed provider history calls/results differ from original workflow messages")
    if resumed_anchors != anchors:
        raise PreflightError("resumed provider history anchors differ from original observed anchors")
    if resume.get("snapshot_hex") != FINAL.hex():
        raise PreflightError("resumed workspace bytes are not the exact final fixture")
    return {"dialect": dialect, "events": events, "anchors": anchors,
            "workflow_status_provenance": [events[i].status_provenance for i in (1, 3, 5)],
            "resume_sentinel": sentinel,
            "resume_final_completion": "unbound_assistant_text_envelope"
            }


def _expect_rejection(label: str, operation: Callable[[], Any]) -> None:
    try:
        operation()
    except PreflightError:
        return
    raise AssertionError(f"negative control accepted: {label}")


def _assistant_call(call_id: str, tool: str, args: dict[str, Any]) -> dict[str, Any]:
    return {"role": "assistant", "tool_calls": [{"id": call_id, "type": "function",
            "function": {"name": tool, "arguments": json.dumps(args, separators=(",", ":"))}}]}


def _tool_result(call_id: str, text: str, *, status: str | None = None) -> dict[str, Any]:
    message: dict[str, Any] = {"role": "tool", "tool_call_id": call_id, "content": text}
    if status is not None:
        message["status"] = status
    return message


def _synthetic_capture(dialect: str) -> dict[str, Any]:
    edit_tool = "hashline_edit" if dialect == "rust" else "edit"
    read_args = {"path": TARGET, "hashline": True} if dialect == "rust" else {"path": TARGET}
    if dialect == "rust":
        first_output = f"{_RUST_ANCHORS}\n1#ZP\n2#MQ\n3#WS"
        final_output = f"{_RUST_ANCHORS}\n1#ZP\n2#BY\n3#WS"
    else:
        first_output = "--- Anchors 1-3 ---\n1#ZP:header\n2#MQ:state=review\n3#WS:footer"
        final_output = "--- Anchors 1-3 ---\n1#ZP:header\n2#BY:state=final\n3#WS:footer"
    workflow_messages: list[dict[str, Any]] = [
        {"role": "system", "content": "synthetic test only"},
        {"role": "user", "content": "perform the fixture edits"},
        _assistant_call("call-read", "read", read_args),
        _tool_result("call-read", "1#ZP:header\n2#VR:state=draft\n3#WS:footer"),
        _assistant_call("call-edit-1", edit_tool, {"path": TARGET, "edits": [{"op": "replace", "pos": "2#VR", "lines": ["state=review"]}]}),
        _tool_result("call-edit-1", first_output),
        _assistant_call("call-edit-2", edit_tool, {"path": TARGET, "edits": [{"op": "replace", "pos": "2#MQ", "lines": ["state=final"]}]}),
        _tool_result("call-edit-2", final_output),
    ]
    resume_messages = [*workflow_messages, {"role": "assistant", "content": "Fixture edits complete."},
                       {"role": "user", "content": "resume-sentinel-unique"}]
    return {
        "schema": SCHEMA,
        "evidence": "synthetic_test_only",
        "provider": PROVIDER,
        "dialect": dialect,
        "workflow": {"messages": workflow_messages,
                     "snapshots_hex": [INITIAL.hex(), INTERMEDIATE.hex(), FINAL.hex()]},
        "resume": {"sentinel": "resume-sentinel-unique", "messages": resume_messages,
                   "snapshot_hex": FINAL.hex()},
    }


def self_test() -> None:
    """Exercise both dialects, raw status provenance, and resume controls."""
    assert len(INITIAL) == 26 and len(INTERMEDIATE) == 27 and len(FINAL) == 26
    _expect_rejection("duplicate result status", lambda: _load_capture(
        BytesIO(b'{"messages":[{"status":"error","status":"success"}]}')))
    _expect_rejection("non-finite number", lambda: _load_capture(BytesIO(b'[NaN]')))
    _expect_rejection("numeric overflow", lambda: _load_capture(BytesIO(b'[1e500]')))
    bad = _synthetic_capture("rust")
    read = bad["workflow"]["messages"][2]["tool_calls"][0]["function"]
    read["arguments"] = '{"path":"fixture.txt","hashline":1}'
    _expect_rejection("numeric hashline flag", lambda: validate_capture(bad, allow_synthetic=True))
    for dialect in ("rust", "typescript"):
        capture = _synthetic_capture(dialect)
        result = validate_capture(capture, allow_synthetic=True)
        assert result["workflow_status_provenance"] == [
            "openai_chat_completions_wire_has_no_status"] * 3
        _expect_rejection("synthetic evidence in captured mode", lambda: validate_capture(capture))
        # These fixtures share the workflow prefix with resume, so a bad call
        # must fail on its own merits, not because only one copy changed.
        bad = _synthetic_capture(dialect)
        second = bad["workflow"]["messages"][6]["tool_calls"][0]["function"]
        second["arguments"] = ('{"path":"fixture.txt","edits":[{"op":"replace",'
                               '"pos":"2#VR","pos":"2#MQ","lines":["state=final"]}]}')
        _expect_rejection("ambiguous anchor", lambda: validate_capture(bad, allow_synthetic=True))
        bad = _synthetic_capture(dialect)
        bad["workflow"]["messages"][1]["content"] = bad["resume"]["sentinel"]
        bad["resume"]["messages"][-1] = {"role": "assistant", "content": "no resume request"}
        _expect_rejection("sentinel only in history", lambda: validate_capture(bad, allow_synthetic=True))
        bad = _synthetic_capture(dialect)
        preamble = bad["workflow"]["messages"][0]
        preamble["flag"] = 1
        bad["resume"]["messages"][0] = dict(preamble, flag=True)
        _expect_rejection("altered JSON type on resume", lambda: validate_capture(bad, allow_synthetic=True))
        bad = json.loads(json.dumps(capture))
        bad["workflow"]["messages"][2]["tool_calls"][0]["type"] = "not-a-function"
        _expect_rejection("invalid typed function call", lambda: validate_capture(bad, allow_synthetic=True))
        bad = json.loads(json.dumps(capture))
        bad["workflow"]["messages"][4]["tool_calls"][0]["function"]["arguments"] = json.dumps(
            {"path": TARGET, "edits": [{"op": "replace", "pos": "2#VR", "lines": ["wrong"]}]})
        _expect_rejection("wrong exact edit payload", lambda: validate_capture(bad, allow_synthetic=True))
        bad = json.loads(json.dumps(capture))
        bad["workflow"]["messages"][5]["content"] = "unrelated prose with 2#MQ in it"
        _expect_rejection("incidental anchor mention is not an anchor block", lambda: validate_capture(bad, allow_synthetic=True))
        bad = json.loads(json.dumps(capture))
        bad["workflow"]["messages"][6]["tool_calls"][0]["function"]["arguments"] = json.dumps(
            {"path": TARGET, "edits": [{"op": "replace", "pos": "2#VR", "lines": ["state=final"]}]})
        _expect_rejection("stale second edit anchor", lambda: validate_capture(bad, allow_synthetic=True))
        bad = json.loads(json.dumps(capture))
        bad["workflow"]["messages"][3]["status"] = "error"
        _expect_rejection("explicit failed wire result", lambda: validate_capture(bad, allow_synthetic=True))
        bad = json.loads(json.dumps(capture))
        bad["resume"]["messages"][6]["tool_calls"][0]["function"]["arguments"] = json.dumps(
            {"path": TARGET, "edits": [{"op": "replace", "pos": "2#VR", "lines": ["state=final"]}]})
        _expect_rejection("resumed history differs from observed IDs/arguments/results", lambda: validate_capture(bad, allow_synthetic=True))
        bad = json.loads(json.dumps(capture))
        bad["resume"]["messages"] = [message for i, message in enumerate(bad["resume"]["messages"]) if i != 6]
        _expect_rejection("missing resumed model call", lambda: validate_capture(bad, allow_synthetic=True))
        bad = json.loads(json.dumps(capture))
        bad["resume"]["messages"][0]["content"] = "injected or altered preamble"
        _expect_rejection("altered raw workflow preamble", lambda: validate_capture(bad, allow_synthetic=True))
        bad = json.loads(json.dumps(capture))
        bad["resume"]["messages"].insert(1, {"role": "user", "content": "injected history"})
        _expect_rejection("injected resumed history message", lambda: validate_capture(bad, allow_synthetic=True))
        bad = json.loads(json.dumps(capture))
        bad["resume"]["messages"].insert(-1, {"role": "user", "content": bad["resume"]["sentinel"]})
        _expect_rejection("duplicate resume sentinel", lambda: validate_capture(bad, allow_synthetic=True))
        bad = json.loads(json.dumps(capture))
        bad["resume"]["messages"][-2] = {"role": "assistant", "content": "", "tool_calls": []}
        _expect_rejection("malformed resumed completion envelope", lambda: validate_capture(bad, allow_synthetic=True))
        bad = json.loads(json.dumps(capture))
        bad["workflow"]["snapshots_hex"][1] = INITIAL.hex()
        _expect_rejection("wrong observed intermediate bytes", lambda: validate_capture(bad, allow_synthetic=True))
        _expect_rejection(
            "oversized input helper rejects before JSON decoding",
            lambda: _load_capture(BytesIO(b" " * (MAX_CAPTURE_BYTES + 1))),
        )
        _expect_rejection(
            "invalid UTF-8 input helper rejection",
            lambda: _load_capture(BytesIO(bytes([0xFF]))),
        )


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--self-test", action="store_true", help="exercise synthetic raw captures and negative controls")
    parser.add_argument("--trace", type=Path, help="validate a captured pi.daily-workflow-replay.capture.v1 JSON")
    args = parser.parse_args()
    try:
        if args.self_test:
            self_test()
            print("PASS: structural-only synthetic tests; no capture provenance is established")
            return 0
        if args.trace:
            with args.trace.open("rb") as trace_stream:
                capture = _load_capture(trace_stream)
            result = validate_capture(capture)
            print("PASS: structural validation only; capture provenance is not established")
            print("result status provenance: " + ", ".join(result["workflow_status_provenance"]))
            return 0
        parser.error("choose --self-test or --trace")
    except (OSError, json.JSONDecodeError, KeyError, TypeError, PreflightError, AssertionError) as error:
        print(f"FAIL: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
