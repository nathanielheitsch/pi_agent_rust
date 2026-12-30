# Extension Sample Set (bd-ic9)

This document summarizes the **frozen sample set** defined in `docs/extension-sample.json`. The JSON is the source of truth; this file is a human-readable overview.

> **Historical sample, not a refresh procedure.** The TypeScript checkout and
> capture target are retired. Keep existing fixtures for their Rust consumers.
> To inspect a saved trace, use the [offline viewer](cargo-binary-classification.md).

## Snapshot

- **Source**: `pi-mono` at commit `df5b0f76c026b35fdd7f0fb78cb0dbaaf939c1b5`
- **Sample size**: 16 (min 12, max 20)
- **Selection**: CONFORMANCE.md + EXTENSION_SAMPLING_MATRIX quotas satisfied, with explicit swaps noted in the manifest rationale.
- **Checksums**: `checksum.sha256` is filled for every entry (see **Artifacts & Checksums**).

## Artifacts & Checksums

To make conformance reproducible offline, we vendor the extension sources for the sample set:

- **Artifacts path**: `tests/ext_conformance/artifacts/<id>/`
- **Provenance**: copied from `legacy_pi_mono_code/pi-mono` at commit `df5b0f76c026b35fdd7f0fb78cb0dbaaf939c1b5` (MIT licensed).
- **Checksum storage**: `docs/extension-sample.json` → `items[].checksum.sha256`
- **Checksum definition**: content-only `sha256` of the artifact file tree, independent of platform file permissions/mtimes.
  - Enumerate all regular files under `tests/ext_conformance/artifacts/<id>/` recursively.
  - Sort by normalized relative path (POSIX `/` separators).
  - Hash stream: `b\"file\\0\" + path + b\"\\0\" + bytes + b\"\\0\"` for each file.

## Coverage Summary

**Runtime tiers**
- legacy-js: 8
- multi-file: 4
- pkg-with-deps: 2
- provider-ext: 2

**Interaction tags**
- tool_only: 5
- slash_command: 4
- event_hook: 6
- ui_integration: 7
- provider: 2
- input_transform: 1

**Complexity**
- small: 3
- medium: 7
- large: 6

**I/O patterns**
- fs-heavy: 6
- network-heavy: 3
- ui-centric: 6
- cpu-heavy: 2
- os-heavy: 4

## Selected Extensions

| ID | Path | Runtime | Interaction | Capabilities | Complexity | I/O |
|---|---|---|---|---|---|---|
| permission-gate | `packages/coding-agent/examples/extensions/permission-gate.ts` | legacy-js | event_hook, ui_integration | exec, env | medium | ui-centric, os-heavy |
| protected-paths | `packages/coding-agent/examples/extensions/protected-paths.ts` | legacy-js | event_hook | read, write | small | fs-heavy |
| todo | `packages/coding-agent/examples/extensions/todo.ts` | legacy-js | tool_only, slash_command, ui_integration | read, write | medium | fs-heavy, ui-centric |
| hello | `packages/coding-agent/examples/extensions/hello.ts` | legacy-js | tool_only | env | small | ui-centric |
| antigravity-image-gen | `packages/coding-agent/examples/extensions/antigravity-image-gen.ts` | legacy-js | tool_only | http, write | medium | network-heavy |
| plan-mode | `packages/coding-agent/examples/extensions/plan-mode` | multi-file | slash_command, ui_integration | read | large | ui-centric |
| status-line | `packages/coding-agent/examples/extensions/status-line.ts` | legacy-js | event_hook, ui_integration | env | small | ui-centric |
| doom-overlay | `packages/coding-agent/examples/extensions/doom-overlay` | multi-file | ui_integration | env | large | cpu-heavy, ui-centric |
| sandbox | `packages/coding-agent/examples/extensions/sandbox` | pkg-with-deps | event_hook, slash_command, ui_integration | exec, read | large | os-heavy, fs-heavy |
| inline-bash | `packages/coding-agent/examples/extensions/inline-bash.ts` | legacy-js | input_transform | exec | medium | os-heavy |
| dynamic-resources | `packages/coding-agent/examples/extensions/dynamic-resources` | multi-file | event_hook | read | medium | fs-heavy |
| custom-provider-anthropic | `packages/coding-agent/examples/extensions/custom-provider-anthropic` | provider-ext | provider | http | large | network-heavy |
| custom-provider-qwen-cli | `packages/coding-agent/examples/extensions/custom-provider-qwen-cli` | provider-ext | provider | exec, http | large | network-heavy |
| with-deps | `packages/coding-agent/examples/extensions/with-deps` | pkg-with-deps | tool_only, slash_command | read, write | medium | fs-heavy |
| subagent | `packages/coding-agent/examples/extensions/subagent` | multi-file | tool_only, ui_integration | exec, read | large | cpu-heavy, os-heavy |
| git-checkpoint | `packages/coding-agent/examples/extensions/git-checkpoint.ts` | legacy-js | event_hook | exec | medium | fs-heavy |

