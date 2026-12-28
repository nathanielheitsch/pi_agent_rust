# Headless Pi: secondary RPC benchmark

This is a separate workload from the interactive PTY baseline. It measures a
managed `--mode rpc` subprocess, not terminal rendering, the TypeScript SDK,
or Orca itself. The installed Orca structured chat adapter uses JSONL over
pipes, but also has host-specific discovery, version and extension requirements.
A successful direct RPC pair would not prove Orca can launch either binary.

## Offline check

```sh
python3 -IB scripts/perf/headless_rpc_benchmark.py --self-test
```

This is the only CLI mode. It uses short-lived Python pipe peers, fake samples
and synthetic messages, without starting Pi, Node, a listener or a benchmark.
It exercises command correlation, rejection of malformed frames, two tool
dialects, stale anchors, missing/reordered/failed edits, restart and restored
history, and invalid CPU/identity samples. It supplies no timing evidence.

## Select the external Pi release

For both terminal and RPC comparisons, use the latest published stable
`@earendil-works/pi-coding-agent` outside this checkout, with the owner's
usual settings and extensions. Never use vendored source, an extension
fixture, or a previous run's frozen installation as a fallback.

Before qualification, fetch the registry's latest release metadata on the
host, **outside** the isolated clients and timing window:

```sh
curl -fsS --max-time 15 'https://registry.npmjs.org/@earendil-works%2fpi-coding-agent/latest' |
  jq -er 'select(.name == "@earendil-works/pi-coding-agent") | .version'
```

Record that result as `LATEST_VERSION` and the lookup date. Supply the
external package directory containing `package.json` as `TS_PACKAGE`.
The host wrapper must obtain the version independently of the installation;
the offline driver checks agreement, not registry freshness. If the lookup
fails or the installation is behind, stop. Do not upgrade the user's tools
automatically. Pin that release and the resolved Node and CLI digests for
the entire series. Requalify if any input changes. Historical measurements
remain labeled with their original versions.

## Running a real pair

`scripts/perf/headless_rpc_benchmark.py` provides `Plan` and `paired` for a
**separately approved local host wrapper**. There is no automatic discovery,
unsandboxed client launch option or execution of an arbitrary adapter from the
command line. A profile, a sandbox file and an approval are not interchangeable.
The wrapper must establish the following before calling the driver:

1. Bind the exact Rust build and source receipt, external TypeScript release,
   Node binary, platform and dependency inventories, and review the command,
   effective settings, plugin payloads, tool surfaces and policy for each arm.
   Use the same quiet host and a single shared cache lease. Set umask `077`.
   Do not run concurrently with a build or worker load. Keep unrelated host
   credentials, real sessions and agent homes out of both arms.
2. Provision a distinct canonical `/private/tmp/<unique>` root per arm per pair,
   with empty `work`, `sessions`, `home`, `tmp` and a `profile` containing only
   approved settings/resources. The TS profile needs its pinned hashline `edit`
   implementation. Rust uses `hashline_edit` and `read` with `hashline: true`.
   For a daily-workflow comparison, qualify and measure the usual TypeScript
   plugins and the default-feature Rust build. A hashline-only TS profile
   can check the adapter, but cannot qualify or measure the daily incumbent.
   Bind the effective profile by reviewed digest, not a version label. Verify
   immutable inputs before and after execution. Use JSONL persistence in both.
   The TypeScript arm logs `pi-fold-active-context` status updates, including
   the one at shutdown, without answering them. Before the first `get_state`
   reply it also accepts one `pi-fold-context-event` capacity record for the
   fixture window, checking its session ID against the reply. Neither event
   counts as an acknowledgement. Dialogs and other UI requests fail the run.
3. Supply a reviewed, hash-pinned macOS `sandbox-exec` policy per root. It must
   exclude unrelated files, credentials, forks and nonfixture network access,
   permitting the pinned binaries/resources, private fixture writes and only
   the approved numeric loopback endpoint. The driver checks the policy hash,
   **not** its semantics. Use a trusted isolated host: the fixture endpoint
   uses a synthetic key, not authenticated client attribution. Do not reuse a
   previous client budget, control, policy approval or PTY qualification.
4. Pin `schema_sha256` per arm over UTF-8 canonical JSON of the ordered array of
   `[type, function.name, function.parameters]` from the approved Chat tool
   schemas (`canonical()` in the driver). Include any additional advertised
   tools. Pin the RPC surface, not a PTY capture: Rust can advertise both
   `xdev` and `submit_plan` alongside `read` and `hashline_edit`. Never silently
   drop extras. No additional calls are allowed. Report tool/profile differences
   with results. `fixture_id` binds
   common fixture and replay inputs. The wrapper, not the driver, verifies those
   input digests, lifetime count and host policy. The driver writes fixture
   bytes and a synthetic `models.json`, so leave both absent.

