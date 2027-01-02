# `tests/historical/` — archived test targets

Cargo autodiscovery only builds test targets at `tests/*.rs` (or `tests/<dir>/mod.rs`
reached by a `#[path]` module). A file placed here with no module referencing it is
therefore **not** a test target: it stays in the repo as a record and never runs.

Rules for this directory:

- Sources land here **unchanged**, at their original file name. Archiving is a scope
  change, not an edit: nothing here gets rewritten, skipped, or weakened in place.
- Nothing here is a product acceptance criterion. The authoritative gate is
  `scripts/verify_local.sh`; it never references this directory (`grep -c
  'preflight_dsr_recipe\|check_rch_artifact_sync\|require-rch' scripts/verify_local.sh`
  is 0).
- Nothing here is ever deleted. To restore coverage, move the file back to `tests/` and
  re-add its stem to `tests/suite_classification.toml`.
- `scripts/check_traceability_matrix.py` enumerates top-level `tests/*.rs` only, so these
  files are neither "unclassified" nor "phantom" entries.

## Disposition of each archived target

| Target | Why archived | Evidence |
|---|---|---|
| `ci_strict_gates_validation.rs` | CI gate-policy validation for the retired GitHub Actions / strict-drop-in program. | AGENTS.md: "NEVER use GitHub Actions for this repository"; workflow files are non-authoritative. |
| `non_mock_compliance_gate.rs` | Strict no-mock certification gate from the retired QA program. | `docs/testing-policy.md` historical-material notice; no live product acceptance criterion. |
| `qa_certification_dossier.rs` | QA dossier generation for the retired certification program. | Same; `docs/qa-runbook.md` is a historical record. |
| `qa_docs_policy_validation.rs` | Docs-policy validation tied to the certification program's dossier requirements. | Same. |
| `traceability_staleness.rs` | Traceability-matrix staleness guard. | AGENTS.md: `scripts/check_traceability_matrix.py` "is a historical diagnostic, not a product acceptance gate". |
| `dsr_recipe_preflight_test.rs` | Asserts shape/structure/validation of `scripts/perf/preflight_dsr_recipe.sh`. Doodlestein Self-Releaser is retired as an authority in this fork; its four `rch exec` lanes refuse with exit 103 on this host, so the recipe it preflights cannot run here. | AGENTS.md "Doodlestein Self-Releaser (`dsr`) is retired as an authority here"; the script was retired on 2027-01-02 under owner approval (bd-xh0cq) and remains in Git history. |
| `rch_artifact_sync_preflight.rs` | Asserts behavior of `scripts/check_rch_artifact_sync.py`, an inherited artifact of the retired RCH remote-compilation transport. | AGENTS.md "RCH — Retired Transport (Historical)": that script and any `--require-rch` flags "are inherited artifacts of that retired program, not gates". No daemon, registered worker, or canonical project root exists on this host. The script was retired on 2027-01-02 under owner approval and remains in Git history. |
| `ci_full_suite_gate.rs`, `e2e_replay_bundles.rs`, `release_evidence_gate.rs`, `sec_traceability_matrix.rs` | Archived earlier under the same program (pre-existing in this directory). | Same disposition rules apply. |

The scripts these tests exercised stayed at their original paths until the owner retired them:
`scripts/perf/preflight_dsr_recipe.sh`, `scripts/release_gate.sh`, and `scripts/check_rch_artifact_sync.py`
were removed on 2027-01-02 under explicit owner approval (bd-xh0cq) and remain in Git history.
What is retired is their status as
evidence. No product behavior test lives in this directory — every archived target checks
a gate script, a policy document, or a certification artifact, not runtime product code.