## Checking an existing artifact checksum

The checksum is the content-only tree digest described above (file path + bytes, sorted by POSIX path).

One way to compute it (from repo root):

```bash
python - <<'PY'
import hashlib, os

ext_id = "todo"  # <-- set this
root = os.path.join("tests", "ext_conformance", "artifacts", ext_id)

files = []
for dirpath, dirnames, filenames in os.walk(root):
    dirnames.sort()
    for name in sorted(filenames):
        path = os.path.join(dirpath, name)
        rel = os.path.relpath(path, root).replace(os.sep, "/")
        files.append((rel, path))

h = hashlib.sha256()
for rel, path in sorted(files):
    h.update(b"file\0")
    h.update(rel.encode("utf-8"))
    h.update(b"\0")
    with open(path, "rb") as f:
        h.update(f.read())
    h.update(b"\0")

print(h.hexdigest())
PY
```

Compare the result with `items[].checksum.sha256` in `docs/extension-sample.json`.
Investigate mismatches rather than updating the manifest to match the local copy.

## Legacy Capture Normalization (bd-1oz)

The old runner wrote normalized artifacts alongside the raw capture outputs:
- `stdout.normalized.jsonl`
- `meta.normalized.json`
- `capture.normalized.log.jsonl`

Normalization rules (remove non-determinism, preserve semantics):
- Replace RFC3339 timestamp strings with `<TIMESTAMP>` and numeric `timestamp` fields with `0`.
- Rewrite absolute paths under the repo to `<PROJECT_ROOT>` and the legacy repo root to `<PI_MONO_ROOT>`.
- Rewrite `run-<uuid>` to `<RUN_ID>` and bare UUIDs to `<UUID>`.
- Rewrite mock OpenAI base URLs to `http://127.0.0.1:<PORT>/v1`.
- Rewrite `Total output lines: N` to `Total output lines: <N>`.

## Reading existing fixtures (bd-16n / bd-vbs)

- **Raw capture artifacts** (one directory per scenario run): `target/legacy_capture/<scenario_id>/<run_id>/`
  - `stdout.jsonl`, `stderr.txt`, `meta.json`, `capture.log.jsonl`
  - plus normalized siblings: `stdout.normalized.jsonl`, `meta.normalized.json`, `capture.normalized.log.jsonl`
- **Golden fixture outputs** (one file per extension): `tests/ext_conformance/fixtures/<extension_id>.json`
  - Schema: `pi.ext.legacy_fixtures.v1`
  - Captures provenance (legacy pi-mono HEAD, node/npm versions, manifest commit/checksum, etc.)

### Provenance

The sample set pins the legacy reference source via:

- `docs/extension-sample.json` → `source_commit` (pi-mono revision used to select the sample)
- `docs/extension-sample.json` → `items[].source.commit` + `items[].checksum.sha256` (per-extension provenance)

The recorded checkout information in each scenario’s `meta.normalized.json` includes:

- `pi_mono.head`
- `pi_mono.extension_path`
- `pi_mono.manifest_commit`
- `pi_mono.manifest_checksum_sha256`

The viewer reads `capture.log.jsonl` without running scenarios or rewriting fixtures.
Use `scripts/verify_local.sh` for maintained checks. The [fork scope](fork/README.md)
explains why these captures are not acceptance criteria.
