# Paired comparison design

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

## Risks / Trade-offs

A replay adapter or PTY probe that one client cannot support is a blocker, not grounds to substitute a cheaper task. Background indexers, cache warmth and sampling intervals can obscure small differences; do not generalize beyond this fixture and host. The local product gate remains `scripts/verify_local.sh`, not OpenSpec validation.
