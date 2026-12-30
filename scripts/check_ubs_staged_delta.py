#!/usr/bin/env python3
"""Fail on UBS warning/critical findings that touch staged Rust lines.

`ubs --staged --only=rust` scans whole staged files. For large Rust modules that
already have known baseline findings, that can bury the actionable signal for a
small patch. This gate keeps UBS in the loop while reducing the result to the
lines introduced or modified in the staged diff.

It also auto-waives one verified UBS false-positive class (bd-gel2u): the
"Path join/push with untrusted-looking segment" warning fired on `recv.push(x)`
where `recv` provably resolves to a Vec-like local declaration in the staged
file. Anything ambiguous (parameters, fields, shadowed or path-like
declarations) still fails and needs an inline `ubs:ignore` marker.

And one structural waiver (bd-ubs-delta-vs-fmt-conflict): a file whose staged
content is byte-for-byte `rustfmt`'s output over its own HEAD blob. Reducing
findings to changed lines is line-number attribution, and rustfmt moves lines
without changing code, so reformatting a module drags its whole existing
backlog onto "changed" lines and this gate refuses the commit. That is not
hypothetical -- it blocked both of 2026-09-21's `cargo fmt --check` repairs,
in the two files most in need of them, while Gate 1 stayed red for everyone.

The waiver is whole-file and rule-agnostic, which is only safe because the
premise is exact: reformat-plus-edit differs from `rustfmt(HEAD)` on the first
edited byte and keeps every finding. See `content_is_pure_rustfmt`.

Optional source-bound individual reviews use the index-only schema documented
at REVIEW_PATH below. Missing records authorize nothing; reviews never waive
incomplete required scanner evidence or establish global export completeness.

UBS 5.5.26 counts staged Cargo.toml and Cargo.lock as Rust sources and runs
Cargo against an incomplete shadow workspace when it sees the manifest.
Exclude those two names on mixed stages, not any .rs files. The full local
gate validates the Cargo workspace; native Rust coverage must still be exact.

Native location columns follow one explicit contract in both validation sites
(decode_native_scan and load_individual_reviews): every `col`/`column` value is
a positive 1-based Unicode character (scalar/code-point) position -- not a byte
offset, not a grapheme cluster, not a UTF-16 unit -- bounded by
1 <= column <= len(the exact staged line after the existing single trailing
CR removal), with the native record's `code` required to equal that strictly
decoded staged line exactly. The earlier byte-prefix validation encoded an
unsupported byte-column assumption for this producer and is withdrawn: a
column value that is valid as a byte offset but past the character length is
rejected, never retried as a second unit. No per-rule bypass, no unit
guessing, and no opaque-unit containment policy applies; the bound is
deliberately character-explicit.

Raw finding columns and occurrence IDs are preserved unchanged; they remain
immutable identity constituents and are never normalized or recomputed here.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
from dataclasses import dataclass
from pathlib import Path

ANSI_ESCAPE_RE = re.compile(r"\x1B(?:[@-Z\\-_]|\[[0-?]*[ -/]*[@-~])")
PARTIAL_SUMMARY_RE = re.compile(r"^\s*Partial:\s*(?:\[[A-Z][A-Z0-9_]*\]\s*)?.*$", re.I)
INCOMPLETE_STATUS_RE = re.compile(
    r"^\s*(?:Status|Scan status|Result)\s*:\s*"
    r"(?:partial|incomplete|error|failed|no[- ]supported[- ]languages|no[- ]scan)\b",
    re.I,
)
INCOMPLETE_SUMMARY_RE = re.compile(
    r"^\s*(?:SCAN INCOMPLETE|Environment Error\b|Fatal(?: error)?\b|"
    r"ANALYZER_ERROR\b|No supported languages\b|Nothing was scanned\b)",
    re.I,
)


@dataclass(frozen=True)
class Finding:
    severity: str
    path: str
    line: int
    message: str
    column: int | None = None
    rule: str | None = None
    fingerprint: str | None = None
    occurrence_id: str | None = None


@dataclass(frozen=True)
class HookFinding:
    severity: str
    code: str
    detail: str

    def to_json(self) -> dict[str, str]:
        return {
            "severity": self.severity,
            "code": self.code,
            "detail": self.detail,
        }


HUNK_RE = re.compile(r"^@@ -\d+(?:,\d+)? \+(\d+)(?:,(\d+))? @@")
UBS_LOCATION_RE = re.compile(r"(?P<path>/[^:\n]+?\.rs):(?P<line>\d+)\b(?::(?P<column>\d+)\b)?")
SUMMARY_RE = re.compile(r"^(Critical|Warning|Info):\s+(\d+)\s*$")
HOOK_SCAN_COMMAND_RE = re.compile(r"(?:^|\s)(?:ubs|[\"']?\$UBS_CMD[\"']?)\s+\.")
EXT_RUNTIME_BASELINE = Path("docs/evidence/ubs-extension-runtime-noise-baseline.json")
EXT_RUNTIME_NOISY_FILES = {"src/extensions.rs", "src/pi_wasm.rs"}
PRECOMMIT_HOOK_AUDIT_SCHEMA = "pi.ubs.pre_commit_hook_contract_audit.v1"
EXPECTED_HOOK_COMMANDS = (
    "ubs --staged --only=rust .",
    "timeout 60s ubs --staged --only=rust .",
    "python3 scripts/check_ubs_staged_delta.py",
)

# bd-gel2u class 3: UBS's path-traversal checker keys on argument names like
# `path`, so `vec.push(path)` trips "Path join/push with untrusted-looking
# segment" even though Vec::push cannot touch the filesystem. Both the category
# line and the advice line can end up as the parsed finding message, so match
# either phrasing.
PATH_PUSH_FINDING_RE = re.compile(r"Path join/push|Reject absolute paths")
PUSH_RECEIVER_RE = re.compile(r"^\s*(?P<recv>[A-Za-z_]\w*)\s*\.\s*push\s*\(")
VEC_LIKE_RE = re.compile(
    r"\b(?:Vec|VecDeque|BinaryHeap)\s*(?:::\s*<[^=;]*>\s*)?::\s*"
    r"(?:new|with_capacity|from)\b"
    r"|\bvec!\s*[\[(]"
    r"|^\s*(?:std::(?:collections::)?)?(?:Vec|VecDeque|BinaryHeap)\s*<"
)
PATH_LIKE_RE = re.compile(r"\bPathBuf\b|\bPath\s*::|to_path_buf\s*\(|\bOsString\b")


def staged_file_text(root: Path, rel_path: str) -> str | None:
    proc = run(["git", "show", f":{rel_path}"], root, check=False)
    if proc.returncode != 0:
        return None
    return proc.stdout


EDITION_RE = re.compile(r'^\s*edition\s*=\s*"(\d{4})"', re.M)


def crate_edition(root: Path) -> str | None:
    """The edition rustfmt must be told about, read from Cargo.toml."""
    try:
        manifest = (root / "Cargo.toml").read_text(encoding="utf-8")
    except OSError:
        return None
    match = EDITION_RE.search(manifest)
    return match.group(1) if match is not None else None


def content_is_pure_rustfmt(before: bytes, after: bytes, edition: str) -> bool:
    """True only when `after` is byte-for-byte what rustfmt makes of `before`.

    This is the one case where a finding on a changed line provably is not
    this diff's fault. rustfmt rewraps; it does not rewrite. If the staged
    content is exactly its output over the pre-image, every finding in the
    file predates the diff, and the only thing that changed is which line
    number UBS reports it on -- which is the sole thing this gate measures.

    Not a relaxation of what counts as a defect. A commit that reformats AND
    edits fails the comparison on the first differing byte, and every finding
    is kept. Unparseable input, a missing rustfmt, or any nonzero exit is
    also False: uncertainty keeps the finding, as everywhere else here.
    """
    if before == after:
        return False  # nothing changed; there are no changed lines to excuse
    if shutil.which("rustfmt") is None:
        return False
    try:
        formatted = subprocess.run(
            ["rustfmt", "--edition", edition, "--emit", "stdout", "--quiet"],
            input=before,
            capture_output=True,
            timeout=120,
            check=False,
        )
    except (OSError, subprocess.SubprocessError):
        return False
    return formatted.returncode == 0 and formatted.stdout == after


def staged_file_is_pure_reflow(root: Path, rel_path: str) -> bool:
    """`content_is_pure_rustfmt` against HEAD's blob and the staged blob."""
    edition = crate_edition(root)
    if edition is None:
        return False
    head = subprocess.run(
        ["git", "show", f"HEAD:{rel_path}"],
        cwd=root,
        capture_output=True,
        check=False,
    )
    staged = subprocess.run(
        ["git", "show", f":{rel_path}"],
        cwd=root,
        capture_output=True,
        check=False,
    )
    if head.returncode != 0 or staged.returncode != 0:
        return False
    return content_is_pure_rustfmt(head.stdout, staged.stdout, edition)


def vec_push_false_positive(source: str, line_no: int) -> bool:
    """True only when the flagged line pushes onto a provably Vec-like local.

    The declaration scan is whole-file, so require that every `let` binding of
    the receiver name is Vec-like; one path-like or unrecognized declaration
    (possible shadowing) keeps the finding. Parameters and struct fields have
    no `let` declaration and therefore never waive.
    """
    lines = source.splitlines()
    if not 1 <= line_no <= len(lines):
        return False
    push = PUSH_RECEIVER_RE.match(lines[line_no - 1])
    if push is None:
        return False
    recv = push.group("recv")
    decl_re = re.compile(
        rf"\blet\s+(?:mut\s+)?{re.escape(recv)}\b\s*"
        rf"(?::\s*(?P<ty>[^=;]+?))?\s*=\s*(?P<init>[^;]*)"
    )
    declarations = list(decl_re.finditer(source))
    if not declarations:
        return False
    for decl in declarations:
        ty = (decl.group("ty") or "").strip()
        init = (decl.group("init") or "").strip()
        if PATH_LIKE_RE.search(f"{ty} {init}"):
            return False
        if not (VEC_LIKE_RE.search(init) or VEC_LIKE_RE.search(ty)):
            return False
    return True


LOOP_ALLOC_FINDING_RE = re.compile(
    r"allocation inside loop|Consider preallocating buffers|inside loops \(heuristic\)"
)
FN_HEADER_RE = re.compile(r"\bfn\s+\w+")
LOOP_HEADER_RE = re.compile(r"(?:^|[^\w.])(?:for|while|loop)\b")


def _strip_strings_and_comments(source: str) -> str | None:
    """Blank out string/char literals and comments, preserving offsets.

    Handles line/block comments, plain strings, char literals, and raw
    strings (r"..", r#".."# and byte variants). Returns None when the source
    ends inside a string/comment or a raw string never closes, so callers
    treat the file as unparseable and keep every finding.
    """
    raw_open = re.compile(r'b?r(#*)"')
    out = list(source)
    i = 0
    n = len(source)
    state = "code"
    while i < n:
        ch = source[i]
        nxt = source[i + 1] if i + 1 < n else ""
        if state == "code":
            if ch in "br" and (i == 0 or not (source[i - 1].isalnum() or source[i - 1] in '_"')):
                raw = raw_open.match(source, i)
                if raw is not None:
                    close = '"' + raw.group(1)
                    end = source.find(close, raw.end())
                    if end == -1:
                        return None
                    for k in range(i, end + len(close)):
                        if source[k] != "\n":
                            out[k] = " "
                    i = end + len(close)
                    continue
            if ch == "/" and nxt == "/":
                j = source.find("\n", i)
                j = n if j == -1 else j
                for k in range(i, j):
                    out[k] = " "
                i = j
                continue
            if ch == "/" and nxt == "*":
                state = "block_comment"
                out[i] = out[i + 1] = " "
                i += 2
                continue
            if ch == '"':
                state = "string"
                out[i] = " "
                i += 1
                continue
            if ch == "'" and i + 2 < n and (source[i + 1] == "\\" or source[i + 2] == "'"):
                # char literal ('x' or an escape); lifetimes ('a) fall through
                j = source.find("'", i + 1)
                if j != -1 and j - i <= 4:
                    for k in range(i, j + 1):
                        out[k] = " "
                    i = j + 1
                    continue
            i += 1
            continue
        if state == "block_comment":
            if ch == "*" and nxt == "/":
                state = "code"
                out[i] = out[i + 1] = " "
                i += 2
                continue
            if ch != "\n":
                out[i] = " "
            i += 1
            continue
        # state == "string"
        if ch == "\\":
            out[i] = " "
            if i + 1 < n and source[i + 1] != "\n":
                out[i + 1] = " "
            i += 2
            continue
        if ch == '"':
            state = "code"
            out[i] = " "
            i += 1
            continue
        if ch != "\n":
            out[i] = " "
        i += 1
    if state != "code":
        return None
    return "".join(out)


def flagged_line_is_loop_free(source: str, line_no: int) -> bool:
    """True only when the flagged line provably has NO enclosing loop.

    Walk the brace structure of the stripped source. Between the flagged
    line and its innermost enclosing fn, no block may open with a
    for/while/loop header or a closure (iterator adapters make closures
    ambiguous). A block's header is the text since the previous statement
    boundary (;, {, }), so multi-line fn signatures resolve correctly. Any
    parse uncertainty returns False, keeping the finding.
    """
    stripped = _strip_strings_and_comments(source)
    if stripped is None:
        return False

    stack: list[str] = []
    enclosing: list[str] | None = None
    last_boundary = 0
    current_line = 1
    for offset, ch in enumerate(stripped):
        if ch == "\n":
            if current_line == line_no:
                enclosing = list(stack)
                break
            current_line += 1
            continue
        if ch == "{":
            stack.append(stripped[last_boundary:offset])
            last_boundary = offset + 1
        elif ch == "}":
            if not stack:
                return False
            stack.pop()
            last_boundary = offset + 1
        elif ch == ";":
            last_boundary = offset + 1
    if enclosing is None and current_line == line_no:
        enclosing = list(stack)
    if enclosing is None:
        return False

    saw_fn = False
    for header in reversed(enclosing):
        if FN_HEADER_RE.search(header):
            saw_fn = True
            break
        if LOOP_HEADER_RE.search(header) or "|" in header:
            return False
    return saw_fn


# Optional index-only reviews. No approvals are generated by this gate.
# {"schema":"pi.ubs.adjudications.v1","reviews":[{
#   "finding":{"severity":"warning","path":"src/example.rs","line":42,
#              "column":9,"rule":"rust.example.rule","message":"Exact native message",
#              "fingerprint":"<native hex fingerprint>","occurrence_id":"sha256:<native id>"},
#   "source_sha256":"<64 lowercase hex digits>",
#   "context_sha256":{"src/example.rs":"<same hash>","src/caller.rs":"<premise hash>"},
#   "scope":"production","enclosing_function":"Owner::method",
#   "classification":"detector_false_positive",
#   "reviewer":"actual reviewer identity","rationale":"Individual source-specific proof"
# }]}
#
# Closed classifications: detector_false_positive, intentional_test_oracle,
# bounded_cost. Scope is test or production; an oracle must be test-only.
# Every cross-file premise (callers/constructors/module gates/Cargo target) must
# be listed in that record's context_sha256, including the finding's own file.
# Reviewers own the semantic decision and completeness of those premises.
# These are repository-reviewed human/agent evidence, NOT machine proofs of
# Rust semantics or authenticated attestations. Identity/hash/scope checks
# constrain admission; they cannot turn a dishonest rationale into a proof.
# Unresolved bugs, accepted risk and destructor/unsafe cleanup are inadmissible.
# Persistent records not on current staged changed (path, line) locations are
# dormant: their closed structure is checked, but they authorize nothing and
# do not bind historical source/context bytes into an unrelated patch.
REVIEW_PATH = "scripts/ubs_adjudications.json"
REVIEW_SCHEMA = "pi.ubs.adjudications.v1"
# The accumulated source-bound history crossed 4 MiB at ~1,500 records.
# Bound parsing separately from the existing record and per-record limits.
MAX_REVIEW_BYTES = 8 * 1024 * 1024
REVIEW_CLASSES = {"detector_false_positive", "intentional_test_oracle", "bounded_cost"}


class ReviewError(ValueError):
    """Invalid or insufficient evidence: never an authorization."""


@dataclass
class IndividualReviews:
    reviews: dict[Finding, dict]  # active records only
    index_pin: bytes
    sources: dict[str, bytes]  # canonical file plus active source/context bytes
    dormant_count: int


def _index_command(root: Path, *args: str) -> bytes:
    proc = subprocess.run(["git", *args], cwd=root, capture_output=True, check=False)
    if proc.returncode:
        raise ReviewError(f"index read failed: git {' '.join(args)}")
    return proc.stdout


def _index_blob(root: Path, path: str) -> bytes | None:
    entries = _index_command(root, "ls-files", "--stage", "-z", "--", f":(literal){path}")
    if not entries:
        return None
    rows = entries.rstrip(b"\0").split(b"\0")
    if len(rows) != 1:
        raise ReviewError(f"ambiguous/unmerged index entry: {path}")
    header, name = rows[0].split(b"\t", 1)
    mode, oid, stage = header.split()
    if (
        name != path.encode("utf-8") or stage != b"0"
        or mode not in {b"100644", b"100755"}
        or re.fullmatch(rb"[0-9a-f]{40}|[0-9a-f]{64}", oid) is None
    ):
        raise ReviewError(f"nonregular/unmerged index entry: {path}")
    return _index_command(root, "cat-file", "blob", oid.decode("ascii"))


def _working_matches(root: Path, path: str, blob: bytes) -> None:
    parts = Path(path).parts
    if any(root.joinpath(*parts[:i]).is_symlink() for i in range(1, len(parts) + 1)):
        raise ReviewError(f"symlink in working source/record path: {path}")
    if (root / path).read_bytes() != blob:
        raise ReviewError(f"working/index byte drift: {path}")


def _unique_json_object(pairs: list[tuple[str, object]]) -> dict[str, object]:
    result: dict[str, object] = {}
    for key, value in pairs:
        if key in result:
            raise ReviewError(f"duplicate JSON key: {key}")
        result[key] = value
    return result


def _review_finding(value: object) -> Finding:
    if not isinstance(value, dict) or set(value) != {
        "severity", "path", "line", "column", "rule", "message", "fingerprint", "occurrence_id"
    }:
        raise ReviewError("finding must contain exactly the eight native identity fields")
    path = value["path"]
    if (
        not isinstance(path, str) or not path.endswith(".rs")
        or "\\" in path or path.startswith("/")
        or any(part in {"", ".", ".."} for part in path.split("/"))
        or any(ch in path for ch in "*?[]:\0\n\r")
    ):
        raise ReviewError("finding path must be an exact normalized relative Rust path")
    if value["severity"] not in ("critical", "warning", "info"):
        raise ReviewError("unknown severity")
    if type(value["line"]) is not int or value["line"] < 1:
        raise ReviewError("line must be a positive integer")
    column = value["column"]
    if type(column) is not int or column < 1:
        raise ReviewError("native column must be a positive integer")
    for key in ("rule", "message", "fingerprint", "occurrence_id"):
        text = value[key]
        if (not isinstance(text, str) or not text.strip()
                or (key != "message" and text != text.strip())):
            raise ReviewError(f"{key} must be exact nonblank native text")
    if re.fullmatch(r"rust(?:\.[a-z][a-z0-9-]*)+", value["rule"]) is None:
        raise ReviewError("unknown native rule identity")
    if re.fullmatch(r"[0-9a-f]{16}", value["fingerprint"]) is None:
        raise ReviewError("invalid native fingerprint")
    if re.fullmatch(r"sha256:[0-9a-f]{64}", value["occurrence_id"]) is None:
        raise ReviewError("invalid native occurrence_id")
    return Finding(**value)


def _validate_native_location(finding: "Finding", line_bytes: bytes) -> str:
    """Explicit native character-column contract, shared by both validation sites.

    `line_bytes` is the exact staged line bytes, CR already removed with the
    existing `removesuffix(b"\r")`. The column must be a positive 1-based
    Unicode scalar (code-point) character position bounded by
    1 <= column <= len(strictly decoded line). Strict UTF-8 decoding failure
    propagates as a malformed staged-source error. A column past the character
    length is rejected even when it would be a valid byte offset: the byte
    assumption is withdrawn, and no byte/character fallback exists.
    """
    if type(finding.column) is not int or finding.column < 1:
        raise ReviewError("native column must be a positive integer")
    text = line_bytes.decode("utf-8")
    if finding.column > len(text):
        raise ReviewError(f"native column is outside staged source characters: {finding}")
    return text


def _review_path(value: object) -> str:
    if (
        not isinstance(value, str) or not value or not value.isprintable()
        or "\\" in value or value.startswith("/")
        or any(part in {"", ".", ".."} for part in value.split("/"))
        or any(ch in value for ch in "*?[]:\0\n\r")
    ):
        raise ReviewError("context must name an exact normalized repository file")
    return value


