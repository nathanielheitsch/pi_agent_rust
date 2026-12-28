# Adaptive paging: retired experiment (bd-jtpnj)

**Decision: keep native lossless folding and stop adaptive paging.** Do not
build a durable evidence index, change session formats, or hide tool output
behind a reader. The experiment never changed live requests. Its last complete
source, fixtures, specification, detailed measurements and reproduction steps
are in Git at `8707d95a3` under the original paths, including this document.

## What the experiment established

- **Space, not quality.** Simulated paging reached the target in 64 of 76
  tool-heavy pressure events (84.2%) and 0 of 11 text-heavy events. These
  were repetitive synthetic fixtures, not user sessions. No live model tested
  whether shorter prompts improved recall, coding correctness, cost or speed.
  Rewriting early messages could also invalidate cached prefixes.
- **Overhead.** Deferring tokenization and skipping ineligible requests helped
  on protected inputs. That did not measure live retrieval. A routed reference
  cost 70 O200k / 74 Cl100k tokens in one example, versus 33 / 34 assumed
  by the simulator. The opportunity rate was not repriced.
- **Identity is not origin.** JSONL and SQLite could recover an early result
  under two folds. But a complete read, a forwarded result and a rewritten
  partial read could yield identical v4 rows in a controlled fixture. A match
  cannot establish that a newer read safely supersedes an earlier one.
- **Bounded work matters.** The prototype refused a branch at 2,049 ancestry
  rows after succeeding at 2,048. That was a probe limit, not a limit on
  native folding. Adding persistent provenance and branch validation is not
  justified by the evidence of benefit.

The maintained tests still compare provider inputs with reopened history,
including native tools, interrupted streams, overflow recovery and manual
fold/unfold. They test persistence, not model quality.

## What would justify more work?

Start with a long-task comparison using existing folding. Give the agent a
durability constraint, reject an approach, then change the objective from
throughput to resume latency. After tool noise, a fold and restart, check
whether it follows the correction, honors durability, avoids repeating the
rejected work, cites the earlier measurement, refreshes stale edit anchors
and finishes with a verified patch. Include a text-heavy case and check that
sibling branches reveal nothing. Compare equivalent tasks with and without
folding where they fit; record correctness first, then cost and time.

Only pursue a remedy for an observed failure. Candidates, in order:

1. Descriptive fold briefs for decisions, failed attempts and open questions.
2. Branch-local task state for current objectives and constraints. New user
   corrections must supersede old notes.
3. Bounded inspection of existing folds when full restoration is excessive.

These are hypotheses, not a new implementation plan. Preserve exact restoration
and treat historical material as evidence, never fresh instructions or edit
authority. Reconsider paging only if simpler fixes fail on representative
tasks and the expected quality benefit warrants the storage and privacy costs.
