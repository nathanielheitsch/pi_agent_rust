# Compare the daily Pi workflow

## Why

The fork's first goal is to be faster and use fewer resources than the owner's TypeScript Pi, not merely to compile. Historical startup figures and Rust-only tests do not answer whether it improves the same editing session today.

## What Changes

- Define one local comparison: open the interactive prompt, make two chained hash-anchored edits, exit, and resume the same session.
- Record equivalent outcomes before comparing time to a usable prompt, memory, or CPU. Publish losses and inconclusive runs as such.
- This proposal authorizes **no** benchmark run until the owner approves the workflow and incumbent configuration. Execution is tracked in Bead `bd-99sqz`.

## Capabilities

### New Capabilities

- `workflow-comparison`: reproducible, paired evidence for local coding workflows.

### Modified Capabilities

None.

## Impact

Benchmark fixtures, a local runner and its evidence only. No runtime changes, paid provider calls, optimization, plugin removal, release claims, or release gates. A plugin-free binary is a separate product change.