def load_individual_reviews(root: Path) -> IndividualReviews:
    """Validate persistent records; bind source/context bytes only when active.

    Relevance is the exact current staged (path, line), never a relocated-ID
    fallback. Dormant records retain structural validation but authorize nothing.
    A later active application must revalidate their original source premises.
    """
    pin = _index_command(root, "ls-files", "--stage", "-z")
    blob = _index_blob(root, REVIEW_PATH)
    if blob is None:
        return IndividualReviews({}, b"", {}, 0)
    if len(blob) > MAX_REVIEW_BYTES:
        raise ReviewError(f"review file exceeds {MAX_REVIEW_BYTES} bytes")
    _working_matches(root, REVIEW_PATH, blob)
    document = json.loads(blob.decode("utf-8"), object_pairs_hook=_unique_json_object)
    if (
        not isinstance(document, dict) or set(document) != {"schema", "reviews"}
        or document["schema"] != REVIEW_SCHEMA
        or not isinstance(document["reviews"], list) or len(document["reviews"]) > 10000
    ):
        raise ReviewError("unknown/malformed individual review schema")
    reviews: dict[Finding, dict] = {}
    ids: set[str] = set()
    sources = {REVIEW_PATH: blob}
    dormant_count = 0
    changed = staged_added_lines(root)
    for record in document["reviews"]:
        if not isinstance(record, dict) or set(record) != {
            "finding", "source_sha256", "context_sha256", "scope", "classification",
            "enclosing_function", "reviewer", "rationale",
        }:
            raise ReviewError("unknown/malformed review record fields")
        finding = _review_finding(record["finding"])
        if finding.occurrence_id in ids:
            raise ReviewError(f"duplicate review identity/occurrence: {finding}")
        ids.add(finding.occurrence_id)
        for key in ("reviewer", "rationale", "enclosing_function"):
            text = record[key]
            if not isinstance(text, str) or not text.strip() or not text.isprintable():
                raise ReviewError(f"review requires a nonblank printable {key}")
        if record["scope"] not in ("test", "production"):
            raise ReviewError("review scope must be test or production")
        if (
            not isinstance(record["classification"], str)
            or record["classification"] not in REVIEW_CLASSES
            or (record["classification"] == "intentional_test_oracle" and record["scope"] != "test")
        ):
            raise ReviewError("unresolved/accepted-risk/unknown classification is inadmissible")
        contexts = record["context_sha256"]
        if not isinstance(contexts, dict) or not 1 <= len(contexts) <= 128:
            raise ReviewError("review requires a finite explicit context hash map")
        source_digest = record["source_sha256"]
        if not isinstance(source_digest, str) or re.fullmatch(r"[0-9a-f]{64}", source_digest) is None:
            raise ReviewError("source hash must be 64 lowercase hex digits")
        if finding.path not in contexts or contexts[finding.path] != source_digest:
            raise ReviewError("context map must bind the finding's exact source hash")
        for path, digest in contexts.items():
            _review_path(path)
            if path == REVIEW_PATH:
                raise ReviewError("a review file is not its own proof premise")
            if not isinstance(digest, str) or re.fullmatch(r"[0-9a-f]{64}", digest) is None:
                raise ReviewError("source/context hash must be 64 lowercase hex digits")
        if (finding.path, finding.line) not in changed:
            dormant_count += 1
            continue
        # Only exact current changed locations can become active. Do not load
        # dormant historical bytes or silently refresh their hashes/identities.
        for path, digest in contexts.items():
            if path not in sources:
                source = _index_blob(root, path)
                if source is None:
                    raise ReviewError(f"missing regular staged source/context: {path}")
                sources[path] = source
            source = sources[path]
            _working_matches(root, path, source)
            if hashlib.sha256(source).hexdigest() != digest:
                raise ReviewError(f"stale source/context hash: {path}")
        source_lines = sources[finding.path].split(b"\n")
        if finding.line > len(source_lines):
            raise ReviewError(f"source line is outside staged source: {finding}")
        _validate_native_location(finding, source_lines[finding.line - 1].removesuffix(b"\r"))
        reviews[finding] = record
    state = IndividualReviews(reviews, pin, sources, dormant_count)
    verify_review_inputs(root, state)
    return state


def verify_review_inputs(root: Path, state: IndividualReviews) -> None:
    """Recheck the canonical file, active premises and index after scanning too."""
    if not state.sources:
        return
    if _index_command(root, "ls-files", "--stage", "-z") != state.index_pin:
        raise ReviewError("index changed while collecting/scanning review evidence")
    for path, blob in state.sources.items():
        _working_matches(root, path, blob)


def _review_tokens(source: str, *, literal_text: bool = False,
                   comments: dict[int, bool] | None = None) -> list[tuple[str, int, int]] | None:
    """Independent lexer: opaque literals, nested comments, line coordinates.

    Unsupported code or unterminated lexical states refuse proof. This is a
    deliberately conservative subset, not a complete Rust parser; existing
    verified-waiver lexical heuristics are not changed.
    """
    tokens: list[tuple[str, int, int]] = []
    i, line = 0, 1
    raw_re = re.compile(r'(?:br|cr|r)(#{0,255})"')
    quoted_re = re.compile(r'(?:b|c)?"')
    char_re = re.compile(r"'(?:[^'\\\n]|\\(?:x[0-9a-fA-F]{2}|u\{[0-9a-fA-F_]+\}|.))'")
    word_re = re.compile(r"(?:r#)?[A-Za-z_][A-Za-z_0-9]*|'[A-Za-z_][A-Za-z_0-9]*|[0-9][A-Za-z_0-9]*")
    while i < len(source):
        start = i
        ch = source[i]
        value: str | None = None
        if ch.isspace():
            i += 1
        elif source.startswith("//", i):
            end = source.find("\n", i)
            i = len(source) if end < 0 else end
        elif source.startswith("/*", i):
            i += 2
            depth = 1
            while depth and i < len(source):
                if source.startswith("/*", i):
                    depth += 1
                    i += 2
                elif source.startswith("*/", i):
                    depth -= 1
                    i += 2
                else:
                    i += 1
            if depth:
                return None
        else:
            raw = raw_re.match(source, i)
            quoted = quoted_re.match(source, i)
            char = char_re.match(source, i)
            word = word_re.match(source, i)
            if raw:
                close = '"' + raw.group(1)
                end = source.find(close, raw.end())
                if end < 0:
                    return None
                i = end + len(close)
                value = "<literal>"
            elif quoted:
                i = quoted.end()
                while i < len(source) and source[i] != '"':
                    i += 2 if source[i] == "\\" else 1
                if i >= len(source):
                    return None
                i += 1
                value = "<literal>"
            elif char:
                i = char.end()
                value = "<literal>"
            elif word:
                value = word.group()
                i = word.end()
            elif ch in "()[]{};,:.!#=<>+-*/%&|^?@~$":
                value = ch
                i += 1
            else:
                return None
        end_line = line + source[start:i].count("\n")
        if comments is not None and source.startswith(("//", "/*"), start):
            outer = source.startswith("///", start) and not source.startswith("////", start)
            for comment_line in range(line, end_line + 1):
                comments[comment_line] = outer
        if value is not None:
            if literal_text and value == "<literal>":
                value = source[start:i]
            tokens.append((value, line, end_line))
        line = end_line
    return tokens


def proven_test_body_lines(source: str) -> set[int]:
    """Prove bodies under exact cfg(test), never test-like names or paths.

    Only ordinary inline modules and nongeneric free functions are traversed.
    Unknown attributes, impl/trait/macro/const bodies and external modules are
    opaque. Standalone #[test] is insufficient (it may be shadowed). Nested
    items, attributes or destructor tokens refuse an entire function. Macro
    input, headers and mixed-scope lines cannot be adjudicated.
    """
    tokens = _review_tokens(source)
    if tokens is None:
        return set()
    values = [token[0] for token in tokens]
    pairs: dict[int, int] = {}
    stack: list[int] = []
    for i, value in enumerate(values):
        if value in ("(", "[", "{"):
            stack.append(i)
        elif value in (")", "]", "}"):
            if not stack or values[stack[-1]] != {")": "(", "]": "[", "}": "{"}[value]:
                return set()
            opening = stack.pop()
            pairs[opening] = i
    if stack:
        return set()
    allowed: set[int] = set()
    cfg_test = ("cfg", "(", "test", ")")
    known = {cfg_test, ("test",)}
    forbidden = {"fn", "impl", "trait", "mod", "extern", "struct", "enum",
                 "union", "macro_rules", "#", "Drop", "drop"}

    def items(start: int, end: int, guarded: bool, depth: int) -> None:
        if depth > 32:
            raise ReviewError("scope nesting exceeds conservative proof limit")
        i = start
        while i < end:
            if values[i:i + 2] == ["#", "!"]:
                raise ReviewError("inner attributes are outside the scope proof subset")
            attrs: list[tuple[str, ...]] = []
            while i + 1 < end and values[i] == "#" and values[i + 1] == "[":
                closing = pairs[i + 1]
                attrs.append(tuple(values[i + 2:closing]))
                i = closing + 1
            if i >= end:
                return
            supported = all(attr in known for attr in attrs)
            item_guarded = guarded or cfg_test in attrs
            j = i
            if values[j] == "pub":
                j += 1
                if j < end and values[j] == "(":
                    j = pairs[j] + 1
            if j < end and values[j] == "async":
                j += 1
            if j + 2 < end and values[j] == "mod" and values[j + 2] == "{":
                closing = pairs[j + 2]
                if supported:
                    items(j + 3, closing, item_guarded, depth + 1)
                i = closing + 1
                continue
            if j + 2 < end and values[j] == "fn" and values[j + 2] == "(":
                body = pairs[j + 2] + 1
                while body < end and values[body] not in ("{", ";"):
                    if values[body] in ("(", "["):
                        body = pairs[body] + 1
                    else:
                        body += 1
                if body < end and values[body] == "{":
                    closing = pairs[body]
                    if (
                        supported and item_guarded
                        and values[j + 1].removeprefix("r#") not in {"drop", "Drop"}
                        and not {"!", "#", "Drop", "drop"}.intersection(
                            value.removeprefix("r#") for value in values[j + 2:body]
                        )
                        and not forbidden.intersection(
                            value.removeprefix("r#") for value in values[body + 1:closing]
                        )
                    ):
                        opaque: set[int] = set()
                        # An arbitrary macro can emit a destructor from its
                        # input. Never authorize a location in macro input.
                        for k in range(body + 1, closing - 1):
                            if values[k] == "!" and values[k + 1] in ("(", "[", "{"):
                                opaque.update(range(k - 1, pairs[k + 1] + 1))
                        allowed.update(set(range(body + 1, closing)) - opaque)
                    i = closing + 1
                    continue
            # Opaque item: never descend into unknown brace-delimited bodies.
            while i < end and values[i] != ";":
                if values[i] in ("(", "["):
                    i = pairs[i] + 1
                elif values[i] == "{":
                    i = pairs[i] + 1
                    break
                else:
                    i += 1
            if i < end and values[i] == ";":
                i += 1

    try:
        items(0, len(values), False, 0)
    except (ReviewError, RecursionError):
        return set()
    lines: dict[int, bool] = {}
    for i, (_, first, last) in enumerate(tokens):
        for line in range(first, last + 1):
            lines[line] = lines.get(line, True) and i in allowed
    return {line for line, safe in lines.items() if safe}


@dataclass
class ReviewFunction:
    name: str
    test_only: bool
    plain_lines: set[int]
    oracle_lines: set[int]
    documentation_lines: set[int]


@dataclass
class ScopeEvidence:
    functions: list[ReviewFunction]
    # Each declaration carries its exact two default candidates or explicit path.
    modules: list[tuple[tuple[str, ...], bool]]
    dependencies: set[str]


ORACLE_MACROS = {"assert", "assert_eq", "assert_ne", "debug_assert",
                 "debug_assert_eq", "debug_assert_ne", "panic", "unreachable"}
EXPRESSION_MACROS = {"matches", "format", "format_args", "vec", "include_str"}
INERT_ATTRIBUTES = {"cfg", "test", "ignore", "should_panic", "allow", "warn",
                    "deny", "forbid", "expect", "doc", "path", "recursion_limit"}


def _inert_review_attribute(attr: tuple[str, ...], shadowed: set[str]) -> bool:
    """Only supported, unqualified builtin shapes can supply inert provenance.

    Imports/aliases and macro bindings are conservative ambiguity, including
    bindings in another explicitly bound context file. A namespaced attribute
    never inherits inertness from its first path component.
    """
    if not attr or attr[0] not in INERT_ATTRIBUTES or attr[0] in shadowed:
        return False
    name, tail = attr[0], attr[1:]
    if name == "test":
        return not tail
    if name == "ignore":
        return not tail or tail == ("=", "<literal>")
    if name == "should_panic":
        return not tail or tail in {
            ("(", "expected", "=", "<literal>", ")"),
            ("(", "expected", "=", "<literal>", ",", ")"),
        }
    if name in {"doc", "path", "recursion_limit"} and tail == ("=", "<literal>"):
        return True
    return (
        name in {"cfg", "allow", "warn", "deny", "forbid", "expect", "doc"}
        and len(tail) >= 2 and tail[0] == "(" and tail[-1] == ")"
    )


def _macro_shadow_names(source: str) -> set[str]:
    """Conservative declarations/imports in bound premises, not name resolution."""
    tokens = _review_tokens(source)
    if tokens is None:
        raise ReviewError("unsupported macro provenance premise")
    values = [t[0].removeprefix("r#") for t in tokens]
    names: set[str] = set()
    for i, value in enumerate(values):
        if value in {"macro_rules", "macro"} and i + 1 < len(values):
            j = i + 2 if values[i + 1] == "!" else i + 1
            if j < len(values):
                names.add(values[j])
        if value == "mod" and i + 1 < len(values) and values[i + 1] in {"std", "core", "futures", "serde_json", "async_trait"}:
            names.add(values[i + 1])
        if value in {"use", "extern"}:
            j = i + 1
            while j < len(values) and values[j] != ";":
                if values[j] in ORACLE_MACROS | EXPRESSION_MACROS | INERT_ATTRIBUTES:
                    names.add(values[j])
                if values[j] == "as" and j + 1 < len(values) and values[j + 1] in {"std", "core", "futures", "serde_json", "async_trait"}:
                    names.add(values[j + 1])
                j += 1
            use = values[i + 1:j]
            for namespace, name in (("async_trait", "async_trait"), ("serde_json", "json"), ("futures", "poll")):
                if name in use and (use[:3] != [namespace, ":", ":"] or "as" in use):
                    names.add(name)
    return names


def _cargo_test_roots(contexts: dict[str, bytes]) -> set[str]:
    """Cargo file conventions are authority only when the manifest is bound."""
    import tomllib

    if "Cargo.toml" not in contexts:
        return set()
    try:
        manifest = tomllib.loads(contexts["Cargo.toml"].decode("utf-8"))
    except tomllib.TOMLDecodeError as error:
        raise ReviewError("malformed bound Cargo manifest") from error
    package = manifest.get("package")
    if not isinstance(package, dict):
        return set()
    auto = package.get("autotests", True)
    targets = manifest.get("test", [])
    if type(auto) is not bool or not isinstance(targets, list):
        raise ReviewError("malformed bound Cargo test configuration")
    roots: set[str] = set()
    if auto:
        for path in contexts:
            parts = Path(path).parts
            if path.endswith(".rs") and (
                len(parts) == 2 and parts[0] == "tests"
                or len(parts) == 3 and parts[0] == "tests" and parts[2] == "main.rs"
            ):
                roots.add(path)
    for target in targets:
        if not isinstance(target, dict):
            raise ReviewError("malformed bound Cargo test target")
        path = target.get("path")
        if path is not None:
            roots.add(_review_path(path))
    return roots


def _library_review_provenance(contexts: dict[str, bytes]) -> set[str]:
    """Finite reviewed library syntax, never arbitrary proc-macro provenance.

    Manifests/lockfile are review premises, not authenticated code attestations.
    Reviewers still own actual semantics and all overriding configuration.
    """
    import tomllib

    if not {"Cargo.toml", "Cargo.lock"} <= contexts.keys():
        return set()
    try:
        manifest = tomllib.loads(contexts["Cargo.toml"].decode("utf-8"))
        lock = tomllib.loads(contexts["Cargo.lock"].decode("utf-8"))
    except tomllib.TOMLDecodeError as error:
        raise ReviewError("malformed bound library provenance") from error
    dependencies = manifest.get("dependencies", {})
    packages = lock.get("package", [])
    if not isinstance(dependencies, dict) or not isinstance(packages, list):
        raise ReviewError("malformed dependency/lock provenance")
    result: set[str] = set()
    for package, macro in (("async-trait", "async_trait::async_trait"),
                           ("serde_json", "serde_json::json"), ("futures", "futures::poll")):
        dependency = dependencies.get(package)
        declared = isinstance(dependency, str) or (
            isinstance(dependency, dict) and isinstance(dependency.get("version"), str)
            and not {"path", "git", "package"} & dependency.keys()
        )
        entries = [x for x in packages if isinstance(x, dict) and x.get("name") == package]
        patched = any(isinstance(table, dict) and package in table
                      for table in manifest.get("patch", {}).values())
        if declared and not patched and len(entries) == 1:
            entry = entries[0]
            if (isinstance(entry.get("version"), str)
                    and str(entry.get("source", "")).startswith("registry+")
                    and re.fullmatch(r"[0-9a-f]{64}", str(entry.get("checksum", "")))):
                result.add(macro)
    # Only ordinary direct/group imports of these names, no aliases or globs.
    for source in (v for p, v in contexts.items() if p.endswith(".rs")):
        tokens = _review_tokens(source.decode("utf-8"))
        if tokens is None:
            raise ReviewError("unsupported library import premise")
        values = [t[0] for t in tokens]
        for i, value in enumerate(values):
            if value != "use":
                continue
            j = i + 1
            while j < len(values) and values[j] != ";":
                j += 1
            use = values[i + 1:j]
            for qualified in tuple(result):
                if "::" not in qualified:
                    continue
                namespace, name = qualified.split("::")
                if (use[:3] == [namespace, ":", ":"] and name in use[3:]
                        and "as" not in use and "*" not in use):
                    result.add(name)
    return result


def _review_context_models(contexts: dict[str, bytes]) -> dict[str, ScopeEvidence]:
    roots = _cargo_test_roots(contexts)
    shadows = frozenset().union(*(_macro_shadow_names(v.decode("utf-8"))
                                for p, v in contexts.items() if p.endswith(".rs")))
    libraries = frozenset(_library_review_provenance(contexts))
    return {path: _scope_evidence(path, source.decode("utf-8"), crate_root=path in roots,
                                  macro_shadows=shadows, libraries=libraries, contexts=contexts)
            for path, source in contexts.items() if path.endswith(".rs")}


def review_scope_metadata(contexts: dict[str, bytes], path: str, line: int) -> dict:
    """Pure metadata API: no filesystem/Git/scanner, records or approvals.

    Supply exact indexed source/context bytes. Results identify source enclosures
    and bound syntax premises only. The normal guard must still verify staged
    regular entries, hashes, scope origins, exact native IDs and accounting.
    """
    _review_path(path)
    if path not in contexts or type(line) is not int or line < 1:
        raise ReviewError("metadata needs an exact source and positive line")
    models = _review_context_models(contexts)
    model = models[path]
    return {
        "path": path, "line": line,
        "source_sha256": hashlib.sha256(contexts[path]).hexdigest(),
        "context_sha256": {p: hashlib.sha256(v).hexdigest() for p, v in sorted(contexts.items())},
        "enclosures": [
            {"enclosing_function": f.name, "local_cfg_test_only": f.test_only,
             "ordinary_expression": line in f.plain_lines,
             "oracle_expression": line in f.oracle_lines}
            for f in model.functions if line in f.plain_lines or line in f.oracle_lines
        ],
        "documentation_enclosures": [
            {"enclosing_function": f.name, "local_cfg_test_only": f.test_only,
             "plain_outer_rustdoc": True,
             "required_native_rule": "rust.code-quality.tech-debt",
             "required_classification": "detector_false_positive"}
            for f in model.functions if line in f.documentation_lines
        ],
        "required_context_paths": sorted(model.dependencies),
        "external_module_candidates": [list(paths) for paths, _ in model.modules],
        "approval": False,
    }


