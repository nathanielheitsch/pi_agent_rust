# Execution tasks — bd-99sqz

These are proposed assignments, not completed work. Beads tracks ownership and blockers; keep evidence with the run.

## 1. Owner approval and fixture

- [ ] 1.1 Coordinator: confirm the incumbent executable/configuration, intended Rust build, representative fixture and replay approach with the owner before dispatch.
- [ ] 1.2 Fixture worker: identify existing PTY/replay and performance tooling; provide sanitized fixture inputs, expected file bytes and a check for both edits in resumed history. No production changes.

## 2. Measurement

- [ ] 2.1 Runner worker: after fixture approval, implement the paired invocation and process-tree sampling. Demonstrate refusal to compare a mismatching or incomplete pair. Record exact commands, units and timing boundaries.
- [ ] 2.2 Operator: run the paired comparison on the same quiet host; retain raw samples, provenance, correctness checks, failures and reproduction instructions. Do not optimize either implementation within this task.

## 3. Independent review

- [ ] 3.1 Reviewer: inspect both configs and the raw evidence for equivalent work, process coverage and sampling bias. Report wins, losses and unknowns per metric; do not infer an overall speedup.
- [ ] 3.2 Coordinator: run the required local quality gate if implementation code changed. Close the Bead only with a valid evidence path and source SHA; otherwise record the blocker. Archive the spec after acceptance.
