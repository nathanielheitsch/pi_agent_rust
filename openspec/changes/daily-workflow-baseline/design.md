# Paired comparison design

## Execution checkpoint — 2026-12-17

Offline qualification and ten alternating measured pairs subsequently completed
with native returned anchors and resumed tool history, using an earlier
native-defaults Rust build and TypeScript Pi 1.8.0 with 11 extensions. Rust won
startup, RSS and CPU but lost edit-turn and resumed-reply latency on this fixture.
Exact source/build identities, method, limitations and raw results are retained at
`/Users/nathanielheitsch/orca/archives/pi_agent_rust/native-defaults-20261217T132359Z-BmrNm4/RESULTS.md`.
This is not a timing result for the later shared-configuration build.
The earlier policy failures below remain historical results, not current
client eligibility or authorization for another run.

## Context

Use the owner's actual TypeScript Pi executable and enabled feature set, not a bare Node process. Test a locally optimized Rust build using the configuration intended for daily use. Do not silently switch to a faster build profile or disable features in one arm.

## Goals / Non-Goals

Measure a session the owner recognizes. This is a warm-filesystem, fresh-process comparison, not a cold-boot, network, model-quality, or universal platform benchmark.

## Decisions

- Record the host/OS, tool and runtime versions, Rust SHA, dirty state, build command/profile/features, binary identities, enabled plugins/tools, replay fixture identity, and sampling method. Copy sanitized settings into disposable roots; do not modify or publish the owner's real workspace, sessions, credentials, or transcripts.
- In both interactive clients, drive a PTY and replay the same model decisions locally. Readiness is the first editable prompt that accepts a probe keystroke, not process spawn or `--version`. Derive anchors from each client's real output rather than replaying IDs from the other client.
- Start from identical fixture bytes and independent session directories. Read a file; edit one anchored line; use the returned anchors for a second edit without re-reading. Compare the file bytes to a fixed expected file. Restart the same client and prove both edits remain in the resumed session (not merely on disk).
- Run a warm-up pair, then at least ten measured pairs in one invocation, alternating which implementation runs first. Use a fresh working copy per arm and pair. Record every attempt; no dropping slow runs. Report initial time-to-prompt, idle RSS at a fixed interval after readiness, sampled peak RSS, and cumulative user + system CPU for the timed workflow including resume. Use the same process-tree boundary and include helper processes on both sides. Exclude the shared replay driver from both; disclose sampling limitations.
- Save raw per-pair measurements with units and the reproduction command. Report absolute medians, spread and paired differences. If arms disagree on correctness, a helper cannot be accounted for, or a metric is missing, name the limitation and withhold the affected comparison.

## Candidate fixture and preflight hold

Fixture contract (UTF-8, byte-for-byte, LF line endings, no BOM): create `fixture.txt` with bytes `header\nstate=draft\nfooter\n` (26 bytes). Initial operation: call the client's `read` once on that path with Rust `hashline: true`; take the line-2 anchor exactly from this actual client result and replace it with `state=review`. Expected intermediate bytes are `header\nstate=review\nfooter\n` (27 bytes). Take the fresh line-2 anchor exactly from the successful first edit result and replace it with `state=final` without another read. Expected final bytes are `header\nstate=final\nfooter\n` (26 bytes). Anchor strings are intentionally runtime-derived; a replay fixture or driver must not invent or hardcode them. Assert intermediate and final bytes immediately after their respective writes. Do not treat reusing the first anchor as a successful second edit.

Client/tool paths: on Rust, the native registry exposes `read` (schema field `hashline: true`) and `hashline_edit` in `src/tools.rs`; on TypeScript Pi, the installed `pi-hashline-edit@0.9.0` package is listed by `pi list` and its `index.ts` registers hashline overrides named `read` and `edit`. Its `src/read.ts` formats `LINE#HASH:` output and `src/edit-response.ts` returns an `--- Anchors A-B ---` block on changed edits. The actual attempt must capture the read and first-edit tool results and pass their anchors through unchanged. A local request/replay adapter must produce identical model decisions in each client's own tool dialect; the existing Rust VCR setup is in `tests/common/harness.rs`, and its FTUI launch/cassette/resume references are in `tests/e2e_ftui.rs`. `tests/common/tmux.rs` supplies isolated tmux PTY launch, literal key input, and pane capture, but currently resolves the Rust test binary by default. These are starting points, not an existing verified adapter for the installed TypeScript executable.

Readiness is observed in the PTY: start the clock immediately before launching the client. Wait for the actual editable prompt, send a harmless unique probe keystroke, and record readiness when it appears in the editor. Clear it without submitting. Do not use the Rust FTUI startup banner alone as readiness. For resume validation, restart the same client/session and send a unique sentinel prompt to the offline replay provider. Capture the resulting post-resume request's conversation history and assert, in original order, both assistant tool calls, their matching tool-call IDs, and their successful tool results (including the first edit's anchors); also require the second call's anchor to equal the first result's fresh line-2 anchor. A visible old user/assistant message or a file on disk is insufficient. Existing `e2e_ftui_continue_reopens_the_previous_session` proves prior prompt/response display only; it does not inspect resumed tool-call/result history.