def _scope_evidence(path: str, source: str, *, crate_root: bool = False,
                    macro_shadows: frozenset[str] = frozenset(),
                    libraries: frozenset[str] = frozenset(),
                    contexts: dict[str, bytes] | None = None) -> ScopeEvidence:
    """Finite lexical scope evidence, NOT semantic approval or macro expansion.

    Bodies/closures/helpers are eligible only with an exact individual record.
    Unknown attributes/items/macros are opaque. Standard oracle input requires
    intentional_test_oracle; known expression macros confer no approval either.
    Actual Drop impls and nested item/unsafe bodies never borrow outer scope.
    A mere mention of Drop/helper types is not a destructor implementation.
    """
    comments: dict[int, bool] = {}
    tokens = _review_tokens(source, comments=comments)
    if tokens is None:
        raise ReviewError(f"unsupported/unterminated review source: {path}")
    values = [t[0].removeprefix("r#") for t in tokens]
    pairs: dict[int, int] = {}
    stack: list[int] = []
    for i, value in enumerate(values):
        if value in ("(", "[", "{"):
            stack.append(i)
        elif value in (")", "]", "}"):
            if not stack or values[stack[-1]] != {")": "(", "]": "[", "}": "{"}[value]:
                raise ReviewError(f"unbalanced review source: {path}")
            pairs[stack.pop()] = i
    if stack:
        raise ReviewError(f"unbalanced review source: {path}")
    functions: list[ReviewFunction] = []
    modules: list[tuple[tuple[str, ...], bool]] = []
    line_tokens: dict[int, set[int]] = {}
    for i, (_, first, last) in enumerate(tokens):
        for line in range(first, last + 1):
            line_tokens.setdefault(line, set()).add(i)
    shadowed = set(macro_shadows) | _macro_shadow_names(source)
    contexts = {} if contexts is None else contexts
    dependencies: set[str] = set()
    literal_tokens = _review_tokens(source, literal_text=True)
    source_lines = source.split("\n")
    outer_doc_lines = {line for line, outer in comments.items() if outer}

    def documentation_lines(item_start: int, fn_start: int) -> set[int]:
        """Only contiguous plain outer docs before this exact known item.

        Comment provenance comes from the lexer, never a search in opaque text.
        Blank separation, interleaved/doc attributes and code/complex Markdown
        are deliberately unsupported. No expression lines are added.
        """
        first = tokens[item_start][1]
        if ("doc" in shadowed or "doc" in values[item_start:fn_start]
                or any(line in outer_doc_lines for line in range(first, tokens[fn_start][1] + 1))):
            return set()
        attached: set[int] = set()
        line = first - 1
        while line in outer_doc_lines:
            match = re.fullmatch(r"[ \t]*///(?!/)(.*)", source_lines[line - 1])
            if match is None or line in line_tokens:
                return set()
            content = match.group(1).removeprefix(" ")
            if (not content or content[0].isspace() or "\t" in content
                    or "```" in content or "~~~" in content or content.count("`") % 2
                    or "<" in content or ">" in content or content.startswith(("#", "- ", "* ", "+ "))):
                return set()
            attached.add(line)
            line -= 1
        # Rustdoc can concatenate across other trivia. Never call a final prose
        # fragment inert when an earlier, unsupported doc could open code mode.
        previous = tokens[item_start - 1][2] if item_start else 1
        if any(line not in attached for line in range(previous, tokens[fn_start][1] + 1)
               if line in comments):
            return set()
        return attached


    def attrs_at(i: int, end: int, inner: bool = False):
        attrs: list[tuple[str, ...]] = []
        paths: list[str] = []
        while i + 1 < end and values[i] == "#":
            begin = i
            j = i + 1
            if values[j] == "!":
                if not inner:
                    break
                j += 1
            elif inner:
                break
            if j >= end or values[j] != "[":
                raise ReviewError("malformed review scope attribute")
            close = pairs[j]
            attr = tuple(values[j + 1:close])
            attrs.append(attr)
            if attr[:2] == ("path", "="):
                # Restrict literal path decoding to a standalone ordinary
                # attribute, not a regex search through opaque literal input.
                text = "\n".join(source.splitlines()[tokens[begin][1] - 1:tokens[close][2]])
                match = re.fullmatch(r'\s*#\s*\[\s*path\s*=\s*("(?:[^"\\]|\\.)*")\s*\]\s*', text)
                if match is None:
                    raise ReviewError("unsupported/ambiguous path attribute")
                import tomllib
                paths.append(tomllib.loads("value = " + match.group(1))["value"])
            i = close + 1
        known = all(a and (_inert_review_attribute(a, shadowed) or (
            "".join(a) in libraries and a in {("async_trait",), ("async_trait", ":", ":", "async_trait")}
            and "async_trait" not in shadowed
        )) for a in attrs)
        if any(a and a[0] == "async_trait" for a in attrs):
            dependencies.update({"Cargo.toml", "Cargo.lock"})
        guarded = any(a == ("cfg", "(", "test", ")") for a in attrs)
        for attr in attrs:
            if attr[:4] == ("cfg", "(", "all", "(") and attr[-2:] == (")", ")"):
                level, argument = 0, []
                for value in (*attr[4:-2], ","):
                    if value == "," and level == 0:
                        guarded = guarded or argument == ["test"]
                        argument = []
                    else:
                        level += (value == "(") - (value == ")")
                        argument.append(value)
        return i, known, guarded, paths

    def boundary(i: int, end: int) -> int:
        while i < end and values[i] not in ("{", ";"):
            if values[i] in ("(", "["):
                i = pairs[i] + 1
            else:
                i += 1
        return i

    def body_lines(opening: int, closing: int, guarded: bool, directory: Path,
                   parent: str, depth: int) -> tuple[set[int], set[int]]:
        plain = set(range(opening + 1, closing))
        oracle = set(plain)
        i = opening + 1
        while i < closing:
            value = values[i]
            if value in {"fn", "impl", "trait", "mod", "extern", "struct", "enum",
                         "union", "macro_rules", "macro", "unsafe", "#"}:
                stop = boundary(i, closing)
                if stop < closing and values[stop] == "{":
                    stop = pairs[stop]
                else:
                    stop = min(stop, closing - 1)
                if value in {"fn", "impl", "#"}:
                    # Visit actual nested source items, never macro input or
                    # unsafe bodies; Drop impl exclusion remains in items().
                    items(i, stop + 1, guarded, directory, parent, depth + 1)
                plain.difference_update(range(i, stop + 1))
                oracle.difference_update(range(i, stop + 1))
                i = stop + 1
                continue
            if value == "!" and i + 1 < closing and values[i + 1] in ("(", "[", "{"):
                start = i - 1
                while start >= opening + 3 and values[start - 2:start] == [":", ":"]:
                    start -= 3
                name = "".join(values[start:i])
                unqualified = values[i - 1]
                qualified = any(
                    name == f"{namespace}::{unqualified}" and namespace not in shadowed
                    for namespace in ("std", "core")
                )
                known = unqualified in ORACLE_MACROS | EXPRESSION_MACROS and (
                    qualified or name == unqualified and unqualified not in shadowed
                )
                if name in libraries and name.split("::")[0] not in shadowed:
                    known = True
                    dependencies.update({"Cargo.toml", "Cargo.lock"})
                if unqualified == "include_str" and known:
                    import posixpath
                    dependencies.add("Cargo.toml") if crate_root else None
                    try:
                        if pairs[i + 1] != i + 3 or literal_tokens is None:
                            raise ValueError("include_str requires one literal")
                        literal = json.loads(literal_tokens[i + 2][0])
                        if not isinstance(literal, str) or literal.startswith("/"):
                            raise ValueError("include path must be relative")
                        premise = _review_path(posixpath.normpath((Path(path).parent / literal).as_posix()))
                        dependencies.add(premise)
                        known = premise in contexts
                    except (ValueError, TypeError):
                        known = False
                region = set(range(start, pairs[i + 1] + 1))
                if not known:
                    plain.difference_update(region)
                    oracle.difference_update(region)
                    i = pairs[i + 1] + 1
                    continue
                if unqualified in ORACLE_MACROS:
                    plain.difference_update(region)
            i += 1
        to_lines = lambda allowed: {line for line, indexes in line_tokens.items()
                                    if indexes and indexes <= allowed}
        return to_lines(plain), to_lines(oracle)

    def items(start: int, end: int, guarded: bool, directory: Path,
              owner: str = "", depth: int = 0) -> None:
        if depth > 32:
            raise ReviewError("review scope nesting exceeds finite limit")
        i, inner_known, inner_test, _ = attrs_at(start, end, inner=True)
        if not inner_known:
            return
        guarded = guarded or inner_test
        while i < end:
            item_start = i
            i, known, item_test, paths = attrs_at(i, end)
            if i >= end:
                break
            guarded_item = guarded or item_test
            j = i
            if values[j] == "pub":
                j += 1
                if j < end and values[j] == "(":
                    j = pairs[j] + 1
            while j < end and values[j] in {"async", "const", "default"}:
                j += 1
            stop = boundary(j, end)
            if stop >= end:
                break
            close = pairs[stop] if values[stop] == "{" else stop
            if known and j + 1 < stop and values[j] == "mod":
                name = values[j + 1]
                if values[stop] == "{":
                    items(stop + 1, close, guarded_item, directory / name, depth=depth + 1)
                elif paths:
                    if len(paths) != 1:
                        raise ReviewError("duplicate explicit module paths")
                    target = ((file.parent if depth == 0 else directory) / paths[0]).as_posix()
                    _review_path(target)
                    modules.append(((target,), guarded_item))
                else:
                    modules.append((((directory / (name + ".rs")).as_posix(),
                                     (directory / name / "mod.rs").as_posix()), guarded_item))
            elif known and j < stop and values[j] == "impl" and values[stop] == "{":
                header = values[j + 1:stop]
                if "for" not in header or "Drop" not in header[:header.index("for")]:
                    if "for" in header:
                        header = header[header.index("for") + 1:]
                    elif header and header[0] == "<":
                        level, k = 1, 1
                        while k < len(header) and level:
                            level += (header[k] == "<") - (header[k] == ">")
                            k += 1
                        header = header[k:]
                    if header and re.fullmatch(r"[A-Za-z_]\w*", header[0]):
                        items(stop + 1, close, guarded_item, directory, header[0], depth + 1)
            elif known and j + 1 < stop and values[j] == "fn" and values[stop] == "{":
                # Exclude methods named drop even when the trait was imported
                # under an alias. Calls to drop(guard) and outer test functions
                # are not declarations and do not inherit this exclusion.
                # Parameter/return macros or attributes remain opaque.
                if (not (owner and values[j + 1] == "drop")
                        and not {"!", "#", "unsafe"}.intersection(values[j + 2:stop])):
                    name = (owner + "::" if owner else "") + values[j + 1]
                    plain, oracle = body_lines(stop, close, guarded_item, directory, name, depth)
                    functions.append(ReviewFunction(name, guarded_item, plain, oracle,
                                                    documentation_lines(item_start, j)))
            i = close + 1

    file = Path(path)
    directory = file.parent if crate_root or file.name in {"mod.rs", "lib.rs", "main.rs"} else file.with_suffix("")
    items(0, len(values), False, directory)
    return ScopeEvidence(functions, modules, dependencies)


def _test_origin_paths(root: Path, contexts: dict[str, bytes],
                       models: dict[str, ScopeEvidence]) -> set[str]:
    """Resolve only individually bound Cargo/test-module premises.

    This is not Cargo metadata execution or a crate-wide semantic compiler.
    Reviewers must bind every relevant inclusion/caller premise themselves.
    """
    origins = _cargo_test_roots(contexts).intersection(models)
    changed = True
    while changed:
        changed = False
        for path, model in models.items():
            for candidates, test_only in model.modules:
                present = [p for p in candidates if _index_blob(root, p) is not None]
                if len(present) > 1:
                    raise ReviewError("ambiguous external module source")
                if len(present) == 1 and present[0] in contexts and (test_only or path in origins):
                    if present[0] not in origins:
                        origins.add(present[0])
                        changed = True
    return origins


def reviewed_findings(
    root: Path, state: IndividualReviews, findings: list[Finding],
    changed_findings: list[Finding], totals: dict[str, int],
    *, required: set[str] | None = None,
) -> set[Finding]:
    """Exact evidence admission, never an automatic semantic finding approval.

    Required native accounting is validated first by the caller. Nonrequired
    INFO unknowns do not become a global completeness assertion.
    """
    verify_review_inputs(root, state)
    if not state.reviews:
        return set()
    required = {"critical", "warning"} if required is None else required
    if any(totals.get(severity) != sum(f.severity == severity for f in findings)
           for severity in required):
        raise ReviewError("review evidence requires fully mapped required severity totals")
    context_cache: dict[tuple[str, ...], tuple[dict[str, ScopeEvidence], set[str]]] = {}
    for finding, record in state.reviews.items():
        if findings.count(finding) != 1 or changed_findings.count(finding) != 1:
            raise ReviewError(f"unknown/ambiguous concrete review identity: {finding}")
        contexts = {path: state.sources[path] for path in record["context_sha256"]}
        context_key = tuple(sorted(contexts))
        if context_key not in context_cache:
            models = _review_context_models(contexts)
            context_cache[context_key] = (models, _test_origin_paths(root, contexts, models))
        bound_models, origins = context_cache[context_key]
        matches = [fn for fn in bound_models[finding.path].functions
                   if fn.name == record["enclosing_function"]
                   and (finding.line in (fn.oracle_lines if record["classification"] == "intentional_test_oracle"
                                         else fn.plain_lines)
                        or (record["classification"] == "detector_false_positive"
                            and finding.rule == "rust.code-quality.tech-debt"
                            and finding.line in fn.documentation_lines))]
        if len(matches) != 1:
            raise ReviewError(f"wrong/opaque/ambiguous enclosing function or destructor: {finding}")
        test_only = matches[0].test_only or finding.path in origins
        if (record["scope"] == "test") != test_only:
            raise ReviewError(f"claimed review scope is not source/context-bound: {finding}")
    verify_review_inputs(root, state)
    return set(state.reviews)



def apply_verified_waivers(
    root: Path, failures: list[Finding]
) -> tuple[list[Finding], list[tuple[Finding, str]]]:
    kept: list[Finding] = []
    waived: list[tuple[Finding, str]] = []
    sources: dict[str, str | None] = {}
    reflow: dict[str, bool] = {}
    for finding in failures:
        # Whole-file, and checked first: if the staged content is exactly
        # rustfmt's output over HEAD's, no finding in it can belong to this
        # diff, whatever rule produced it.
        if finding.path not in reflow:
            reflow[finding.path] = staged_file_is_pure_reflow(root, finding.path)
        if reflow[finding.path]:
            waived.append(
                (finding, "staged content is byte-identical to rustfmt(HEAD) (bd-ubs-delta-vs-fmt-conflict)")
            )
            continue
        if PATH_PUSH_FINDING_RE.search(finding.message):
            if finding.path not in sources:
                sources[finding.path] = staged_file_text(root, finding.path)
            source = sources[finding.path]
            if source is not None and vec_push_false_positive(source, finding.line):
                waived.append((finding, "Vec-like receiver, push is not a filesystem op"))
                continue
        if LOOP_ALLOC_FINDING_RE.search(finding.message):
            if finding.path not in sources:
                sources[finding.path] = staged_file_text(root, finding.path)
            source = sources[finding.path]
            if source is not None and flagged_line_is_loop_free(source, finding.line):
                waived.append((finding, "provably no enclosing loop (bd-ol5j9)"))
                continue
        kept.append(finding)
    return kept, waived


def run_waiver_self_test() -> None:
    vec_source = (
        "pub fn path_like_inputs(inputs: &[String]) -> Vec<String> {\n"
        "    let mut out: Vec<String> = Vec::new();\n"
        "    for raw in inputs {\n"
        "        let path = raw.trim().to_string();\n"
        "        out.push(path);\n"
        "    }\n"
        "    out\n"
        "}\n"
    )
    assert vec_push_false_positive(vec_source, 5)

    inferred_source = "let mut out = vec![];\nout.push(path);\n"
    assert vec_push_false_positive(inferred_source, 2)

    pathbuf_source = (
        "let mut p = base.to_path_buf();\n"
        "p.push(seg);\n"
    )
    assert not vec_push_false_positive(pathbuf_source, 2)

    param_source = (
        "pub fn add(out: &mut Vec<String>, path: String) {\n"
        "    out.push(path);\n"
        "}\n"
    )
    assert not vec_push_false_positive(param_source, 2)

    shadowed_source = (
        "let mut out = Vec::new();\n"
        "let out = std::path::PathBuf::from(base);\n"
        "out.push(path);\n"
    )
    assert not vec_push_false_positive(shadowed_source, 3)

    join_source = "let mut p = std::path::PathBuf::new();\np.join(seg);\n"
    assert not vec_push_false_positive(join_source, 2)

    loop_free_source = (
        "impl Reader {\n"
        "    async fn fetch(&self) -> Result<Usage, Error> {\n"
        "        let url = format!(\"{}/credits\", self.base);\n"
        "        Ok(Usage {\n"
        "            provider: \"x\".to_string(),\n"
        "        })\n"
        "    }\n"
        "}\n"
    )
    assert flagged_line_is_loop_free(loop_free_source, 3), "plain fn body"
    assert flagged_line_is_loop_free(loop_free_source, 5), "struct literal is not a loop"

    looped_source = (
        "fn render(rows: &[Row]) -> Vec<String> {\n"
        "    let mut lines = Vec::new();\n"
        "    for row in rows {\n"
        "        lines.push(format!(\"{row:?}\"));\n"
        "    }\n"
        "    lines\n"
        "}\n"
    )
    assert not flagged_line_is_loop_free(looped_source, 4), "for loop must keep"

    closure_source = (
        "fn tally(rows: &[Row]) {\n"
        "    rows.iter().for_each(|row| {\n"
        "        record(format!(\"{row:?}\"));\n"
        "    });\n"
        "}\n"
    )
    assert not flagged_line_is_loop_free(closure_source, 3), "closure is ambiguous"

    braces_in_strings = (
        "fn fmt() -> String {\n"
        "    let open = \"{\";\n"
        "    format!(\"{open} done\")\n"
        "}\n"
    )
    assert flagged_line_is_loop_free(braces_in_strings, 3), "string braces ignored"

    raw_string_source = (
        "fn f() -> String {\n"
        "    let x = r#\"{\"a\": [1, {\"b\": 2}]}\"#;\n"
        "    format!(\"{x}\")\n"
        "}\n"
    )
    assert flagged_line_is_loop_free(raw_string_source, 3), "raw-string braces ignored"

    unterminated_source = "fn f() { let x = r#\"never closed...\n"
    assert not flagged_line_is_loop_free(unterminated_source, 1), "unterminated raw string bails"

    # Pure-reflow waiver. The negatives matter more than the positive here:
    # this waives every rule for a whole file, so it has to be impossible to
    # get by editing.
    if shutil.which("rustfmt") is not None:
        unformatted = (
            b"fn demo( a : u32 , b : u32 )->u32{\n"
            b"let  c = a +b ;\n"
            b"    c\n"
            b"}\n"
        )
        formatted = subprocess.run(
            ["rustfmt", "--edition", "2024", "--emit", "stdout", "--quiet"],
            input=unformatted,
            capture_output=True,
            timeout=120,
            check=False,
        )
        assert formatted.returncode == 0, "self-test fixture must be formattable"
        reflowed = formatted.stdout
        assert content_is_pure_rustfmt(unformatted, reflowed, "2024"), (
            "rustfmt's own output over the pre-image must be recognised"
        )
        assert not content_is_pure_rustfmt(unformatted, unformatted, "2024"), (
            "an unchanged file has no changed lines to excuse"
        )
        assert not content_is_pure_rustfmt(
            unformatted, reflowed + b"\nfn added() {}\n", "2024"
        ), "reformat-plus-edit must keep every finding"
        assert not content_is_pure_rustfmt(
            unformatted, reflowed.replace(b"a + b", b"a - b"), "2024"
        ), "a one-operator edit inside a reflow must keep every finding"
        assert not content_is_pure_rustfmt(b"fn broken( {\n", b"fn broken() {}\n", "2024"), (
            "unparseable pre-image must keep every finding"
        )

    print("WAIVER SELF-TEST PASS")


def run_parse_self_test() -> None:
    sample = (
        "• Path join/push with untrusted-looking segment\n"
        "  ⚠ Warning (2 found)\n"
        "    Path join/push with untrusted-looking segment\n"
        "    Reject absolute paths and '..' components; canonicalize\n"
        "      /repo/a.rs:5\n"
        "      dest.push(path);\n"
        "      /repo/b.rs:4\n"
        "      out.push(path);\n"
        "Critical: 0\n"
        "Warning: 2\n"
        "Info: 0\n"
    )
    findings, totals = parse_ubs_output(Path("/repo"), sample)
    assert totals == {"critical": 0, "warning": 2, "info": 0}, totals
    assert [f.path for f in findings] == ["a.rs", "b.rs"], findings
    assert all(f.severity == "warning" for f in findings)
    expected = "Path join/push with untrusted-looking segment"
    assert all(f.message == expected for f in findings), findings

    print("PARSE SELF-TEST PASS")


def run(args: list[str], cwd: Path, *, check: bool = True) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        args,
        cwd=cwd,
        check=check,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        encoding="utf-8",
        errors="replace",
    )


def repo_root() -> Path:
    proc = run(["git", "rev-parse", "--show-toplevel"], Path.cwd())
    return Path(proc.stdout.strip()).resolve()


def staged_rust_files(root: Path) -> list[str]:
    proc = run(
        [
            "git",
            "diff",
            "--cached",
            "--name-only",
            "-z",
            "--diff-filter=ACMRT",
            "--",
            "*.rs",
        ],
        root,
    )
    return [item for item in proc.stdout.split("\0") if item]


MANIFEST_BASENAMES = ("Cargo.toml", "Cargo.lock")
MANIFEST_EXCLUDE = "--exclude=" + ",".join(MANIFEST_BASENAMES)


def staged_cargo_manifests(root: Path) -> list[str]:
    """Only files present in the staged snapshot can enter the UBS shadow."""
    proc = run(["git", "diff", "--cached", "--name-only", "-z", "--no-ext-diff",
                "--diff-filter=ACMRT"], root)
    return [path for path in proc.stdout.split("\0")
            if path and Path(path).name in MANIFEST_BASENAMES]


def ubs_scan_command(ubs: str, manifests: list[str]) -> list[str]:
    """The exact native invocation; the manifest exclusion only when staged."""
    command = [ubs, "--staged", "--only=rust", "--format=jsonl", "--all-occurrences", "--ci"]
    if manifests:
        command.append(MANIFEST_EXCLUDE)
    return command + ["."]


