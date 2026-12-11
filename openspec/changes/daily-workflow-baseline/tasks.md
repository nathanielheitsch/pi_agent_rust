# Execution tasks — bd-99sqz

These are proposed assignments, not completed work. Beads tracks ownership and blockers; keep evidence with the run.

## 1. Owner approval and fixture

- [x] 1.1 Owner approved: installed TypeScript Pi 1.8.0 with its usual plugins versus the default-feature Rust `--release` build. Use a disposable workspace and offline replay to launch, make two chained anchored edits, quit and resume.
- [x] 1.2 Document the sanitized fixture bytes, candidate PTY/replay tooling, and resumed-history assertion in `design.md`. This is a fixture contract, not a successful paired replay.

## 2. Measurement

- [ ] 2.1 Runner worker: after fixture approval, implement the paired invocation and process-tree sampling. Demonstrate refusal to compare a mismatching or incomplete pair. Record exact commands, units and timing boundaries.
- [ ] 2.2 Operator: run the paired comparison on the same quiet host; retain raw samples, provenance, correctness checks, failures and reproduction instructions. Do not optimize either implementation within this task.

## 3. Independent review

- [ ] 3.1 Reviewer: inspect both configs and the raw evidence for equivalent work, process coverage and sampling bias. Report wins, losses and unknowns per metric; do not infer an overall speedup.
- [ ] 3.2 Coordinator: run the required local quality gate if implementation code changed. Close the Bead only with a valid evidence path and source SHA; otherwise record the blocker. Archive the spec after acceptance.