Feasible negative controls for the untimed preflight: (1) submit the original pre-edit anchor as the second edit and require an error plus unchanged intermediate bytes; (2) submit a line-2 anchor with a deliberately incorrect hash and require an error plus unchanged initial bytes; (3) omit or corrupt the replayed first tool result and require the adapter to refuse to issue the second edit. These controls must not be folded into timed runs.

**Native anchor prerequisite (`bd-t2xdz`):** Rust's fresh post-edit anchors
landed and passed the local gate at `7ce2a6b69`. The real pair must still
demonstrate that each client's second edit uses its own returned anchor.
Do not add a read or compute an anchor in the driver.

**Historical preflight assumptions (before the 2026-12-17 qualification):** no two-client offline replay adapter had been demonstrated; specifically unverified were the Rust/TypeScript PTY launcher integration, common deterministic tool-call response delivery, prompt probe mechanics, and access to the post-resume provider request history without reading or exporting user transcripts. If the sentinel request does not expose the history, use isolated test instrumentation around the local replay endpoint, not private session files. No timed run or model/provider call is part of this fixture preflight.

## Untimed qualification before the baseline

The approved Rust arm is the default-feature `--release` build, not `dist`. The TypeScript
baseline is installed Pi 1.8.0 with the owner's usual enabled plugins. A synthetic profile
containing only `pi-hashline-edit` may qualify the adapter, but is **not** the approved timed
incumbent. If the usual plugin set cannot run offline, record the blocker; any alternative
timed setup needs explicit approval and a separate label.

**Historical confinement checkpoint (before client-specific qualification):**
The original policy remained blocked on macOS (`bd-oz1sb`). The 2026-12-16 native matrix
passed eight filesystem/environment cases. The ninth stopped resolving
`localhost` before connect, so neither allowed nor denied target traffic was
observed. A separate, single numeric probe on 2026-12-17 UTC reached
`127.0.0.1:61249` and received the expected ACK. Connect to the live
`:61250` control returned `EPERM` with no target accept. The target exited
0 but the supervisor exited 2 before live correlation: Python reported
`LC_CTYPE=C.UTF-8` in addition to the five configured launch variables.
The recorded socket tuples match on offline inspection. That does not
clear the environment check, the hostname failure, or client eligibility.
Both probe authorizations are consumed.

The replay server can bind an explicit numeric loopback port. For policy-bound
runs, supply the exact permitted port and fail on conflict; never substitute
an ephemeral port or widen the network grant. Synthetic self-tests can still
use OS-assigned ports. At that checkpoint neither runtime had qualified under
that policy; no real-client comparison or timing had been established.

Before launching either client, use a child-only sandbox with an allowlisted environment,
disposable config and workspace, fake credentials, and outbound access restricted to the
specific loopback fixture endpoint. Verify the boundary with harmless local canaries for
permitted loopback and denied writes outside the disposable root and denied other endpoints.
Do not fall back to an unsandboxed run. Before timing, prove readiness in the actual editor
with terminal echo disabled and a unique probe insertion and removal without submission.
A synthetic editor test qualifies the PTY helper only; it does not qualify either client.

## macOS resource measurement

Use a fixed idle sample five seconds after editor readiness and sample the client process
tree at a nominal 100 ms cadence through exit and resume. Record actual timestamps, gaps,
PID plus process start identity, and RSS units. Sum each live client or helper once at each
sample (not the separate replay or sampling process); report sampled peak RSS, not an exact
high-water mark or unique physical bytes. Keep the same sampling overhead on both arms.

Use one macOS `wait4` result for each root launch, including the resumed root; sum their
user and system CPU in seconds. The synthetic macOS canary confirmed this includes
descendants that the root and intermediate processes wait for, including a short-lived
child missed by process-table sampling. Do not reap the root with `poll`/`wait` first,
or add helper or sampled CPU to the root `wait4` total. Treat Darwin `ru_maxrss` as bytes
for the root exit record; it is not the sampled aggregate of `ps rss` in KiB.

Confirm the real clients' helper lifecycles before calling the result total workflow CPU.
Do not assume exited, detached, or reparented helpers were accounted for. If complete
accounting cannot be demonstrated for an arm, report the observed samples and withhold
the total CPU comparison.

## Risks / Trade-offs

A replay adapter or PTY probe that one client cannot support is a blocker, not grounds to substitute a cheaper task. Background indexers, cache warmth and sampling intervals can obscure small differences; do not generalize beyond this fixture and host. The local product gate remains `scripts/verify_local.sh`, not OpenSpec validation.