def staged_added_lines(root: Path) -> set[tuple[str, int]]:
    proc = run(
        [
            "git",
            "diff",
            "--cached",
            "--unified=0",
            "--no-ext-diff",
            "--",
            "*.rs",
        ],
        root,
    )

    changed: set[tuple[str, int]] = set()
    current_file: str | None = None
    new_line = 0

    for raw_line in proc.stdout.splitlines():
        if raw_line.startswith("+++ "):
            path = raw_line[4:]
            current_file = path[2:] if path.startswith("b/") else None
            continue

        hunk = HUNK_RE.match(raw_line)
        if hunk:
            new_line = int(hunk.group(1))
            continue

        if current_file is None:
            continue

        if raw_line.startswith("+") and not raw_line.startswith("+++"):
            changed.add((current_file, new_line))
            new_line += 1
        elif raw_line.startswith("-") and not raw_line.startswith("---"):
            continue
        elif raw_line.startswith("\\"):
            continue
        else:
            new_line += 1

    return changed


def normalize_path(root: Path, value: str) -> str | None:
    path = Path(value)
    try:
        return path.resolve().relative_to(root).as_posix()
    except ValueError:
        return None


def parse_ubs_output(root: Path, output: str) -> tuple[list[Finding], dict[str, int]]:
    findings: list[Finding] = []
    totals: dict[str, int] = {}
    severity = ""
    message = ""
    locations_seen = False
    rule: str | None = None
    rule_pending = False

    for raw_line in output.splitlines():
        stripped = raw_line.strip()
        summary = SUMMARY_RE.match(stripped)
        if summary:
            totals[summary.group(1).lower()] = int(summary.group(2))
            continue

        if "Critical" in stripped:
            severity = "critical"
            rule = rule if rule_pending else None
            rule_pending = False
            message = ""
            locations_seen = False
            continue
        if "Warning" in stripped:
            severity = "warning"
            rule = rule if rule_pending else None
            rule_pending = False
            message = ""
            locations_seen = False
            continue
        if "Info" in stripped:
            severity = "info"
            rule = rule if rule_pending else None
            rule_pending = False
            message = ""
            locations_seen = False
            continue

        rule_match = re.fullmatch(r"Rule(?: ID)?:\s*(\S+)", stripped)
        if rule_match:
            rule = rule_match.group(1)
            rule_pending = True
        location = UBS_LOCATION_RE.search(raw_line)
        if location and severity:
            rel_path = normalize_path(root, location.group("path"))
            if rel_path is not None:
                # Prefer the description on the SAME line as the location
                # ("file.rs:42:5 – Issue description"); otherwise use the
                # block description captured below, which applies to every
                # location listed under this severity block.
                remainder = re.sub(r"^:\d+", "", raw_line[location.end("line") :].strip())
                remainder = remainder.strip().lstrip("–—-:· ").strip()
                # A bare parenthesized permalink is annotation, not a
                # description; fall back to the block message instead.
                if re.fullmatch(r"\(https?://\S+\)", remainder):
                    remainder = ""

                findings.append(
                    Finding(
                        severity=severity,
                        path=rel_path,
                        line=int(location.group("line")),
                        message=remainder or message,
                        column=int(location.group("column")) if location.group("column") else None,
                        rule=rule,
                    )
                )
            locations_seen = True
            rule_pending = False
            continue

        # The first plain text line after a severity marker is the block's
        # issue description; later pre-location lines are advice. Once
        # locations start, every following text line is a code snippet echo
        # of a flagged line and must never become a finding message
        # (bd-gel2u class 2 — snippets used to leak across files).
        if severity and stripped and not stripped.startswith(("✓", "▓", "─", "╔", "║", "╚", "💡", "•")):
            if not locations_seen and not message:
                message = stripped

    return findings, totals


def incomplete_scan_reason(output: str, returncode: int) -> str | None:
    """Reject UBS outcomes that do not prove a completed requested scan."""
    if returncode not in (0, 1):
        return f"unexpected/incomplete UBS exit status {returncode}"
    for raw_line in output.splitlines():
        line = ANSI_ESCAPE_RE.sub("", raw_line)
        if PARTIAL_SUMMARY_RE.match(line):
            return "UBS reported a partial scan"
        if INCOMPLETE_STATUS_RE.match(line) or INCOMPLETE_SUMMARY_RE.match(line):
            return f"UBS reported an incomplete scan state: {line.strip()}"
    return None


