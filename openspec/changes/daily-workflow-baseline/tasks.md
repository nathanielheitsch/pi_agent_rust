# Execution tasks — bd-99sqz

See the [2026-12-21 checkpoint](../../../docs/fork/README.md#current-development-checkpoint--2026-12-21) for source `2eae90df9`, private evidence locations and measured limits. `negative.py` and `negative.log` in the interactive archive record rejection of mismatched and incomplete observations. Beads closure and spec archival remain separate.

## 1. Owner approval and fixture

- [x] 1.1 Owner approved: installed TypeScript Pi 1.8.0 with its usual plugins versus the default-feature Rust `--release` build. Use a disposable workspace and offline replay to launch, make two chained anchored edits, quit and resume.
- [x] 1.2 Document the sanitized fixture bytes, candidate PTY/replay tooling, and resumed-history assertion in `design.md`. This is a fixture contract, not a successful paired replay.

## 2. Measurement

- [x] 2.1 Runner worker: after fixture approval, implement the paired invocation and process-tree sampling. Demonstrate refusal to compare a mismatching or incomplete pair. Record exact commands, units and timing boundaries.
- [x] 2.2 Operator: run the paired comparison on the same quiet host; retain raw samples, provenance, correctness checks, failures and reproduction instructions. Do not optimize either implementation within this task.

## 3. Independent review

- [x] 3.1 Reviewer: inspect both configs and the raw evidence for equivalent work, process coverage and sampling bias. Report wins, losses and unknowns per metric; do not infer an overall speedup.
- [ ] 3.2 Coordinator: run the required local quality gate if implementation code changed. Close the Bead only with a valid evidence path and source SHA; otherwise record the blocker. Archive the spec after acceptance.

`POST.md` independently reproduces all nine interactive metrics. The gate passed. Formal closure still depends on reconciling the open `bd-h5dcd` and `bd-oz1sb` dependencies of `bd-99sqz`; the new replay does not change the results of earlier isolation experiments.