Example wrapper call, with `scripts/perf` on the wrapper's import path, after
those checks. Upper-case values are the wrapper's reviewed inputs; paths are
canonical `pathlib.Path` objects and hashes are lowercase SHA-256 hex.

```python
from headless_rpc_benchmark import Plan, external_pi_cli, paired

CLI = external_pi_cli(TS_PACKAGE, LATEST_VERSION)

pair = {
    "rust": Plan("rust", RUST_ROOT, ((PI, PI_SHA),), RUST_POLICY, RUST_POLICY_SHA,
                 RUST_SCHEMAS, PORT, FIXTURE_SHA, RUST_PROFILE_SHA),
    "typescript": Plan("typescript", TS_ROOT, ((NODE, NODE_SHA), (CLI, CLI_SHA)),
                       TS_POLICY, TS_POLICY_SHA, TS_SCHEMAS, PORT, FIXTURE_SHA,
                       TS_PROFILE_SHA),
}
qualification = paired([pair], NEW_PRIVATE_SUMMARY_PATH,
                       typescript_package=TS_PACKAGE, latest_version=LATEST_VERSION)
```

One qualification pair costs **four client lifetimes** (fresh + explicit
`--session` restart per arm). Review its raw evidence before seeking a separate
measurement run. For measurements keep the qualified builds, profiles, tool
schemas and fixture unchanged. Predeclare fresh pairs (up to 50); order
alternates Rust-first then TS-first. Do not pool qualification or interactive
samples, silently retry, or replace failed pairs. Cache state is
fresh per workspace, not proven OS-cold. A long-lived multi-prompt server or
concurrent chats require distinct protocols; neither is measured here.

## Observations and rejection criteria

- `ready_s`: before spawn to the matching successful `get_state` receipt with
  the expected model, idle flags, absolute session file and session ID. On
  restart `history_s` additionally requires `get_messages` with the original
  prompt, all three assistant calls, exact successful tool results and reply.
- `ack_s`, `first_text_s`, `agent_end_s`, `settled_s`: from prompt write to
  `started` acknowledgement, first nonempty assistant text delta, `agent_end`,
  and a subsequent idle `get_state`. `streamingBehavior` is `followUp`. The
  fixture emits text only **after** the tools, so this is not first-token
  latency for an ordinary prose prompt. All clocks are monotonic seconds.
- Read → anchored draft-to-review edit → second edit with the **returned**
  anchor → final reply. Check provider requests, RPC tool start/end IDs, args,
  statuses, outputs, raw draft/intermediate/final bytes and persisted JSONL.
  Restart after EOF and process-group exit. Require the same file, session ID,
  cwd and history, a unique sentinel reaching the provider, no new tool call,
  a streamed sentinel reply, final persisted history and unchanged final bytes.
- Five seconds idle after each settled turn. `/bin/ps` snapshots roughly every
  100 ms plus collection time, and a final idle sample. `cpu_through_idle_s`
  is sampled through idle. `root_user_s` and `root_system_s` are root `wait4`
  CPU through exit; sum these across both phases, never add the samples to
  that sum. RSS is bytes, sampled peak and idle, not exact high-water or
  private memory. The driver and fixture server are excluded. PID, start time
  and process group must remain stable. Reject observed
  helpers; sampling cannot rule out short-lived helpers, hence fork denial.
- Each client has a 30-second protocol budget; bounded cleanup is additional.
  Frames are limited to 1 MiB each, 8 MiB total and 10,000 per phase. Stderr is
  drained separately (last 64 KiB retained). Forced termination invalidates
  the arm. Preserve failures and investigate unresolved resources before reuse.

The summary and its `.NN.<arm>.json` raw siblings are created exclusively.
All arms must have fresh directories and unused raw paths before the first
client starts. Retry, compaction or failover events invalidate the turn.
Each arm summary includes the SHA-256 of its raw file, including on a protocol
failure. Check it before relying on the record.
Review raw frames, requests, provider SSE, byte snapshots, session files,
process samples, errors and exit status. Keep these private, including failed
fixtures. `complete` is protocol completion only; `comparison_allowed` stays
false. Report paired medians and per-pair differences only after independent
review of the complete authorized sample, resource scope and input equivalence.
The harness does not declare a winner or change the interactive baseline.