def print_runtime_noise_baseline_note(root: Path, staged_files: list[str]) -> None:
    noisy_files = sorted(set(staged_files).intersection(EXT_RUNTIME_NOISY_FILES))
    if not noisy_files:
        return

    baseline_path = root / EXT_RUNTIME_BASELINE
    try:
        baseline = json.loads(baseline_path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as err:
        print(
            f"UBS runtime noise baseline unavailable at {EXT_RUNTIME_BASELINE}: {err}",
            file=sys.stderr,
        )
        return

    summary = baseline.get("raw_ubs_summary", {})
    classification_totals = baseline.get("classification_totals", {})
    print(
        "UBS runtime noise baseline: "
        f"{', '.join(noisy_files)} has classified whole-file baseline totals "
        f"critical={summary.get('critical', '?')} "
        f"warning={summary.get('warning', '?')} "
        f"info={summary.get('info', '?')}."
    )
    print(
        "UBS runtime noise baseline: changed-line critical/warning findings still fail; "
        f"classified critical={classification_totals.get('critical_classified', '?')} "
        f"warning={classification_totals.get('warning_classified', '?')} "
        f"({EXT_RUNTIME_BASELINE})."
    )


def hook_command_lines(hook_text: str) -> list[tuple[int, str]]:
    lines: list[tuple[int, str]] = []
    for line_number, raw_line in enumerate(hook_text.splitlines(), start=1):
        stripped = raw_line.strip()
        if not stripped or stripped.startswith("#"):
            continue
        if (
            "--staged" in stripped
            or "--fail-on-warning" in stripped
            or "check_ubs_staged_delta.py" in stripped
            or HOOK_SCAN_COMMAND_RE.search(stripped)
        ):
            lines.append((line_number, stripped))
    return lines


def build_precommit_hook_audit(
    root: Path,
    *,
    hook_exists: bool,
    hook_executable: bool,
    hook_text: str,
) -> dict[str, object]:
    command_lines = hook_command_lines(hook_text)
    uses_staged_ubs = any(
        "--staged" in line and "--only=rust" in line
        for _, line in command_lines
    )
    uses_delta_gate = any(
        "scripts/check_ubs_staged_delta.py" in line
        for _, line in command_lines
    )
    uses_fail_on_warning = any("--fail-on-warning" in line for _, line in command_lines)
    uses_repo_root_scan = any(
        HOOK_SCAN_COMMAND_RE.search(line) and "--staged" not in line
        for _, line in command_lines
    )

    findings: list[HookFinding] = []
    if hook_exists:
        if uses_repo_root_scan:
            findings.append(
                HookFinding(
                    severity="fail",
                    code="repo_wide_ubs_scan",
                    detail=(
                        "pre-commit hook invokes UBS against `.` without `--staged`, "
                        "which can stall or fail on unrelated whole-repo findings"
                    ),
                )
            )
        if uses_fail_on_warning and not uses_staged_ubs:
            findings.append(
                HookFinding(
                    severity="fail",
                    code="repo_wide_fail_on_warning",
                    detail=(
                        "pre-commit hook uses `--fail-on-warning` without the staged-only "
                        "UBS contract"
                    ),
                )
            )
        if not uses_staged_ubs and not uses_delta_gate:
            findings.append(
                HookFinding(
                    severity="fail",
                    code="missing_staged_ubs_gate",
                    detail=(
                        "pre-commit hook does not invoke the staged UBS command or the "
                        "changed-line delta gate"
                    ),
                )
            )

    if any(finding.severity == "fail" for finding in findings):
        status = "action_required"
    elif not hook_exists:
        status = "not_installed"
    else:
        status = "ready"

    hook_path = root / ".git/hooks/pre-commit"
    return {
        "schema": PRECOMMIT_HOOK_AUDIT_SCHEMA,
        "status": status,
        "policy": "read_only_no_hook_mutation",
        "hook_path": hook_path.relative_to(root).as_posix(),
        "hook_exists": hook_exists,
        "hook_executable": hook_executable,
        "expected_commands": list(EXPECTED_HOOK_COMMANDS),
        "observed": {
            "uses_staged_ubs": uses_staged_ubs,
            "uses_delta_gate": uses_delta_gate,
            "uses_fail_on_warning": uses_fail_on_warning,
            "uses_repo_root_scan": uses_repo_root_scan,
            "command_lines": [
                {"line": line_number, "text": line}
                for line_number, line in command_lines
            ],
        },
        "findings": [finding.to_json() for finding in findings],
        "recommended_operator_action": (
            "Update the local pre-commit hook to run `ubs --staged --only=rust .` "
            "or `python3 scripts/check_ubs_staged_delta.py`; do not treat a "
            "repo-wide `ubs . --fail-on-warning` hook as the required staged gate."
        ),
    }


def audit_precommit_hook(root: Path) -> dict[str, object]:
    hook_path = root / ".git/hooks/pre-commit"
    try:
        hook_text = hook_path.read_text(encoding="utf-8")
    except FileNotFoundError:
        return build_precommit_hook_audit(
            root,
            hook_exists=False,
            hook_executable=False,
            hook_text="",
        )
    except OSError as err:
        return {
            "schema": PRECOMMIT_HOOK_AUDIT_SCHEMA,
            "status": "action_required",
            "policy": "read_only_no_hook_mutation",
            "hook_path": hook_path.relative_to(root).as_posix(),
            "hook_exists": True,
            "hook_executable": hook_path.is_file() and os.access(hook_path, os.X_OK),
            "expected_commands": list(EXPECTED_HOOK_COMMANDS),
            "observed": {},
            "findings": [
                HookFinding(
                    severity="fail",
                    code="hook_unreadable",
                    detail=f"failed to read pre-commit hook: {err}",
                ).to_json()
            ],
            "recommended_operator_action": (
                "Inspect the local pre-commit hook permissions and rerun this audit."
            ),
        }

    return build_precommit_hook_audit(
        root,
        hook_exists=True,
        hook_executable=os.access(hook_path, os.X_OK),
        hook_text=hook_text,
    )


def print_precommit_hook_audit(report: dict[str, object]) -> None:
    print(f"UBS pre-commit hook audit: {report['status']}")
    print(f"  hook: {report['hook_path']}")
    observed = report.get("observed", {})
    if isinstance(observed, dict):
        print(
            "  observed: "
            f"staged_ubs={observed.get('uses_staged_ubs')} "
            f"delta_gate={observed.get('uses_delta_gate')} "
            f"repo_root_scan={observed.get('uses_repo_root_scan')} "
            f"fail_on_warning={observed.get('uses_fail_on_warning')}"
        )
    for finding in report.get("findings", []):
        if isinstance(finding, dict):
            print(
                f"  {finding.get('severity')}: "
                f"{finding.get('code')} - {finding.get('detail')}"
            )
    print(f"  next: {report['recommended_operator_action']}")


def run_precommit_hook_self_test() -> int:
    root = Path("/repo")

    missing = build_precommit_hook_audit(
        root,
        hook_exists=False,
        hook_executable=False,
        hook_text="",
    )
    assert missing["status"] == "not_installed"

    staged = build_precommit_hook_audit(
        root,
        hook_exists=True,
        hook_executable=True,
        hook_text="#!/bin/sh\nubs --staged --only=rust .\n",
    )
    assert staged["status"] == "ready"
    assert not staged["findings"]

    delta = build_precommit_hook_audit(
        root,
        hook_exists=True,
        hook_executable=True,
        hook_text="#!/bin/sh\npython3 scripts/check_ubs_staged_delta.py\n",
    )
    assert delta["status"] == "ready"
    assert not delta["findings"]

    repo_wide = build_precommit_hook_audit(
        root,
        hook_exists=True,
        hook_executable=True,
        hook_text='#!/bin/sh\nif ! "$UBS_CMD" . --fail-on-warning; then exit 1; fi\n',
    )
    assert repo_wide["status"] == "action_required"
    codes = {
        finding["code"]
        for finding in repo_wide["findings"]
        if isinstance(finding, dict)
    }
    assert "repo_wide_ubs_scan" in codes
    assert "repo_wide_fail_on_warning" in codes
    assert "missing_staged_ubs_gate" in codes

    mixed = build_precommit_hook_audit(
        root,
        hook_exists=True,
        hook_executable=True,
        hook_text=(
            "#!/bin/sh\n"
            "ubs --staged --only=rust .\n"
            'if ! "$UBS_CMD" . --fail-on-warning; then exit 1; fi\n'
        ),
    )
    assert mixed["status"] == "action_required"
    mixed_codes = {
        finding["code"]
        for finding in mixed["findings"]
        if isinstance(finding, dict)
    }
    assert "repo_wide_ubs_scan" in mixed_codes
    assert "missing_staged_ubs_gate" not in mixed_codes

    print("PRE-COMMIT HOOK SELF-TEST PASS")
    return 0


@dataclass
class ScanSnapshot:
    index_pin: bytes
    sources: dict[str, bytes]
    changed: set[tuple[str, int]]


def capture_scan_snapshot(root: Path) -> ScanSnapshot:
    """Capture all scanned staged Rust bytes even when no reviews exist."""
    pin = _index_command(root, "ls-files", "--stage", "-z")
    for entry in pin.split(b"\0"):
        if entry and entry.split(b"\t", 1)[0].split()[-1] != b"0":
            raise ReviewError("unmerged index cannot establish scan identity")
    sources: dict[str, bytes] = {}
    for path in staged_rust_files(root):
        source = _index_blob(root, path)
        if source is None:
            raise ReviewError(f"missing staged scan source: {path}")
        source.decode("utf-8")
        _working_matches(root, path, source)
        sources[path] = source
    snapshot = ScanSnapshot(pin, sources, staged_added_lines(root))
    verify_scan_snapshot(root, snapshot)
    return snapshot


def verify_scan_snapshot(root: Path, snapshot: ScanSnapshot) -> None:
    if _index_command(root, "ls-files", "--stage", "-z") != snapshot.index_pin:
        raise ReviewError("scan index identity drift")
    for path, source in snapshot.sources.items():
        _working_matches(root, path, source)


@dataclass
class NativeScan:
    findings: list[Finding]
    totals: dict[str, int]
    exports: dict[str, dict]
    unknown: dict[tuple[str, str], int]


def _native_keys(value: object, keys: set[str], label: str) -> dict:
    if not isinstance(value, dict) or set(value) != keys:
        raise ReviewError(f"unknown/missing native {label} fields")
    return value


def _native_numbers(value: dict, keys: set[str]) -> None:
    if any(type(value[key]) is not int or value[key] < 0 for key in keys):
        raise ReviewError("native accounting requires nonnegative integers, not booleans")


def decode_native_scan(
    root: Path, snapshot: ScanSnapshot, output: str, returncode: int,
    stderr: str = "",
) -> NativeScan:
    """Finite decoder for the installed native JSONL all-occurrence contract.

    Global completeness is never rewritten. Fully accounted unlocated weights
    can only be considered by the separate required-severity decision below.
    """
    incomplete = incomplete_scan_reason(stderr, returncode)
    if incomplete:
        raise ReviewError(incomplete)
    if not snapshot.sources:
        raise ReviewError("no-analysis scan: no staged Rust sources")
    records: dict[str, list[dict]] = {
        "finding": [], "rule_summary": [], "scanner": [], "totals": [],
    }
    for line in output.splitlines():
        if not line.strip():
            raise ReviewError("blank/non-JSON native record")
        record = json.loads(line, object_pairs_hook=_unique_json_object)
        kind = record.get("type") if isinstance(record, dict) else None
        if not isinstance(kind, str) or kind not in records:
            raise ReviewError("unknown native record type")
        records[kind].append(record)
    if len(records["scanner"]) != 1 or len(records["totals"]) != 1:
        raise ReviewError("native scan requires exactly one scanner and totals record")
    scanner, totals = records["scanner"][0], records["totals"][0]
    common = {"type", "project", "timestamp", "status", "files",
              "critical", "warning", "info", "occurrence_export"}
    _native_keys(scanner, common | {"language", "scanner_timestamp"}, "scanner")
    _native_keys(totals, common | {"failed_modules"}, "totals")
    if (
        scanner["language"] != "rust" or totals["failed_modules"] != []
        or not isinstance(totals["failed_modules"], list)
        or not isinstance(scanner["scanner_timestamp"], str)
        or not scanner["scanner_timestamp"]
    ):
        raise ReviewError("failed/unknown scanner module or missing scanner timestamp")
    severities = {"critical", "warning", "info"}
    for meta in (scanner, totals):
        _native_numbers(meta, severities | {"files"})
        if (
            meta["status"] != "ok" or meta["project"] != str(root)
            or not isinstance(meta["timestamp"], str) or not meta["timestamp"]
            or meta["files"] != len(snapshot.sources)
        ):
            raise ReviewError("native status/project/source coverage is not established")
    if any(scanner[key] != totals[key] for key in severities | {"files", "timestamp"}):
        raise ReviewError("conflicting scanner/totals identity or counts")

    def identity(record: dict, *, language: bool = True) -> None:
        if (
            record["project"] != str(root) or record["timestamp"] != totals["timestamp"]
            or (language and record["language"] != "rust")
        ):
            raise ReviewError("mixed native project/module/scan timestamp")

    findings: list[Finding] = []
    ids: set[str] = set()
    emitted: dict[tuple[str, str], int] = {}
    finding_keys = {
        "type", "schema", "language", "project", "timestamp", "rule_id", "category_id",
        "severity", "confidence", "file", "line", "col", "message", "remediation",
        "fix", "fingerprint", "suppressed", "count", "title", "occurrence_id",
        "code", "code_available", "code_truncated",
    }
    for record in records["finding"]:
        _native_keys(record, finding_keys, "finding")
        identity(record)
        if (
            record["schema"] != "ubs.occurrence/1"
            or record["suppressed"] is not False or record["code_available"] is not True
            or record["code_truncated"] is not False
            or type(record["count"]) is not int or record["count"] != 1
        ):
            raise ReviewError("unsupported/suppressed/incomplete native occurrence")
        for key in ("category_id", "confidence", "remediation", "fix", "title", "code"):
            if not isinstance(record[key], str):
                raise ReviewError(f"invalid native {key}")
        if record["title"] != record["message"]:
            raise ReviewError("conflicting native title/message")
        file = record["file"]
        prefix = str(root) + "/"
        if not isinstance(file, str) or not file.startswith(prefix):
            raise ReviewError("native file is outside the indexed project")
        finding = _review_finding({
            "severity": record["severity"], "path": file[len(prefix):],
            "line": record["line"], "column": record["col"], "rule": record["rule_id"],
            "message": record["message"], "fingerprint": record["fingerprint"],
            "occurrence_id": record["occurrence_id"],
        })
        if not finding.rule.startswith(record["category_id"] + "."):
            raise ReviewError("conflicting native rule/category")
        if finding.occurrence_id in ids:
            raise ReviewError("duplicate native occurrence_id")
        ids.add(finding.occurrence_id)
        source = snapshot.sources.get(finding.path)
        if source is None:
            raise ReviewError("native occurrence is not in requested staged sources")
        lines = source.split(b"\n")
        if finding.line > len(lines):
            raise ReviewError("native line is outside staged source")
        code = lines[finding.line - 1].removesuffix(b"\r")
        if record["code"] != _validate_native_location(finding, code):
            raise ReviewError("native code does not match exact staged source line")
        findings.append(finding)
        pair = (finding.rule, finding.severity)
        emitted[pair] = emitted.get(pair, 0) + 1

    summaries: dict[tuple[str, str], dict] = {}
    summary_keys = {"type", "schema", "project", "timestamp", "language", "rule_id",
                    "severity", "reported", "emitted", "omitted", "unlocated"}
    unknown: dict[tuple[str, str], int] = {}
    for record in records["rule_summary"]:
        _native_keys(record, summary_keys, "rule summary")
        identity(record)
        if (
            record["schema"] != "ubs.occurrence-export/1"
            or not isinstance(record["severity"], str) or record["severity"] not in severities
            or not isinstance(record["rule_id"], str)
            or re.fullmatch(r"rust(?:\.[a-z][a-z0-9-]*)+", record["rule_id"]) is None
        ):
            raise ReviewError("unknown native rule/severity/schema")
        _native_numbers(record, {"reported", "emitted", "omitted", "unlocated"})
        pair = (record["rule_id"], record["severity"])
        if pair in summaries:
            raise ReviewError("duplicate native rule/severity summary")
        if (
            record["reported"] != record["emitted"] + record["omitted"]
            or record["omitted"] != record["unlocated"]
            or record["emitted"] != emitted.get(pair, 0)
        ):
            raise ReviewError("native per-rule occurrence accounting mismatch")
        summaries[pair] = record
        if record["omitted"]:
            unknown[pair] = record["omitted"]
    if not set(emitted) <= set(summaries):
        raise ReviewError("emitted native rule lacks required summary")

    exports = {}
    export_numbers = {"limit", "reported", "accounted", "emitted", "omitted",
                      "unlocated", "code_unavailable", "code_truncated"}
    export_flags = {"complete", "analysis_complete", "locations_complete", "truncated"}
    count_keys = {"reported", "accounted", "emitted", "omitted"}
    for kind, meta in (("scanner", scanner), ("totals", totals)):
        export = _native_keys(
            meta["occurrence_export"],
            export_numbers | export_flags | {"schema", "reasons", "counts"}, "export",
        )
        _native_numbers(export, export_numbers)
        if (
            export["schema"] != "ubs.occurrence-export/1"
            or any(type(export[key]) is not bool for key in export_flags)
            or export["analysis_complete"] is not True or export["truncated"] is not False
            or export["limit"] < 1 or export["emitted"] > export["limit"]
            or export["code_unavailable"] != 0 or export["code_truncated"] != 0
        ):
            raise ReviewError("partial/no-analysis/truncated/unsupported native export")
        counts = _native_keys(export["counts"], severities, "severity counts")
        for severity in severities:
            count = _native_keys(counts[severity], count_keys, "severity accounting")
            _native_numbers(count, count_keys)
            rules = [v for (_, sev), v in summaries.items() if sev == severity]
            if (
                count["reported"] != meta[severity]
                or count["reported"] != count["accounted"]
                or count["reported"] != count["emitted"] + count["omitted"]
                or any(count[key] != sum(rule[key] for rule in rules)
                       for key in ("reported", "emitted", "omitted"))
            ):
                raise ReviewError("native severity accounting is missing/conflicting")
        if (
            any(export[key] != sum(counts[sev][key] for sev in severities)
                for key in count_keys)
            or export["unlocated"] != sum(unknown.values())
            or export["omitted"] != export["unlocated"]
            or export["locations_complete"] != (export["unlocated"] == 0)
            or export["complete"] != (export["omitted"] == 0)
        ):
            raise ReviewError("conflicting native global/required accounting")
        reasons = export["reasons"]
        expected = {"unlocated_occurrences"} if export["omitted"] else set()
        if kind == "totals" and export["omitted"]:
            expected.add("scanner_locations_incomplete")
        if (
            not isinstance(reasons, list) or any(not isinstance(x, str) for x in reasons)
            or len(reasons) != len(set(reasons)) or set(reasons) != expected
        ):
            raise ReviewError("unaccounted/unknown native export omissions")
        exports[kind] = export
    if any(exports["scanner"][key] != exports["totals"][key]
           for key in (export_numbers | export_flags | {"counts"})):
        raise ReviewError("conflicting scanner/totals exports")
    if returncode == 1 and exports["totals"]["reported"] == 0:
        raise ReviewError("finding-only exit without any reported findings")
    return NativeScan(findings, {s: totals[s] for s in severities}, exports, unknown)


def require_native_evidence(scan: NativeScan, required: set[str]) -> None:
    unknown = [(rule, severity, count) for (rule, severity), count in scan.unknown.items()
               if severity in required]
    if unknown:
        detail = "; ".join(f"{rule}/{severity}: weight={count}" for rule, severity, count in unknown)
        raise ReviewError(f"required native evidence UNKNOWN total={sum(x[2] for x in unknown)}: {detail}")


def native_waiver_projection(finding: Finding) -> Finding:
    """Preserve the installed text adapter's observed classifier input.

    Native diagnostic messages are identity, not new regex-waiver authority.
    Retained text locations carry an inline rule tag and ANSI reset. Do not
    silently activate previously unmatched classes by feeding richer messages.
    """
    return Finding(finding.severity, finding.path, finding.line,
                   f"[rule:{finding.rule}]\x1b[0m", finding.column)


def apply_native_verified_waivers(
    root: Path, findings: list[Finding],
) -> tuple[list[Finding], list[tuple[Finding, str]]]:
    projections = [native_waiver_projection(finding) for finding in findings]
    # Object identity preserves all distinct native rows, even equal projections.
    originals = {id(projected): native for projected, native in zip(projections, findings)}
    kept, waived = apply_verified_waivers(root, projections)
    return ([originals[id(projected)] for projected in kept],
            [(originals[id(projected)], reason) for projected, reason in waived])



def process_ubs_result(
    root: Path,
    files: list[str],
    changed: set[tuple[str, int]],
    proc: subprocess.CompletedProcess[str],
    args: argparse.Namespace,
) -> int:
    """Apply delta/adjudication only after native accounting and source checks."""
    required = {"critical", "warning"}
    if args.fail_on_info:
        required.add("info")
    try:
        snapshot = getattr(args, "scan_snapshot", None)
        if snapshot is None:
            raise ReviewError("pre-scanner source/index snapshot is required")
        verify_scan_snapshot(root, snapshot)
        if files != list(snapshot.sources) or changed != snapshot.changed:
            raise ReviewError("scan request differs from captured staged identity")
        scan = decode_native_scan(root, snapshot, proc.stdout, proc.returncode, proc.stderr or "")
        require_native_evidence(scan, required)
        findings, totals = scan.findings, scan.totals
        changed_findings = [f for f in findings if (f.path, f.line) in changed]
        state = getattr(args, "individual_reviews", None)
        if state is None:
            state = load_individual_reviews(root)
        reviewed = reviewed_findings(
            root, state, findings, changed_findings, totals, required=required,
        )
        failures = [f for f in changed_findings if f.severity in required]
        failures, waived = apply_native_verified_waivers(root, failures)
        failures = [f for f in failures if f not in reviewed]
        verify_scan_snapshot(root, snapshot)
        verify_review_inputs(root, state)
    except (ReviewError, OSError, UnicodeError, json.JSONDecodeError) as error:
        print(f"UBS native evidence/reviews rejected: {error}.", file=sys.stderr)
        if args.print_ubs_output:
            print(proc.stdout)
            print(proc.stderr or "", file=sys.stderr)
        return proc.returncode if proc.returncode > 1 else 1

    print("UBS native evidence: " + json.dumps({
        "required_severities": sorted(required), "required_evidence_complete": True,
        "global_inventory_complete": scan.exports["totals"]["complete"],
        "global_locations_complete": scan.exports["totals"]["locations_complete"],
        "INFO_UNKNOWN": sum(count for (_, sev), count in scan.unknown.items() if sev == "info"),
    }, sort_keys=True))
    for (rule, severity), count in sorted(scan.unknown.items()):
        print(f"UBS nonrequired evidence UNKNOWN: {rule}/{severity}, weight={count}, location unknown")
    waived_findings = {finding for finding, _ in waived}
    remaining = [f for f in changed_findings if f not in waived_findings and f not in reviewed]
    print(f"UBS staged delta: {len(files)} staged Rust file(s), {len(changed)} changed line(s), "
          f"{len(findings)} native occurrence(s), {len(remaining)} unadjudicated changed occurrence(s).")
    print("UBS staged totals: " + json.dumps(totals, sort_keys=True))
    print("UBS individual review records: " + json.dumps({
        "active": len(state.reviews), "dormant": state.dormant_count,
        "admitted": len(reviewed),
    }, sort_keys=True))
    for finding in sorted(reviewed, key=lambda f: f.occurrence_id):
        print("UBS individually reviewed finding: " + json.dumps(state.reviews[finding], sort_keys=True))
    for finding, reason in waived:
        print(f"UBS existing verified waiver: {finding.occurrence_id}: {reason}")
    if failures:
        print("UBS staged delta failed on required changed-line findings:", file=sys.stderr)
        for finding in failures:
            print(f" - {finding.severity}: {finding.path}:{finding.line}:{finding.column} "
                  f"{finding.rule} {finding.occurrence_id} - {finding.message}", file=sys.stderr)
        if args.print_ubs_output:
            print(proc.stdout)
        return 1
    print_runtime_noise_baseline_note(root, files)
    print("UBS staged delta passed: no unadjudicated required findings on staged changed lines.")
    if args.print_ubs_output:
        print(proc.stdout)
    return 0




def run_individual_review_self_test() -> None:
    """Synthetic approvals only: memory fixtures and an independent Git index."""
    import tempfile
    from contextlib import redirect_stderr, redirect_stdout
    from io import StringIO
    from unittest.mock import patch

    count = 0

    def check(label: str, condition: bool) -> None:
        nonlocal count
        assert condition, label
        count += 1
        print(f"INDIVIDUAL REVIEW CHECK {count}: {label}: PASS")

    body = "#[cfg(test)]\nmod checks {\n    #[test]\n    fn sample() {\n        risky();\n    }\n}\n"
    check("exact cfg(test) inline body", 5 in proven_test_body_lines(body))
    for label, source in {
        "nested ordinary blocks": body.replace("risky();", "if true { risky(); }"),
        "nested inline module": body.replace("    #[test]", "    mod inner {\n    #[test]").replace("\n}\n", "\n}\n}\n"),
        "nested block comments": body.replace("risky();", "/* outer /* } */ } */ risky();"),
        "opaque raw byte literal": body.replace("risky();", 'let s = br##" } #[cfg(test)] {"##;'),
        "escaped char": body.replace("risky();", r"let c = '\u{7d}';"),
    }.items():
        check(label, bool(proven_test_body_lines(source)))
    for label, source in {
        "test-like production path/name": "fn test_production() {\n risky();\n}\n",
        "standalone test attribute is not proof": "#[test]\nfn sample() {\n risky();\n}\n",
        "comment-forged scope": "// #[cfg(test)] mod tests {\nfn prod() {\n risky();\n}\n// }\n",
        "string-forged scope": 'const S: &str = "#[cfg(test)] mod tests {";\nfn prod() {\n risky();\n}\n',
        "raw string-forged scope": 'const S: &str = r#"#[cfg(test)] mod tests {"#;\nfn prod() {\n risky();\n}\n',
        "nested comment-forged scope": "/* /* */ #[cfg(test)] mod tests { */\nfn prod() {\n risky();\n}\n",
        "Drop inside test module": "#[cfg(test)]\nmod tests {\nimpl Drop for X {\n fn drop(&mut self) {\n risky();\n }\n}\n}\n",
        "destructor named drop": body.replace("sample()", "drop()"),
        "raw identifier destructor": body.replace("sample()", "r#drop()"),
        "unknown inner module attribute": body.replace("mod checks {", "mod checks {\n#![custom]\nfn first() {}"),
        "macro input cannot excuse generated destructor": body.replace("risky();", "emit_destructor!(risky());"),
        "nested Drop in test fn": body.replace("risky();", "impl Drop for X { fn drop(&mut self) { risky(); } }"),
        "nested function opaque": body.replace("risky();", "fn inner() { risky(); }"),
        "nested test in production fn": "fn prod() {\n" + body + "}\n",
        "macro wrapper fake scope": "macro_rules! wrapper {\n" + body + "}\n",
        "unknown item attribute": body.replace("#[test]", "#[custom_test]"),
        "unknown return-type macro": body.replace("sample()", "sample() -> custom!"),
        "parameter attributes opaque": body.replace("sample()", "sample(#[custom] value: u8)"),
        "cfg_attr is not exact proof": body.replace("#[cfg(test)]", '#[cfg_attr(feature = "x", cfg(test))]'),
        "cfg(any(test, production))": body.replace("#[cfg(test)]", "#[cfg(any(test, production))]"),
        "unbalanced module": body[:-2],
        "unterminated raw string": body.replace("risky();", 'let s = r#"unterminated;'),
        "unterminated nested comment": body.replace("risky();", "/* /* */"),
        "mixed-scope line": "#[cfg(test)] mod t { fn f() { risky(); } } fn prod() { risky(); }",
    }.items():
        check(label, not proven_test_body_lines(source))
    check("cfg proximity does not cover following production", 9 not in proven_test_body_lines(body + "fn prod() {\n risky();\n}\n"))
    check("exact cfg(test) directly on free function", 3 in proven_test_body_lines("#[cfg(test)]\nfn helper() {\n risky();\n}\n"))
    check("macro elsewhere does not authorize its own input", 5 not in proven_test_body_lines(body.replace("risky();", "custom!(risky());\n        plain();")))
    check("plain test line beside opaque macro stays provable", 6 in proven_test_body_lines(body.replace("risky();", "custom!(risky());\n        plain();")))

    # Refuse alternate inherited Git destinations rather than change environment.
    for key in ("GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_COMMON_DIR",
                "GIT_OBJECT_DIRECTORY", "GIT_ALTERNATE_OBJECT_DIRECTORIES"):
        assert not os.environ.get(key), f"synthetic Git fixture refuses inherited {key}"
    with tempfile.TemporaryDirectory(prefix="pi-ubs-review-self-test-") as temp:
        root = Path(temp).resolve()
        def git(*args):
            return subprocess.run(["git", *args], cwd=root, capture_output=True, check=True).stdout
        def stage(path, text):
            target = root / path
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_text(text, encoding="utf-8")
            git("add", "--", path)
        def digest(path):
            return hashlib.sha256((root / path).read_bytes()).hexdigest()
        def record_for(f, scope="test", function="sample", classification="detector_false_positive", contexts=()):
            # Synthetic fixture only, never an inventory approval generator.
            return {"finding": vars(f), "source_sha256": digest(f.path),
                    "context_sha256": {p: digest(p) for p in (f.path, *contexts)},
                    "scope": scope, "classification": classification, "enclosing_function": function,
                    "reviewer": "synthetic fixture reviewer",
                    "rationale": "Individual proof for this exact synthetic fixture; not a real approval."}
        def stage_document(value):
            stage(REVIEW_PATH, json.dumps(value))
        def rejected(label, action):
            try:
                action()
            except (ReviewError, OSError, UnicodeError, json.JSONDecodeError):
                check(label, True)
            else:
                raise AssertionError(f"{label}: invalid evidence authorized")
        def admit(record):
            f = _review_finding(record["finding"])
            stage_document({"schema": REVIEW_SCHEMA, "reviews": [record]})
            return reviewed_findings(root, load_individual_reviews(root), [f], [f],
                                     {s: int(s == f.severity) for s in ("critical", "warning", "info")})

        git("init", "--quiet")
        stage("src/fixture.rs", body)
        (root / "scripts").mkdir()
        source_path, record_path = root / "src/fixture.rs", root / REVIEW_PATH
        finding = Finding("warning", "src/fixture.rs", 5, "synthetic exact diagnostic", 9,
                          "rust.synthetic.rule", "0" * 16, "sha256:" + "1" * 64)
        identity = dict(vars(finding))
        record = record_for(finding)
        document = {"schema": REVIEW_SCHEMA, "reviews": [record]}
        totals = {"critical": 0, "warning": 1, "info": 0}
        record_path.write_text(json.dumps(document), encoding="utf-8")
        check("unstaged new record cannot authorize", not load_individual_reviews(root).reviews)
        stage_document(document)
        state = load_individual_reviews(root)
        check("indexed exact review authorizes one", reviewed_findings(root, state, [finding], [finding], totals) == {finding})
        for field, value in (("rule", "other.rule"), ("rule", None), ("message", "other"),
                             ("severity", "critical"), ("line", 6), ("column", None),
                             ("path", "src/other.rs"), ("fingerprint", "f" * 16),
                             ("occurrence_id", "sha256:" + "f" * 64)):
            other = Finding(**dict(identity, **{field: value}))
            rejected(f"exact identity mismatch: {field}", lambda f=other: reviewed_findings(root, state, [f], [f], totals))
        for label, fs, ts, req in (
            ("duplicate scanner identity", [finding, finding], dict(totals, warning=2), None),
            ("unmapped required warning", [finding], dict(totals, warning=2), None),
            ("strict four unlocated INFO", [finding], dict(totals, info=4), {"critical", "warning", "info"}),
            ("missing summary", [finding], {}, None)):
            rejected(label, lambda fs=fs, ts=ts, req=req: reviewed_findings(root, state, fs, fs, ts, required=req))
        source_path.write_bytes(body.encode() + b"\n")
        rejected("working source drift", lambda: load_individual_reviews(root))
        source_path.write_bytes(body.encode())
        record_path.write_text(json.dumps(dict(document, reviews=[])), encoding="utf-8")
        rejected("working review drift", lambda: load_individual_reviews(root))
        stage_document(document)
        stage("src/fixture.rs", body + "\n")
        rejected("staged source invalidates hash", lambda: load_individual_reviews(root))
        rejected("mid-scan index drift", lambda: verify_review_inputs(root, state))
        stage("src/fixture.rs", body)
        bad_records = [("unknown field", dict(record, blanket=True)),
                       ("missing rationale", {k: v for k, v in record.items() if k != "rationale"})]
        for key in ("reviewer", "rationale", "enclosing_function"):
            bad_records.append(("blank " + key, dict(record, **{key: " "})))
        for label, updates in (
            ("bad hash", {"source_sha256": "*"}), ("empty contexts", {"context_sha256": {}}),
            ("bad context hash", {"context_sha256": {"src/fixture.rs": "*"}}),
            ("unknown scope", {"scope": "test_like"}), ("unknown class type", {"classification": []}),
            ("unresolved", {"classification": "unresolved"}), ("real bug", {"classification": "real_bug"}),
            ("accepted risk", {"classification": "accepted_risk"}), ("blanket", {"classification": "all_tests"}),
            ("production oracle", {"scope": "production", "classification": "intentional_test_oracle"})):
            bad_records.append((label, dict(record, **updates)))
        for label, updates in (
            ("boolean line", {"line": True}), ("boolean column", {"column": True}),
            ("outside column", {"column": 99999}), ("missing source", {"path": "src/missing.rs"}),
            ("unknown severity", {"severity": "error"}), ("blank message", {"message": ""}),
            ("wildcard path", {"path": "src/*.rs"}),
            ("parent traversal", {"path": "../fixture.rs"}), ("unknown native field", {"extra": "x"})):
            bad_records.append((label, dict(record, finding=dict(identity, **updates))))
        for label, bad in bad_records:
            stage_document(dict(document, reviews=[bad]))
            rejected(label, lambda: load_individual_reviews(root))
        stage_document(dict(document, reviews=[dict(record, finding=dict(identity, line=9000))]))
        far_history = load_individual_reviews(root)
        check("nonchanged historical location is dormant, not a byte-location approval",
              not far_history.reviews and far_history.dormant_count == 1
              and set(far_history.sources) == {REVIEW_PATH})
        check("nonchanged historical location never authorizes a current native finding",
              not reviewed_findings(root, far_history, [finding], [finding], totals))
        for label, bad in (("duplicate reviews", dict(document, reviews=[record, record])),
                           ("duplicate occurrence", dict(document, reviews=[record, dict(record, finding=dict(identity, message="other"))])),
                           ("unknown schema", dict(document, schema="other"))):
            stage_document(bad)
            rejected(label, lambda: load_individual_reviews(root))
        stage(REVIEW_PATH, '{"schema":"a","schema":"b","reviews":[]}')
        rejected("duplicate JSON keys", lambda: load_individual_reviews(root))
        at_limit = json.dumps(document).ljust(MAX_REVIEW_BYTES)
        stage(REVIEW_PATH, at_limit)
        check("byte limit inclusive", finding in load_individual_reviews(root).reviews)
        stage(REVIEW_PATH, at_limit + " ")
        rejected("review document over byte limit", lambda: load_individual_reviews(root))
        stage_document(document)
        # Explicit character-column contract on the individual-review path:
        # same bound as decode_native_scan, raw columns/IDs preserved. The
        # contract is exercised at load time; scope admission is untouched.
        unicode_body = body.replace("risky();", "é();")
        stage("src/fixture.rs", unicode_body)
        unicode_first = Finding(**dict(identity, column=9))
        unicode_second = Finding(**dict(identity, column=10, fingerprint="a" * 16,
                                        occurrence_id="sha256:" + "a" * 64))
        unicode_last = Finding(**dict(identity, column=12, fingerprint="b" * 16,
                                      occurrence_id="sha256:" + "b" * 64))
        unicode_record = record_for(unicode_first)
        unicode_identity = dict(vars(unicode_first))
        stage_document({"schema": REVIEW_SCHEMA, "reviews": [
            unicode_record, record_for(unicode_second), record_for(unicode_last)]})
        unicode_state = load_individual_reviews(root)
        check("review path accepts é column 9, ( column 10 and last character 12",
              set(unicode_state.reviews) == {unicode_first, unicode_second, unicode_last})
        for label, bad_column in (("zero column", 0), ("negative column", -1),
                                  ("one past last character", 13),
                                  ("boolean column True", True), ("far-out column", 99999)):
            stage_document({"schema": REVIEW_SCHEMA, "reviews": [dict(
                unicode_record, finding=dict(unicode_identity, column=bad_column))]})
            rejected(f"review path rejects {label}", lambda: load_individual_reviews(root))
        # Byte-offset column past the character length is rejected, not retried.
        # The staged line is the bare comment (no fixture indent) so the slash
        # lands at character 45 exactly as in retained record #349.
        record349_line = ("// \u2191\u2193 move \u00b7 Tab/Enter \u2192 the repository "
                          "docs/ubs-staged-baseline-inventory.json")
        char349 = record349_line.index("docs/") + 5
        byte349 = len(record349_line.encode("utf-8"))
        assert char349 == 45 and len(record349_line) < byte349, (char349, byte349)
        assert record349_line[char349 - 1] == "/"
        stage("src/fixture.rs", body.replace("        risky();", record349_line))
        record349_finding = Finding(**dict(identity, column=char349))
        stage_document({"schema": REVIEW_SCHEMA, "reviews": [record_for(record349_finding)]})
        check("review path accepts record349-shaped character 45",
              bool(load_individual_reviews(root).reviews))
        byte_offset_finding = Finding(**dict(identity, column=byte349))
        stage_document({"schema": REVIEW_SCHEMA, "reviews": [record_for(byte_offset_finding)]})
        rejected("review path rejects byte-offset column past character length",
                 lambda: load_individual_reviews(root))
        source_path.write_bytes(body.encode())
        git("add", "--", "src/fixture.rs")
        stage_document(document)  # restore the original record before reloading state
        state = load_individual_reviews(root)
        text_output = "Warning\nRule: rust.synthetic.rule\n" + f"  {source_path}:5:9 - synthetic exact diagnostic\nCritical: 0\nWarning: 1\nInfo: 0\n"
        legacy = Finding(finding.severity, finding.path, finding.line, finding.message, finding.column, finding.rule)
        check("legacy column/rule", parse_ubs_output(root, text_output) == ([legacy], totals))
        check("legacy rule before severity", parse_ubs_output(root, text_output.replace(
            "Warning\nRule: rust.synthetic.rule", "Rule: rust.synthetic.rule\nWarning"))[0] == [legacy])
        snapshot = capture_scan_snapshot(root)
        output = _self_test_native_jsonl(root, snapshot, [finding])
        info_output = _self_test_native_jsonl(root, snapshot, [finding], ("info", 4))
        neighbor = Finding(**dict(identity, severity="critical", column=10, message="unreviewed bug",
                                 fingerprint="2" * 16, occurrence_id="sha256:" + "2" * 64))
        args = argparse.Namespace(fail_on_info=False, print_ubs_output=False, individual_reviews=state, scan_snapshot=snapshot)
        for label, text, code, expected in (
            ("reviewed native finding", output, 1, 0), ("partial text", output + "Partial: failure\n", 0, 1),
            ("scanner error", output, 2, 2), ("INFO UNKNOWN default", info_output, 1, 0),
            ("duplicate totals", output + output.splitlines()[-1] + "\n", 1, 1),
            ("unknown exact identity", output.replace("synthetic exact diagnostic", "other"), 1, 1),
            ("unreviewed neighbor blocks", _self_test_native_jsonl(root, snapshot, [finding, neighbor]), 1, 1)):
            stdout = StringIO()
            with patch(__name__ + ".apply_verified_waivers", side_effect=lambda _r, fs: (fs, [])), redirect_stdout(stdout), redirect_stderr(StringIO()):
                result = process_ubs_result(root, list(snapshot.sources), snapshot.changed,
                                           subprocess.CompletedProcess(["synthetic"], code, text, ""), args)
            check(label, result == expected)
            if label == "INFO UNKNOWN default":
                check("four UNKNOWN/global false output", '"INFO_UNKNOWN": 4' in stdout.getvalue()
                      and '"global_inventory_complete": false' in stdout.getvalue())
        args.fail_on_info = True
        with patch(__name__ + ".apply_verified_waivers", side_effect=lambda _r, fs: (fs, [])), redirect_stdout(StringIO()), redirect_stderr(StringIO()):
            result = process_ubs_result(root, list(snapshot.sources), snapshot.changed,
                                        subprocess.CompletedProcess(["synthetic"], 1, info_output, ""), args)
        check("strict INFO UNKNOWN cannot be adjudicated", result == 1)
        check("neighbor never borrows approval", reviewed_findings(root, state, [finding, neighbor], [finding, neighbor], dict(totals, critical=1)) == {finding})
        rejected("wrong function", lambda: admit(dict(record, enclosing_function="other")))
        rejected("test cannot claim production", lambda: admit(dict(record, scope="production")))
        stage("src/fixture.rs", body.replace("#[cfg(test)]", "// production"))
        rejected("forged test scope on production", lambda: admit(record_for(finding)))
        stage("src/caller.rs", "fn constructor() {\n    fixed_host();\n}\n")
        prod = record_for(finding, scope="production", contexts=("src/caller.rs",))
        check("explicit production FP", admit(prod) == {finding})
        check("explicit production bounded cost", admit(dict(prod, classification="bounded_cost")) == {finding})
        state = load_individual_reviews(root)
        (root / "src/caller.rs").write_text("fn changed() {}\n", encoding="utf-8")
        rejected("unstaged context drift", lambda: load_individual_reviews(root))
        rejected("post-scan context drift", lambda: verify_review_inputs(root, state))
        git("add", "--", "src/caller.rs")
        rejected("stale staged context hash", lambda: load_individual_reviews(root))
        rejected("post-scan context index drift", lambda: verify_review_inputs(root, state))
        for p in ("../caller.rs", "src/*.rs", "/caller.rs", "src//caller.rs", "src/./caller.rs"):
            rejected(f"invalid context path {p}", lambda p=p: admit(dict(prod, context_sha256={**prod["context_sha256"], p: "0" * 64})))
        integration = "#[test]\nfn sample() {\n    assert_eq!(actual(), expected());\n}\n"
        stage("tests/actual.rs", integration)
        f = Finding(**dict(identity, path="tests/actual.rs", line=3, column=5))
        stage("Cargo.toml", '[package]\nname="synthetic"\nversion="0.0.0"\n')
        check("ordinary Cargo automatic-target assertion", admit(record_for(f, classification="intentional_test_oracle", contexts=("Cargo.toml",))) == {f})
        rejected("test filename alone", lambda: admit(record_for(f, classification="intentional_test_oracle")))
        stage("Cargo.toml", '[package]\nname="synthetic"\nversion="0.0.0"\nautotests=false\n')
        rejected("disabled automatic targets", lambda: admit(record_for(f, classification="intentional_test_oracle", contexts=("Cargo.toml",))))
        stage("fixtures/oracle.rs", integration)
        f = Finding(**dict(vars(f), path="fixtures/oracle.rs"))
        stage("Cargo.toml", '[package]\nname="synthetic"\nversion="0.0.0"\nautotests=false\n[[test]]\nname="oracle"\npath="fixtures/oracle.rs"\n')
        check("explicit Cargo test target", admit(record_for(f, classification="intentional_test_oracle", contexts=("Cargo.toml",))) == {f})
        helper = "fn sample() {\n    risky();\n}\n"
        stage("src/parent.rs", "#[cfg(test)]\nmod checks;\n")
        stage("src/parent/checks.rs", "mod nested;\n")
        stage("src/parent/checks/nested.rs", helper)
        f = Finding(**dict(identity, path="src/parent/checks/nested.rs", line=2, column=5))
        contexts = ("src/parent.rs", "src/parent/checks.rs")
        check("transitive cfg(test) external helper", admit(record_for(f, contexts=contexts)) == {f})
        rejected("missing gating premise", lambda: admit(record_for(f, contexts=("src/parent/checks.rs",))))
        stage("src/parent.rs", "mod checks;\n")
        rejected("refreshed nongated context is not test proof", lambda: admit(record_for(f, contexts=contexts)))
        stage("src/parent.rs", '#[cfg(test)]\n#[path = "chosen.rs"]\nmod checks;\n')
        stage("src/chosen.rs", helper)
        f = Finding(**dict(identity, path="src/chosen.rs", line=2, column=5))
        check("explicit cfg(test) path", admit(record_for(f, contexts=("src/parent.rs",))) == {f})
        stage("src/fixture.rs", body.replace("risky();", "let guard: GuardDrop = make();\n        drop(guard);\n        run(|_| risky());"))
        f = Finding(**dict(identity, line=7))
        check("callback/helper Drop mention is not destructor", admit(record_for(f)) == {f})
        for label, text, function, classification in (
            ("destructor", "#[cfg(test)]\nmod checks {\nimpl Drop for X {\n fn drop(&mut self) {\n        risky();\n }\n}\n}\n", "X::drop", "detector_false_positive"),
            ("qualified destructor", "#[cfg(test)]\nmod checks {\nimpl std::ops::Drop for X {\n fn drop(&mut self) {\n        risky();\n }\n}\n}\n", "X::drop", "bounded_cost"),
            ("custom macro", body.replace("risky();", "emit_destructor!(risky());"), "sample", "intentional_test_oracle"),
            ("shadowed oracle", "macro_rules! assert { ($($t:tt)*) => {} }\n" + body.replace("risky();", "assert!(risky());"), "sample", "intentional_test_oracle"),
            ("unknown attribute", body.replace("#[test]", "#[custom_test]"), "sample", "detector_false_positive"),
            ("nested destructor", body.replace("risky();", "impl Drop for X { fn drop(&mut self) { risky(); } }"), "sample", "intentional_test_oracle"),
            ("unsafe cleanup", body.replace("risky();", "unsafe { risky(); }"), "sample", "detector_false_positive")):
            stage("src/fixture.rs", text)
            f = Finding(**dict(identity, line=6 if label == "shadowed oracle" else 5))
            rejected(label, lambda f=f, fn=function, c=classification: admit(record_for(f, function=fn, classification=c)))
        # The qualified namespace regression initially failed; preserve its
        # rejection here, including cross-file and alias premises.
        for label, prefix in (
            ("shadowed std namespace", "mod std {}\n"),
            ("aliased standard namespace", "use evil as std;\n"),
            ("shadowed core namespace", "mod core {}\n"),
        ):
            namespace = "core" if "core" in label else "std"
            stage("src/fixture.rs", prefix + body.replace("risky();", namespace + "::assert!(risky());"))
            f = Finding(**dict(identity, line=6))
            rejected(label, lambda f=f: admit(record_for(f, classification="intentional_test_oracle")))
        stage("src/macros.rs", "macro_rules! assert { ($($t:tt)*) => {} }\n")
        stage("src/fixture.rs", body.replace("risky();", "assert!(risky());"))
        f = Finding(**identity)
        rejected("cross-file macro binding", lambda: admit(record_for(
            f, classification="intentional_test_oracle", contexts=("src/macros.rs",))))
        stage("src/fixture.rs", body.replace("risky();", "std::assert!(risky());"))
        check("qualified unshadowed std oracle remains usable", admit(record_for(
            f, classification="intentional_test_oracle", contexts=("src/macros.rs",))) == {f})
        stage("src/fixture.rs", body.replace("risky();", "assert!(risky());"))
        rejected("ordinary oracle requires explicit oracle classification", lambda: admit(record_for(f)))
        stage("src/fixture.rs", body.replace("#[cfg(test)]", "#[cfg(any(test, production))]"))
        rejected("cfg(any) cannot assert test-only scope", lambda: admit(record_for(f)))
        for forged in (
            "// #[cfg(test)] mod fake {}\nfn sample() {\n    risky();\n}\n",
            'const S: &str = "#[cfg(test)]";\nfn sample() {\n    risky();\n}\n',
        ):
            stage("src/fixture.rs", forged)
            f = Finding(**dict(identity, line=3, column=5))
            rejected("forged literal/comment gating", lambda f=f: admit(record_for(f)))
        stage("src/fixture.rs", body.replace("#[cfg(test)]", "#[cfg(all(test, unix))]"))
        f = Finding(**identity)
        check("conjunctive cfg(test) remains test-only", admit(record_for(f)) == {f})
        stage("src/fixture.rs", "#[cfg(test)]\nmod checks {\nimpl Helper {\n fn callback(&self) {\n        risky();\n }\n}\n}\n")
        check("test-only helper method", admit(record_for(f, function="Helper::callback")) == {f})
        stage("src/parent.rs", "#[cfg(test)]\nmod checks;\n")
        stage("src/parent/checks/mod.rs", "fn other() {}\n")
        f = Finding(**dict(identity, path="src/parent/checks/nested.rs", line=2, column=5))
        rejected("ambiguous default external module", lambda: admit(record_for(
            f, contexts=("src/parent.rs", "src/parent/checks.rs"))))
        # Cargo integration roots use their crate-root directory, not foo/.
        stage("tests/root.rs", "mod common;\n")
        stage("tests/common.rs", "mod child;\n")
        stage("tests/common/child.rs", "fn sample() {\n    risky();\n}\n")
        # Only root.rs is a Cargo target; common.rs is its external module.
        stage("Cargo.toml", '[package]\nname="synthetic"\nversion="0.0.0"\nautotests=false\n[[test]]\nname="root"\npath="tests/root.rs"\n')
        f = Finding(**dict(identity, path="tests/common/child.rs", line=2, column=5))
        check("Cargo-root transitive external helper", admit(record_for(
            f, contexts=("Cargo.toml", "tests/root.rs", "tests/common.rs"))) == {f})
        stage("Cargo.toml", "[package\n")
        rejected("malformed Cargo context", lambda: admit(record_for(
            f, contexts=("Cargo.toml", "tests/root.rs", "tests/common.rs"))))
        # Named library syntax is usable only with bound registry dependency
        # premises; this is individual review evidence, not macro execution.
        manifest = ('[package]\nname="synthetic"\nversion="0.0.0"\n[dependencies]\n'
                    'async-trait="0.1"\nfutures="0.3"\nserde_json="1"\n')
        lock = "\n".join(
            '[[package]]\nname="' + name + '"\nversion="1.0.0"\n'
            'source="registry+https://example.invalid/index"\nchecksum="' + "0" * 64 + '"\n'
            for name in ("async-trait", "futures", "serde_json")
        )
        stage("Cargo.toml", manifest)
        stage("Cargo.lock", lock)
        framework = ("#[cfg(test)]\nmod checks {\n use async_trait::async_trait;\n"
                     " #[async_trait]\n impl Handler for Helper {\n"
                     "  fn callback(&self) {\n   assert!(futures::poll!(value).is_pending());\n  }\n }\n}\n")
        stage("src/fixture.rs", framework)
        f = Finding(**dict(identity, line=7, column=4))
        premises = ("Cargo.toml", "Cargo.lock")
        check("bound async callback and futures poll oracle", admit(record_for(
            f, function="Helper::callback", classification="intentional_test_oracle", contexts=premises)) == {f})
        rejected("library lock premise missing", lambda: admit(record_for(
            f, function="Helper::callback", classification="intentional_test_oracle", contexts=("Cargo.toml",))))
        stage("Cargo.lock", lock.replace("registry+", "git+"))
        rejected("nonregistry library provenance", lambda: admit(record_for(
            f, function="Helper::callback", classification="intentional_test_oracle", contexts=premises)))
        stage("Cargo.lock", lock)
        stage("src/fixture.rs", framework.replace("use async_trait::async_trait;", "use async_trait::async_trait; use evil::async_trait;"))
        rejected("shadowed async attribute import", lambda: admit(record_for(
            f, function="Helper::callback", classification="intentional_test_oracle", contexts=premises)))
        stage("src/fixture.rs", framework.replace("#[async_trait]", "#[custom_transform]"))
        rejected("arbitrary transforming attribute still opaque", lambda: admit(record_for(
            f, function="Helper::callback", classification="intentional_test_oracle", contexts=premises)))
        stage("src/fixture.rs", body.replace("risky();", "assert!(serde_json::json!({}).is_object());"))
        f = Finding(**identity)
        check("bound JSON expression within an oracle", admit(record_for(
            f, classification="intentional_test_oracle", contexts=premises)) == {f})
        rejected("JSON provenance cannot use unrelated record contexts", lambda: admit(record_for(
            f, classification="intentional_test_oracle")))
        stage("docs/oracle.md", "oracle premise\n")
        stage("src/fixture.rs", body.replace("risky();", 'assert!(include_str!("../docs/oracle.md").contains("oracle"));'))
        check("include_str oracle binds exact referenced document", admit(record_for(
            f, classification="intentional_test_oracle", contexts=("docs/oracle.md",))) == {f})
        rejected("unbound include_str document", lambda: admit(record_for(
            f, classification="intentional_test_oracle")))
        stage("src/fixture.rs", "#[cfg(test)]\nfn outer() {\n fn inner() {\n  risky();\n }\n}\n")
        f = Finding(**dict(identity, line=4, column=3))
        check("nested helper has qualified enclosure", admit(record_for(f, function="outer::inner")) == {f})
        rejected("nested helper short name cannot borrow enclosure", lambda: admit(record_for(f, function="inner")))
        metadata = review_scope_metadata({"src/fixture.rs": (root / "src/fixture.rs").read_bytes()},
                                         "src/fixture.rs", 4)
        check("pure metadata API identifies scope but never approves",
              metadata["approval"] is False and metadata["enclosures"][0]["enclosing_function"] == "outer::inner")
        # Root reproduced these structural eligibility holes on the preserved
        # 4844... candidate. Exercise actual synthetic indexed admission, not
        # merely approval=false metadata, and keep ordinary outer tests usable.
        alias_drop = (
            "#[cfg(test)]\nmod checks {\n use std::ops::Drop as Teardown;\n"
            " struct X;\n impl Teardown for X {\n  fn drop(&mut self) {\n"
            "   assert!(condition());\n  }\n }\n}\n"
        )
        for label, text in (
            ("aliased Drop implementation", alias_drop),
            ("group-import Drop alias", alias_drop.replace(
                "use std::ops::Drop as Teardown;", "use std::ops::{Drop as Teardown};")),
            ("qualified nested Drop alias", alias_drop.replace(
                "use std::ops::Drop as Teardown;",
                "mod aliases { pub use std::ops::Drop as Teardown; }").replace(
                "impl Teardown for X", "impl aliases::Teardown for X")),
            ("raw-identifier aliased destructor", alias_drop.replace("fn drop(", "fn r#drop(")),
        ):
            stage("src/fixture.rs", text)
            f = Finding(**dict(identity, line=7, column=4))
            rejected(label, lambda f=f: admit(record_for(
                f, function="X::drop", classification="intentional_test_oracle")))
        for name in ("allow", "doc", "cfg", "test", "expect", "ignore", "path", "recursion_limit"):
            stage("src/fixture.rs", body.replace("#[test]", "#[" + name + "::transform]"))
            f = Finding(**identity)
            rejected("namespaced inert-name attribute " + name, lambda f=f: admit(record_for(
                f, classification="intentional_test_oracle")))
        for label, binding in (
            ("imported transforming test attribute", "use unknown_transform::test;"),
            ("aliased transforming test attribute", "use unknown_transform::other as test;"),
            ("group imported test attribute", "use unknown_transform::{test};"),
        ):
            stage("src/fixture.rs", body.replace("mod checks {", "mod checks {\n    " + binding))
            f = Finding(**dict(identity, line=6))
            rejected(label, lambda f=f: admit(record_for(f, classification="intentional_test_oracle")))
        stage("src/attribute_bindings.rs", "use unknown_transform::test;\n")
        stage("src/fixture.rs", body)
        f = Finding(**identity)
        rejected("bound-context transforming test import", lambda: admit(record_for(
            f, classification="intentional_test_oracle", contexts=("src/attribute_bindings.rs",))))
        stage("src/attribute_bindings.rs", "use unknown_transform::other as allow;\n")
        stage("src/fixture.rs", body.replace("#[test]", "#[allow(clippy::example)]"))
        rejected("bound-context imported inert alias", lambda: admit(record_for(
            f, classification="intentional_test_oracle", contexts=("src/attribute_bindings.rs",))))
        stage("src/fixture.rs", body.replace("risky();", "assert!(condition());"))
        check("ordinary cfg test assertion remains admitted", admit(record_for(
            f, classification="intentional_test_oracle")) == {f})
        stage("src/fixture.rs", body.replace(
            "#[test]", '#[allow(clippy::example)]\n    #[should_panic(expected = "controlled")]').replace(
                "risky();", "assert!(condition());"))
        f = Finding(**dict(identity, line=6))
        check("unqualified inert lint and panic shapes remain admitted", admit(record_for(
            f, classification="intentional_test_oracle")) == {f})
        outer_drop = (
            "#[cfg(test)]\nmod checks {\n fn sample() {\n  struct DropMark;\n"
            "  impl Drop for DropMark { fn drop(&mut self) {} }\n"
            "  let guard = DropMark;\n  drop(guard);\n  assert!(condition());\n }\n}\n"
        )
        stage("src/fixture.rs", outer_drop)
        f = Finding(**dict(identity, line=8, column=3))
        check("outer local-Drop test assertion remains admitted", admit(record_for(
            f, classification="intentional_test_oracle")) == {f})
        f = Finding(**dict(identity, line=7, column=3))
        check("ordinary drop(guard) call is not a destructor declaration", admit(record_for(f)) == {f})
        stage("tests/root_positive.rs", "#[test]\nfn sample() {\n assert!(condition());\n}\n")
        stage("Cargo.toml", '[package]\nname="synthetic"\nversion="0.0.0"\n')
        f = Finding(**dict(identity, path="tests/root_positive.rs", line=3, column=2))
        check("ordinary Cargo assertion remains admitted after exclusions", admit(record_for(
            f, classification="intentional_test_oracle", contexts=("Cargo.toml",))) == {f})
        stage("src/fixture.rs", body)
        stage_document(document)
        check("symlink control binds the affected source", finding in load_individual_reviews(root).reviews)
        source_path.rename(root / "src/fixture.actual.rs")
        source_path.symlink_to("fixture.actual.rs")
        rejected("working symlink", lambda: load_individual_reviews(root))
        git("add", "--", "src/fixture.rs")
        rejected("nonregular staged entry", lambda: _index_blob(root, "src/fixture.rs"))
    # Separate synthetic indexed fixture: outer docs are not expressions.
    with tempfile.TemporaryDirectory(prefix="pi-ubs-review-doc-self-test-") as temp:
        root = Path(temp).resolve()
        git("init", "--quiet", "--initial-branch=main")
        doc = ("/// Tool implementations whose input-sensitive declarations describe only\n"
               "/// native local reads suitable for eval overlap. Other read-labeled tools\n"
               "/// (for example session-mutating `todo`) remain serial barriers.\n")
        declaration = ('pub(crate) fn supports_eval_read_admission(name: &str) -> bool {\n'
                       '    matches!(name, "read" | "grep" | "find" | "ls" | "current_time")\n}\n')
        doc_source = doc + declaration
        doc_path = "src/documented.rs"
        stage(doc_path, doc_source)
        stage("src/premise.rs", "fn premise() {}\n")
        df = Finding("warning", doc_path, 3, "synthetic exact todo word diagnostic", 36,
                     "rust.code-quality.tech-debt", "6" * 16, "sha256:" + "6" * 64)
        dr = record_for(df, scope="production", function="supports_eval_read_admission",
                        contexts=("src/premise.rs",))
        check("plain attached Rustdoc exact reviewed false positive", admit(dr) == {df})
        metadata = review_scope_metadata({doc_path: doc_source.encode()}, doc_path, 3)
        check("Rustdoc metadata is distinct and confers no expression or approval",
              metadata["approval"] is False and not metadata["enclosures"]
              and metadata["documentation_enclosures"] == [{
                  "enclosing_function": "supports_eval_read_admission", "local_cfg_test_only": False,
                  "plain_outer_rustdoc": True, "required_native_rule": "rust.code-quality.tech-debt",
                  "required_classification": "detector_false_positive"}])
        stage_document({"schema": REVIEW_SCHEMA, "reviews": []})
        check("plain attached doc without individual record gives no authority",
              not reviewed_findings(root, load_individual_reviews(root), [df], [df], totals))
        for field, value in (("rule", "rust.other.rule"), ("message", "other diagnostic"),
                             ("severity", "critical"), ("line", 2), ("column", 35),
                             ("path", "src/other.rs"), ("fingerprint", "7" * 16),
                             ("occurrence_id", "sha256:" + "7" * 64)):
            stage_document({"schema": REVIEW_SCHEMA, "reviews": [dr]})
            state = load_individual_reviews(root)
            other = Finding(**dict(vars(df), **{field: value}))
            rejected("doc native identity mismatch: " + field, lambda f=other: reviewed_findings(
                root, state, [f], [f], {s: int(s == f.severity) for s in totals}))
        for label, update in (
            ("wrong function", {"enclosing_function": "other"}),
            ("wrong natural scope", {"scope": "test"}),
            ("bounded cost is not documentation authority", {"classification": "bounded_cost"}),
            ("oracle is not documentation authority", {"classification": "intentional_test_oracle", "scope": "test"}),
            ("wrong source digest", {"source_sha256": "0" * 64}),
            ("wrong context digest", {"context_sha256": dict(dr["context_sha256"], **{"src/premise.rs": "0" * 64})}),
            ("unknown record field", {"documentation_waiver": True}),
            ("wrong documented line", {"finding": dict(vars(df), line=4)}),
            ("other exact native rule", {"finding": dict(vars(df), rule="rust.other.rule")}),
        ):
            rejected("doc " + label, lambda update=update: admit(dict(dr, **update)))
        (root / doc_path).write_text(doc_source + "\n", encoding="utf-8")
        rejected("doc working source drift", lambda: admit(dr))
        stage(doc_path, doc_source)
        (root / "src/premise.rs").write_text("fn changed() {}\n", encoding="utf-8")
        rejected("doc working context drift", lambda: admit(dr))
        stage("src/premise.rs", "fn premise() {}\n")
        for label, source in {
            "ordinary comment": doc.replace("///", "//") + declaration,
            "four slash comment": doc.replace("///", "////") + declaration,
            "inner doc": doc.replace("///", "//!") + declaration,
            "block doc": "/**\n" + doc + "*/\n" + declaration,
            "nested ordinary block": "/* /* nested */\n" + doc + "*/\n" + declaration,
            "block close on header line": "/*\n" + doc + "*/ " + declaration,
            "ordinary string": 'const S: &str = "\n' + doc + '";\n' + declaration,
            "raw string": 'const S: &str = r##"\n' + doc + '"##;\n' + declaration,
            "raw string closes on doc line": 'const S: &str = r##"\n' + doc.rstrip("\n") + '"##;\n' + declaration,
            "detached blank": doc + "\n" + declaration,
            "detached comment": doc + "// intervening comment\n" + declaration,
            "unrelated item": doc + "struct Other;\n" + declaration,
            "unknown attribute": doc + "#[transform]\n" + declaration,
            "namespaced attribute": doc + "#[doc::transform]\n" + declaration,
            "imported inert attribute": "use other::allow;\n" + doc + "#[allow(dead_code)]\n" + declaration,
            "imported doc name": "use other::doc;\n" + doc + declaration,
            "unknown parent attribute": "#[transform]\nmod opaque {\n" + doc + declaration + "}\n",
            "opaque macro": "wrapper! {\n" + doc + declaration + "}\n",
            "unsafe function": doc + declaration.replace("fn supports", "unsafe fn supports"),
            "unsafe parent body": "fn outer() { unsafe {\n" + doc + declaration + "}\n}\n",
            "fenced code": "/// ```rust\n" + doc + "/// ```\n" + declaration,
            "tilde fenced code": "/// ~~~rust\n" + doc + "/// ~~~\n" + declaration,
            "indented code": doc.replace("/// ", "///     ") + declaration,
            "tab code": doc.replace("/// ", "///\t") + declaration,
            "HTML code": "/// <pre>\n" + doc + "/// </pre>\n" + declaration,
            "blank doc shape": doc + "///\n" + declaration,
            "unclosed inline code": doc.replace("`todo`", "`todo") + declaration,
            "additional doc attribute": doc + '#[doc = "```rust"]\n' + declaration,
            "interleaved doc and attribute": doc + "#[allow(dead_code)]\n/// ```\n" + declaration,
            "fence across ordinary comment": "/// ```rust\n// separated\n" + doc + declaration,
            "fence across blank": "/// ```rust\n\n" + doc + declaration,
            "mixed block code documentation": "/** ```rust */\n" + doc + declaration,
            "block doc after previous item": "struct Previous; /** ```rust */\n" + doc + declaration,
            "inner before outer doc": "//! unsupported mixed docs\n" + doc + declaration,
            "Unicode separator cannot hide a fence": ("/// Plain" + "\u2028/// misleading sufficiently long prose with a todo word" * 8
                                                       + "\n/// ```rust\n" + doc + declaration),
        }.items():
            stage(doc_path, source)
            line = next(i for i, text in enumerate(source.split("\n"), 1) if "session-mutating" in text)
            f = Finding(**dict(vars(df), line=line))
            r = record_for(f, scope="production", function="supports_eval_read_admission",
                           contexts=("src/premise.rs",))
            try:
                authorized = admit(r)
            except ReviewError:
                authorized = set()
            check("unsupported doc: " + label, not authorized)
            metadata = review_scope_metadata({doc_path: source.encode()}, doc_path, line)
            check("unsupported doc metadata: " + label,
                  not metadata["documentation_enclosures"] and metadata["approval"] is False)
        for label, prefix, attribute, scope, function in (
            ("known inert attribute", "", "#[allow(dead_code)]\n", "production", "supports_eval_read_admission"),
            ("test-only function", "", "#[cfg(test)]\n", "test", "supports_eval_read_admission"),
            ("qualified inherent method", "impl Owner {\n", "", "production", "Owner::supports_eval_read_admission"),
        ):
            source = prefix + doc + attribute + declaration + ("}\n" if prefix else "")
            stage(doc_path, source)
            f = Finding(**dict(vars(df), line=3 + bool(prefix)))
            r = record_for(f, scope=scope, function=function, contexts=("src/premise.rs",))
            check("doc " + label, admit(r) == {f})
            if prefix:
                rejected("doc qualified function cannot borrow unqualified identity", lambda: admit(
                    dict(r, enclosing_function="supports_eval_read_admission")))
        for trait in ("Drop", "Cleanup"):
            source = "use core::ops::Drop as Cleanup;\nimpl " + trait + " for Owner {\n" + doc + "fn drop(&mut self) {}\n}\n"
            stage(doc_path, source)
            f = Finding(**dict(vars(df), line=5))
            rejected("doc destructor stays excluded: " + trait, lambda: admit(
                record_for(f, scope="production", function="Owner::drop")))
    # A maintained canonical file survives a real commit in an isolated Git
    # fixture. All mutations/commit below target this temporary repo only.
    with tempfile.TemporaryDirectory(prefix="pi-ubs-review-lifecycle-self-test-") as temp:
        root = Path(temp).resolve()
        git("init", "--quiet", "--initial-branch=main")
        stage("src/fixture.rs", body)
        stage("src/past_context.rs", "fn past_premise() {}\n")
        past = Finding(**identity)
        past_record = record_for(past, contexts=("src/past_context.rs",))
        stage_document({"schema": REVIEW_SCHEMA, "reviews": [past_record]})

        def lifecycle_process(findings, state=None):
            state = load_individual_reviews(root) if state is None else state
            snapshot = capture_scan_snapshot(root)
            output = _self_test_native_jsonl(root, snapshot, findings)
            args = argparse.Namespace(fail_on_info=False, print_ubs_output=False,
                                      individual_reviews=state, scan_snapshot=snapshot)
            stdout = StringIO()
            with patch(__name__ + ".apply_verified_waivers", side_effect=lambda _r, fs: (fs, [])), redirect_stdout(stdout), redirect_stderr(StringIO()):
                result = process_ubs_result(root, list(snapshot.sources), snapshot.changed,
                                           subprocess.CompletedProcess(["synthetic"], int(bool(findings)), output, ""), args)
            return result, stdout.getvalue()

        active = load_individual_reviews(root)
        check("lifecycle initial record active before commit",
              set(active.reviews) == {past} and active.dormant_count == 0)
        check("lifecycle initial exact reviewed finding passes", lifecycle_process([past], active)[0] == 0)
        hooks = root / "disabled-hooks"
        hooks.mkdir()
        git("-c", "user.name=Synthetic UBS Fixture", "-c", "user.email=ubs-fixture@example.invalid",
            "-c", "commit.gpgsign=false", "-c", "core.hooksPath=" + str(hooks),
            "commit", "--quiet", "--no-verify", "-m", "Synthetic reviewed baseline")
        dormant = load_individual_reviews(root)
        check("committed record dormant on empty next delta",
              not dormant.reviews and dormant.dormant_count == 1)
        check("dormant source/context bytes are not loaded",
              set(dormant.sources) == {REVIEW_PATH})
        stage("src/next.rs", body)
        stage("src/current_context.rs", "fn current_premise() {}\n")
        current = Finding(**dict(identity, path="src/next.rs", fingerprint="4" * 16,
                                 occurrence_id="sha256:" + "4" * 64))
        dormant = load_individual_reviews(root)
        code, output = lifecycle_process([current], dormant)
        check("unrelated unreviewed Rust finding still blocks after commit", code == 1)
        check("dormant history is explicitly not current admission",
              '"active": 0' in output and '"dormant": 1' in output and '"admitted": 0' in output
              and "UBS individually reviewed finding:" not in output)
        check("no-current-finding scan has no historical admission",
              lifecycle_process([], dormant)[0] == 0)
        current_record = record_for(current, contexts=("src/current_context.rs",))
        maintained = {"schema": REVIEW_SCHEMA, "reviews": [past_record, current_record]}
        stage_document(maintained)
        mixed = load_individual_reviews(root)
        code, output = lifecycle_process([current], mixed)
        check("independent new review passes without removing old record",
              code == 0 and set(mixed.reviews) == {current} and mixed.dormant_count == 1)
        check("only the new exact finding is reported reviewed",
              current.occurrence_id in output and past.occurrence_id not in output
              and '"active": 1' in output and '"admitted": 1' in output)
        check("historical record bytes in maintained document are not rebound",
              json.loads((root / REVIEW_PATH).read_text())["reviews"][0] == past_record)
        neighbor = Finding(**dict(vars(current), column=10, fingerprint="5" * 16,
                                  occurrence_id="sha256:" + "5" * 64))
        check("new unreviewed neighbor cannot borrow either record",
              lifecycle_process([current, neighbor], mixed)[0] == 1)
        (root / "src/fixture.rs").write_text(body + "\n", encoding="utf-8")
        check("dormant unscanned working drift does not poison unrelated patch",
              lifecycle_process([current])[0] == 0)
        stage("src/fixture.rs", body.replace("risky();", "changed();"))
        rejected("historical source stale on exact reactivation", lambda: load_individual_reviews(root))
        stage("src/fixture.rs", body)
        stage("src/past_context.rs", "fn changed_past_premise() {}\n")
        check("dormant stale context is not current authority or rejection",
              lifecycle_process([current])[0] == 0)
        stage("src/next.rs", body.replace("risky();", "changed();"))
        rejected("active current source stale", lambda: load_individual_reviews(root))
        stage("src/next.rs", body)
        mixed = load_individual_reviews(root)
        (root / "src/current_context.rs").write_text("fn changed_current_premise() {}\n", encoding="utf-8")
        rejected("active current context working drift", lambda: load_individual_reviews(root))
        rejected("active current context drift after capture", lambda: verify_review_inputs(root, mixed))
        git("add", "--", "src/current_context.rs")
        rejected("active current context stale indexed hash", lambda: load_individual_reviews(root))
        rejected("active current index drift after capture", lambda: verify_review_inputs(root, mixed))
        stage("src/current_context.rs", "fn current_premise() {}\n")
        for label, records in (
            ("duplicate dormant identities", [past_record, past_record, current_record]),
            ("duplicate active/dormant occurrence ID", [past_record, dict(
                current_record, finding=dict(vars(current), occurrence_id=past.occurrence_id))]),
            ("malformed dormant field", [dict(past_record, blanket=True), current_record]),
            ("malformed dormant source/hash shapes", [dict(
                past_record, source_sha256="*", context_sha256={"src/fixture.rs": "*"}), current_record]),
            ("null dormant source hash cannot substitute for missing own-source key", [dict(
                past_record, source_sha256=None, context_sha256={"src/past_context.rs": "0" * 64}), current_record]),
            ("missing dormant own-source hash binding", [dict(
                past_record, context_sha256={"src/past_context.rs": "0" * 64}), current_record]),
            ("malformed dormant identity path", [dict(
                past_record, finding=dict(vars(past), path="../fixture.rs")), current_record]),
        ):
            stage_document({"schema": REVIEW_SCHEMA, "reviews": records})
            rejected(label, lambda: load_individual_reviews(root))
        stage_document({"schema": REVIEW_SCHEMA, "reviews": [past_record]})
        none_active = load_individual_reviews(root)
        check("no-active persistent records never discharge a current finding",
              not none_active.reviews and none_active.dormant_count == 1
              and lifecycle_process([current], none_active)[0] == 1)
        stage_document({"schema": REVIEW_SCHEMA, "reviews": []})
        empty = load_individual_reviews(root)
        check("empty review set remains empty, not an approval",
              not empty.reviews and empty.dormant_count == 0
              and lifecycle_process([current], empty)[0] == 1)
        check("empty review set accepts only clean required evidence",
              lifecycle_process([], empty)[0] == 0)
    print(f"INDIVIDUAL REVIEW SELF-TEST PASS ({count} checks; real adjudications: zero)")



def _self_test_native_jsonl(
    root: Path, snapshot: ScanSnapshot, findings: list[Finding],
    unknown: tuple[str, int] | None = None,
) -> str:
    """Synthetic scanner fixture only; never a real review/approval generator."""
    records: list[dict] = []
    summary: dict[tuple[str, str], dict] = {}
    for finding in findings:
        record = {
            "type": "finding", "schema": "ubs.occurrence/1", "language": "rust",
            "project": str(root), "timestamp": "synthetic",
            "rule_id": finding.rule, "category_id": finding.rule.rsplit(".", 1)[0],
            "severity": finding.severity, "confidence": "", "file": str(root / finding.path),
            "line": finding.line, "col": finding.column, "message": finding.message,
            "remediation": "", "fix": "", "fingerprint": finding.fingerprint,
            "suppressed": False, "count": 1, "title": finding.message,
            "occurrence_id": finding.occurrence_id,
            "code": snapshot.sources[finding.path].split(b"\n")[finding.line - 1].removesuffix(b"\r").decode(),
            "code_available": True, "code_truncated": False,
        }
        records.append(record)
        pair = (finding.rule, finding.severity)
        if pair not in summary:
            summary[pair] = {
                "type": "rule_summary", "schema": "ubs.occurrence-export/1",
                "project": str(root), "timestamp": "synthetic", "language": "rust",
                "rule_id": finding.rule, "severity": finding.severity,
                "reported": 0, "emitted": 0, "omitted": 0, "unlocated": 0,
            }
        summary[pair]["reported"] += 1
        summary[pair]["emitted"] += 1
    if unknown:
        severity, weight = unknown
        summary[("rust.synthetic.unknown", severity)] = {
            "type": "rule_summary", "schema": "ubs.occurrence-export/1",
            "project": str(root), "timestamp": "synthetic", "language": "rust",
            "rule_id": "rust.synthetic.unknown", "severity": severity,
            "reported": weight, "emitted": 0, "omitted": weight, "unlocated": weight,
        }
    records.extend(summary.values())
    counts = {}
    for severity in ("critical", "warning", "info"):
        rules = [s for (_, sev), s in summary.items() if sev == severity]
        counts[severity] = {key: sum(s[key] for s in rules)
                            for key in ("reported", "emitted", "omitted")}
        counts[severity]["accounted"] = counts[severity]["reported"]
    omitted = sum(s["omitted"] for s in summary.values())
    export = {
        "schema": "ubs.occurrence-export/1", "limit": 100000,
        "complete": omitted == 0, "analysis_complete": True,
        "locations_complete": omitted == 0, "truncated": False,
        "reported": sum(s["reported"] for s in summary.values()),
        "accounted": sum(s["reported"] for s in summary.values()),
        "emitted": len(findings), "omitted": omitted, "unlocated": omitted,
        "code_unavailable": 0, "code_truncated": 0,
        "reasons": ["unlocated_occurrences"] if omitted else [], "counts": counts,
    }
    meta = {
        "project": str(root), "timestamp": "synthetic", "status": "ok",
        "files": len(snapshot.sources),
        **{severity: counts[severity]["reported"] for severity in counts},
    }
    records.append(dict(meta, type="scanner", language="rust",
                        scanner_timestamp="synthetic", occurrence_export=export))
    totals_export = dict(export, reasons=export["reasons"] + (
        ["scanner_locations_incomplete"] if omitted else []
    ))
    records.append(dict(meta, type="totals", failed_modules=[], occurrence_export=totals_export))
    return "\n".join(json.dumps(record) for record in records) + "\n"


def run_scan_result_self_test() -> None:
    """Native adapter and no-record lifecycle; only independent fixture Git."""
    import copy
    import tempfile
    from contextlib import redirect_stderr, redirect_stdout
    from io import StringIO
    from unittest.mock import patch

    count = 0

    def check(label: str, condition: bool) -> None:
        nonlocal count
        assert condition, label
        count += 1
        print(f"NATIVE SCAN CHECK {count}: {label}: PASS")

    def rejected(label: str, action) -> None:
        try:
            action()
        except (ReviewError, OSError, UnicodeError, json.JSONDecodeError):
            check(label, True)
        else:
            raise AssertionError(f"{label}: invalid native evidence accepted")

    for key in ("GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_COMMON_DIR",
                "GIT_OBJECT_DIRECTORY", "GIT_ALTERNATE_OBJECT_DIRECTORIES"):
        assert not os.environ.get(key), f"synthetic Git fixture refuses inherited {key}"
    with tempfile.TemporaryDirectory(prefix="pi-ubs-native-self-test-") as temp:
        root = Path(temp).resolve()
        real_run = subprocess.run

        def git(*args: str) -> bytes:
            return real_run(["git", *args], cwd=root, capture_output=True, check=True).stdout

        git("init", "--quiet")
        (root / "src").mkdir()
        source_path = root / "src/fixture.rs"
        body = "#[cfg(test)]\nmod tests {\n    #[test]\n    fn example() {\n        risky();\n    }\n}\n"
        source_path.write_bytes(body.encode())
        git("add", "--", "src/fixture.rs")
        # Exercise the native evidence controls below on a mixed index. Only
        # staged manifests trigger exclusion, and they cannot mask a lost .rs.
        base = ["ubs", "--staged", "--only=rust", "--format=jsonl", "--all-occurrences", "--ci"]
        (root / "Cargo.toml").write_text('[package]\nname = "fixture"\n', encoding="utf-8")
        check("unstaged manifest preserves native invocation",
              ubs_scan_command("ubs", staged_cargo_manifests(root)) == base + ["."])
        (root / "Cargo.lock").write_text("version = 3\n", encoding="utf-8")
        git("add", "--", "Cargo.lock")
        check("lockfile alone counts as Cargo input", staged_cargo_manifests(root) == ["Cargo.lock"])
        (root / "src/Cargo.toml").write_bytes(b"[workspace]\n")
        (root / "src/Cargo.toml.bak").write_bytes(b"not a manifest\n")
        git("add", "--", "Cargo.toml", "src/Cargo.toml", "src/Cargo.toml.bak")
        manifests = staged_cargo_manifests(root)
        check("only staged root and nested Cargo inputs",
              sorted(manifests) == ["Cargo.lock", "Cargo.toml", "src/Cargo.toml"])
        check("mixed index excludes only Cargo metadata",
              ubs_scan_command("ubs", manifests) == base + ["--exclude=Cargo.toml,Cargo.lock", "."])
        snapshot = capture_scan_snapshot(root)
        finding = Finding("warning", "src/fixture.rs", 5, "synthetic diagnostic", 9,
                          "rust.synthetic.rule", "0" * 16, "sha256:" + "1" * 64)
        output = _self_test_native_jsonl(root, snapshot, [finding])
        rows = [json.loads(line) for line in output.splitlines()]

        def decode(records, code: int = 1, stderr: str = "") -> NativeScan:
            return decode_native_scan(root, snapshot, "\n".join(json.dumps(x) for x in records), code, stderr)

        scan = decode(rows)
        require_native_evidence(scan, {"critical", "warning"})
        check("complete native required evidence", scan.findings == [finding])
        info_output = _self_test_native_jsonl(root, snapshot, [finding], ("info", 4))
        info_scan = decode_native_scan(root, snapshot, info_output, 1)
        require_native_evidence(info_scan, {"critical", "warning"})
        check("default preserves exactly four UNKNOWN and global false",
              sum(info_scan.unknown.values()) == 4
              and info_scan.exports["totals"]["complete"] is False
              and info_scan.exports["totals"]["locations_complete"] is False)
        rejected("strict INFO rejects four UNKNOWN", lambda: require_native_evidence(info_scan, {"critical", "warning", "info"}))
        for severity in ("critical", "warning"):
            missing = decode_native_scan(root, snapshot, _self_test_native_jsonl(root, snapshot, [], (severity, 1)), 1)
            rejected(f"required {severity} omission rejects", lambda s=missing: require_native_evidence(s, {"critical", "warning"}))
        multiline = Finding(**dict(vars(finding), message="exact multiline\nnative diagnostic  \n"))
        multi_scan = decode_native_scan(root, snapshot, _self_test_native_jsonl(root, snapshot, [multiline]), 1)
        check("native message whitespace retained exactly", multi_scan.findings == [multiline])
        # Explicit character-column contract fixtures (root contract decision
        # UBS_ROOT_CONTRACT_DECISION.md). The withdrawn byte-prefix pair is
        # replaced, not deleted: both old cases (col 9 and col 10 on
        # eight-spaces+é();) name valid character positions -- col 9 is 'é' and
        # col 10 is '(' -- and the real negatives below are invalid under any
        # unit or under the explicit character bound.
        unicode_body = body.replace("risky();", "é();")
        source_path.write_bytes(unicode_body.encode())
        git("add", "--", "src/fixture.rs")
        unicode_snapshot = capture_scan_snapshot(root)
        first_column = Finding(**dict(vars(finding), column=9))
        second_column = Finding(**dict(vars(finding), column=10,
                                     fingerprint="a" * 16,
                                     occurrence_id="sha256:" + "a" * 64))
        last_column = Finding(**dict(vars(finding), column=12,
                                  fingerprint="b" * 16,
                                  occurrence_id="sha256:" + "b" * 64))
        unicode_scan = decode_native_scan(root, unicode_snapshot, _self_test_native_jsonl(
            root, unicode_snapshot, [first_column, second_column, last_column]), 1)
        check("é column 9, ( column 10 and last character column 12 accepted",
              unicode_scan.findings == [first_column, second_column, last_column])
        rejected("zero column rejects", lambda: decode_native_scan(
            root, unicode_snapshot, _self_test_native_jsonl(
                root, unicode_snapshot, [Finding(**dict(vars(finding), column=0))]), 1))
        rejected("negative column rejects", lambda: decode_native_scan(
            root, unicode_snapshot, _self_test_native_jsonl(
                root, unicode_snapshot, [Finding(**dict(vars(finding), column=-1))]), 1))
        rejected("one past last character rejects", lambda: decode_native_scan(
            root, unicode_snapshot, _self_test_native_jsonl(
                root, unicode_snapshot, [Finding(**dict(vars(finding), column=13))]), 1))
        # Record #349 shape: multibyte prefix, column naming '/' after the runs.
        # The staged line is the bare comment (no fixture indent) so the slash
        # lands at character 45 exactly as in retained record #349.
        record349_line = ("// \u2191\u2193 move \u00b7 Tab/Enter \u2192 the repository "
                          "docs/ubs-staged-baseline-inventory.json")
        char349 = record349_line.index("docs/") + 5
        byte349 = len(record349_line.encode("utf-8"))
        assert char349 == 45 and len(record349_line) < byte349, (char349, byte349)
        assert record349_line[char349 - 1] == "/"
        record349_body = body.replace("        risky();", record349_line)
        source_path.write_bytes(record349_body.encode())
        git("add", "--", "src/fixture.rs")
        record349_snapshot = capture_scan_snapshot(root)
        record349 = Finding(**dict(vars(finding), column=char349))
        record349_scan = decode_native_scan(root, record349_snapshot, _self_test_native_jsonl(
            root, record349_snapshot, [record349]), 1)
        check("record349-shaped multibyte-prefix slash at character 45 accepted",
              record349_scan.findings == [record349])
        byte_offset_column = Finding(**dict(vars(finding), column=byte349))
        rejected("positive byte-offset column past character length rejects",
                 lambda: decode_native_scan(root, record349_snapshot, _self_test_native_jsonl(
                     root, record349_snapshot, [byte_offset_column]), 1))
        # Malformed staged UTF-8 is rejected at snapshot capture (strict decode).
        source_path.write_bytes(record349_body.encode() + b"\xff\xfe")
        git("add", "--", "src/fixture.rs")
        rejected("malformed staged UTF-8 rejects", lambda: capture_scan_snapshot(root))
        source_path.write_bytes(body.encode())
        git("add", "--", "src/fixture.rs")

        for label, target, key, value in (
            ("partial scanner", "scanner", "status", "partial"),
            ("error totals", "totals", "status", "error"),
            ("failed module", "totals", "failed_modules", ["rust"]),
            ("unknown language", "scanner", "language", "other"),
            ("source count mismatch", "scanner", "files", 99),
            ("source under-coverage", "scanner", "files", 0),
            ("conflicting totals", "totals", "warning", 2),
            ("unknown finding schema", "finding", "schema", "other"),
            ("unknown severity", "finding", "severity", "unknown"),
            ("unknown severity type", "finding", "severity", []),
            ("invalid weight", "finding", "count", 2),
            ("boolean weight", "finding", "count", True),
            ("suppressed emitted finding", "finding", "suppressed", True),
            ("unavailable code", "finding", "code_available", False),
            ("truncated code", "finding", "code_truncated", True),
            ("wrong code", "finding", "code", "not the staged source"),
            ("bad line", "finding", "line", 9000),
            ("bad column", "finding", "col", 9000),
            ("boolean column", "finding", "col", True),
            ("outside source", "finding", "file", "/outside.rs"),
            ("source traversal", "finding", "file", str(root) + "/src/../fixture.rs"),
            ("bad occurrence id", "finding", "occurrence_id", "*"),
            ("bad fingerprint", "finding", "fingerprint", "*"),
            ("scan timestamp drift", "finding", "timestamp", "other"),
            ("unknown category", "finding", "category_id", "other"),
            ("per-rule emitted mismatch", "rule_summary", "emitted", 0),
            ("per-rule unaccounted weight", "rule_summary", "reported", 2),
            ("per-rule unknown omission", "rule_summary", "unlocated", 1),
        ):
            mutated = copy.deepcopy(rows)
            next(x for x in mutated if x["type"] == target)[key] = value
            rejected(label, lambda data=mutated: decode(data))
        for label, key, value in (
            ("no analysis", "analysis_complete", False),
            ("truncation", "truncated", True),
            ("boolean count", "reported", True),
            ("unknown omission", "reasons", ["unsupported"]),
            ("duplicate reason", "reasons", ["unlocated_occurrences", "unlocated_occurrences"]),
            ("code unavailable accounting", "code_unavailable", 1),
            ("unsupported export schema", "schema", "other"),
            ("zero cap", "limit", 0),
            ("false complete with no reason", "complete", False),
            ("false location complete", "locations_complete", False),
        ):
            mutated = copy.deepcopy(rows)
            next(x for x in mutated if x["type"] == "scanner")["occurrence_export"][key] = value
            rejected(label, lambda data=mutated: decode(data))
        mutated = copy.deepcopy(rows)
        next(x for x in mutated if x["type"] == "scanner")["occurrence_export"]["counts"]["warning"]["accounted"] = 2
        rejected("unaccounted required severity", lambda: decode(mutated))
        for kind in ("scanner", "totals", "rule_summary"):
            rejected(f"missing {kind}", lambda k=kind: decode([x for x in rows if x["type"] != k]))
            rejected(f"duplicate {kind}", lambda k=kind: decode(rows + [next(x for x in rows if x["type"] == k)]))
        rejected("duplicate native ID", lambda: decode(rows + [rows[0]]))
        rejected("unknown native record kind", lambda: decode(rows + [{"type": "new_kind"}]))
        rejected("unhashable native record kind", lambda: decode(rows + [{"type": []}]))
        rejected("unknown native field", lambda: decode([dict(x, surprise=True) if x["type"] == "finding" else x for x in rows]))
        rejected("sampled text is never fallback", lambda: decode_native_scan(root, snapshot, "Critical: 0\nWarning: 0\nInfo: 0\n", 0))
        rejected("duplicate JSON key", lambda: decode_native_scan(root, snapshot, output.replace('"type": "finding"', '"type": "finding", "type": "finding"', 1), 1))
        for code in (-9, 2, 3, 5):
            rejected(f"unexpected scanner exit {code}", lambda c=code: decode(rows, c))
        for stderr in ("Partial: analysis\n", "Status: error\n", "ANALYZER_ERROR\n", "No supported languages\n"):
            rejected(f"stderr failure {stderr.strip()}", lambda s=stderr: decode(rows, 0, s))

        pairs = [Finding(**dict(vars(finding), message=f"pair {i}",
                               fingerprint=f"{2 * i + j + 1:016x}",
                               occurrence_id=f"sha256:{2 * i + j + 1:064x}"))
                 for i in range(9) for j in range(2)]
        pair_scan = decode_native_scan(root, snapshot, _self_test_native_jsonl(root, snapshot, pairs), 1)
        check("nine valid basic-tuple pairs preserve 18 native identities",
              pair_scan.findings == pairs and len(set(pair_scan.findings)) == 18)
        diagnostic = Finding(**dict(vars(finding), rule="rust.perf.string-alloc-in-loop",
                                    message="String allocation inside loop — production-like code"))
        with patch(__name__ + ".staged_file_is_pure_reflow", return_value=False), patch(
            __name__ + ".staged_file_text", side_effect=AssertionError("must not activate a regex waiver"),
        ):
            kept, waived = apply_native_verified_waivers(root, [diagnostic] + pairs)
        check("richer messages do not activate regex classes or deduplicate",
              kept == [diagnostic] + pairs and not waived)
        with patch(__name__ + ".staged_file_is_pure_reflow", return_value=True):
            kept, waived = apply_native_verified_waivers(root, pairs)
        check("existing pure-reflow result preserved without formatter",
              not kept and [f for f, _ in waived] == pairs)

        clean = _self_test_native_jsonl(root, snapshot, [])
        args = argparse.Namespace(fail_on_info=False, print_ubs_output=False,
                                  individual_reviews=IndividualReviews({}, b"", {}, 0), scan_snapshot=snapshot)

        def process(text: str = clean, code: int = 0) -> int:
            with patch(__name__ + ".apply_verified_waivers", side_effect=lambda _r, fs: (fs, [])), redirect_stdout(StringIO()), redirect_stderr(StringIO()):
                return process_ubs_result(root, list(snapshot.sources), snapshot.changed,
                                          subprocess.CompletedProcess(["synthetic"], code, text, ""), args)

        check("no-record clean native result", process() == 0)
        check("no-record changed finding still blocks", process(output, 1) == 1)
        source_path.write_bytes(body.encode() + b"\n")
        check("no-record working source drift blocks", process() == 1)
        source_path.write_bytes(body.encode())
        (root / "unrelated.txt").write_text("index drift", encoding="utf-8")
        git("add", "--", "unrelated.txt")
        check("no-record index drift blocks", process() == 1)
        snapshot = capture_scan_snapshot(root)
        args.scan_snapshot = snapshot
        clean = _self_test_native_jsonl(root, snapshot, [])
        invocation = []

        def fake_run(command, **kwargs):
            if command[0] == "/synthetic/ubs":
                invocation.append((command, kwargs))
                return subprocess.CompletedProcess(command, 0, clean, "")
            return real_run(command, **kwargs)

        with patch.object(sys, "argv", ["native-guard-test"]), patch(
            __name__ + ".repo_root", return_value=root,
        ), patch(__name__ + ".shutil.which", return_value="/synthetic/ubs"), patch(
            __name__ + ".subprocess.run", side_effect=fake_run,
        ), redirect_stdout(StringIO()), redirect_stderr(StringIO()):
            result = main()
        check("normal main requests only native all-occurrences (mocked, no UBS)",
              result == 0 and len(invocation) == 1
              and "--all-occurrences" in invocation[0][0]
              and "--format=jsonl" in invocation[0][0]
              and invocation[0][1]["env"]["UBS_OUTPUT_FORMAT"] == "jsonl"
              and invocation[0][1]["stderr"] == subprocess.PIPE)
    print(f"NATIVE SCAN SELF-TEST PASS ({count} checks; scanner invocations: zero)")


def run_retained_native_self_test(root: Path, evidence: Path, legacy_text: Path) -> None:
    """Offline adapter validation ONLY; never gate admission or real approvals."""
    from collections import Counter

    snapshot = capture_scan_snapshot(root)
    scan = decode_native_scan(root, snapshot, (evidence / "inventory.stdout.jsonl").read_text(),
                              1, (evidence / "inventory.stderr.log").read_text())
    require_native_evidence(scan, {"critical", "warning"})
    try:
        require_native_evidence(scan, {"critical", "warning", "info"})
    except ReviewError:
        pass
    else:
        raise AssertionError("retained strict INFO must remain rejected")
    assert scan.totals == {"critical": 23, "warning": 6980, "info": 3125}
    assert len(scan.findings) == 10124 and sum(scan.unknown.values()) == 4
    assert scan.exports["totals"]["complete"] is False
    assert scan.exports["totals"]["locations_complete"] is False
    rows = [json.loads(x) for x in (evidence / "CHANGED_OCCURRENCES_CLASSIFIED_WITH_NATIVE_CONTEXT.jsonl").read_text().splitlines()]
    native = {f.occurrence_id: f for f in scan.findings}
    safe: dict[str, set[int]] = {}
    counts = Counter()
    for row in rows:
        path = row["staged_relative_path"]
        source = snapshot.sources[path]
        assert hashlib.sha256(source).hexdigest() == row["source_blob_sha256"]
        record = row["native_record"]
        finding = _review_finding({
            "path": path, "line": record["line"], "column": record["col"],
            "severity": record["severity"], "rule": record["rule_id"],
            "message": record["message"], "fingerprint": record["fingerprint"],
            "occurrence_id": record["occurrence_id"],
        })
        assert finding == native[finding.occurrence_id]
        assert (path, finding.line) in snapshot.changed
        if path not in safe:
            safe[path] = proven_test_body_lines(source.decode("utf-8"))
        eligible = finding.line in safe[path]
        # Ledger scope is an expected-fixture label, NEVER product authority.
        counts[(row["scope"], eligible)] += 1
        if finding.rule in {"rust.panic.assert-macros", "rust.ownership.panic-macro"}:
            assert not eligible
    assert counts == {("test", True): 104, ("test", False): 662, ("production", False): 33}
    basic = Counter((f.rule, f.severity, f.path, f.line, f.column, f.message) for f in scan.findings)
    assert sum(weight == 2 for weight in basic.values()) == 9
    assert len({f.occurrence_id for f in scan.findings}) == 10124

    parsed, _ = parse_ubs_output(root, legacy_text.read_text())
    assert len(parsed) == 99
    native_locations = {(f.path, f.line, f.rule) for f in scan.findings}
    for finding in parsed:
        tag = ANSI_ESCAPE_RE.sub("", finding.message)
        match = re.fullmatch(r"\[rule:(rust(?:\.[a-z][a-z0-9-]*)+)\]", tag)
        assert match and (finding.path, finding.line, match.group(1)) in native_locations
        projected = native_waiver_projection(Finding(
            finding.severity, finding.path, finding.line, "", finding.column, match.group(1),
        ))
        assert projected.message == finding.message
        for pattern in (PATH_PUSH_FINDING_RE, LOOP_ALLOC_FINDING_RE):
            assert bool(pattern.search(projected.message)) == bool(pattern.search(finding.message))
    changed_native = [native[row["native_record"]["occurrence_id"]] for row in rows]
    assert sum(bool(LOOP_ALLOC_FINDING_RE.search(f.message)) for f in changed_native) == 8
    assert not any(PATH_PUSH_FINDING_RE.search(native_waiver_projection(f).message)
                   or LOOP_ALLOC_FINDING_RE.search(native_waiver_projection(f).message)
                   for f in changed_native)
    verify_scan_snapshot(root, snapshot)
    assert not load_individual_reviews(root).reviews
    print("RETAINED NATIVE OFFLINE SELF-TEST PASS: "
          "C/W evidence=7003; INFO UNKNOWN=4; global complete=false; strict INFO=REJECT; "
          "native rows=10124; basic-tuple pairs=9; scope=104/662/33; "
          "conservative oracle eligibility=0; legacy parity=99; new regex classes=0; approvals=0")





def main() -> int:
    parser = argparse.ArgumentParser(
        description="Run UBS on staged Rust files and fail on changed-line warnings/critical findings.",
    )
    parser.add_argument(
        "--check-pre-commit-hook",
        action="store_true",
        help="Read-only audit of .git/hooks/pre-commit against the staged UBS contract.",
    )
    parser.add_argument(
        "--json",
        action="store_true",
        help="Emit JSON for --check-pre-commit-hook.",
    )
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="Run waiver, parser, manifest-staging, scan, hook and synthetic indexed individual-review checks.",
    )
    parser.add_argument(
        "--fail-on-info",
        action="store_true",
        help="Also fail when UBS info findings land on staged changed lines.",
    )
    parser.add_argument(
        "--print-ubs-output",
        action="store_true",
        help="Print raw UBS output after the delta summary.",
    )
    parser.add_argument("--native-evidence-fixture", type=Path,
                        help="Offline retained fixture directory; --self-test only, never admission.")
    parser.add_argument("--legacy-text-fixture", type=Path,
                        help="Retained text parity fixture; --self-test only.")
    args = parser.parse_args()
    if bool(args.native_evidence_fixture) != bool(args.legacy_text_fixture):
        parser.error("both retained fixture paths are required together")
    if args.native_evidence_fixture and not args.self_test:
        parser.error("retained fixtures are allowed only with --self-test")

    root = repo_root()
    if args.self_test:
        run_waiver_self_test()
        run_parse_self_test()
        run_scan_result_self_test()
        run_individual_review_self_test()
        if args.native_evidence_fixture:
            run_retained_native_self_test(root, args.native_evidence_fixture, args.legacy_text_fixture)
        return run_precommit_hook_self_test()

    if args.check_pre_commit_hook:
        report = audit_precommit_hook(root)
        if args.json:
            print(json.dumps(report, indent=2, sort_keys=True))
        else:
            print_precommit_hook_audit(report)
        return 1 if report["status"] == "action_required" else 0

    try:
        # Snapshot every scanned source before scanning, including no-record mode.
        args.scan_snapshot = capture_scan_snapshot(root)
        args.individual_reviews = load_individual_reviews(root)
        manifests = staged_cargo_manifests(root)
        verify_scan_snapshot(root, args.scan_snapshot)
    except (ReviewError, OSError, UnicodeError, json.JSONDecodeError) as error:
        print(f"UBS native scan inputs rejected: {error}.", file=sys.stderr)
        return 1

    files = list(args.scan_snapshot.sources)
    changed = args.scan_snapshot.changed
    if not files or not changed:
        print("UBS staged delta: no changed staged Rust lines; skipping.")
        return 0
    ubs = shutil.which("ubs")
    if ubs is None:
        print("UBS staged delta: 'ubs' command not found.", file=sys.stderr)
        return 127
    if manifests:
        print("UBS staged delta: staged Cargo manifest(s) excluded from the Rust "
              f"source scan ({', '.join(manifests)}); manifest validation remains in "
              "scripts/verify_local.sh and every staged Rust file is still scanned.")
    env = os.environ.copy()
    env["UBS_OUTPUT_FORMAT"] = "jsonl"
    try:
        proc = subprocess.run(
            ubs_scan_command(ubs, manifests),
            cwd=root, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            text=True, encoding="utf-8", errors="strict", env=env,
        )
    except (OSError, UnicodeError, subprocess.SubprocessError) as error:
        try:
            verify_scan_snapshot(root, args.scan_snapshot)
        except (ReviewError, OSError) as drift:
            print(f"UBS failed scan input drift: {drift}.", file=sys.stderr)
        print(f"UBS native invocation failed: {error}.", file=sys.stderr)
        return 1
    return process_ubs_result(root, files, changed, proc, args)


if __name__ == "__main__":
    raise SystemExit(main())
