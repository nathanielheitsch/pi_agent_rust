# Test quarantine audit — docs-artifact meta-tests (2027-01)

Task: quarantine integration test files whose tests only validate historical
docs/ governance artifacts (schema ids, tier ordering, file existence,
freshness timestamps, ledger shapes), and repair `tests/suite_classification.toml`.

Method:

1. Candidate list = union of
   `grep -l 'CONTRACT_PATH\|EVIDENCE_PATH\|docs/contracts\|docs/evidence' tests/*.rs`
   and the name-pattern sweep (`dropin_*`, `franken_node_*`, `*closeout_gate*`,
   `*_evidence*`, `evidence_*`, `*ledger*`, `*waiver*`, `readme_*`, `*taxonomy*`,
   `*rubric*`, `*dossier*`, `*manifest*`, `*retention*`, `*freshness*`,
   `*inventory*`, `*provenance*`, `*classification*`, `*_matrix*`, `*_bundle*`,
   `*_audit*`, `certification*`, `non_mock_rubric*`, `sequential_budget_gate*`,
   `conformance_regression_gate*`, `ci_*`) — 83 files.
2. Every candidate was read far enough to classify. MOVE bar (strict): EVERY
   test merely asserts docs/governance artifact shape, existence, schema ids,
   ordering, or freshness; zero `pi::` product-code calls; zero binary spawns;
   zero fixtures/network driving product behavior. Ambiguous => KEEP.
3. Precedent applied: `tests/historical/README.md` — archived targets check
   "a gate script, a policy document, or a certification artifact, not runtime
   product code"; sources land unchanged and are never deleted.

Result: **45 files moved** (`git mv`, byte-identical, verified by
`git diff --cached -M --stat`: 45 files changed, 0 insertions, 0 deletions),
**39 kept** (38 candidates + `cross_surface_parity`, reviewed on instruction),
**440 `#[test]`/`#[tokio::test]` fns moved** out of the gate's test-binary set.

Test-target counts (`cargo metadata --no-deps`, test-kind targets):

- before: **417**
- after: **372** (drop = 45 = number of moved files; no moved file remains a target)

`cargo fmt --check`: pass.

## MOVE — `tests/*.rs` -> `tests/historical/` (45 files, 440 tests)

All of these load JSON/markdown artifacts (docs/ contracts, evidence ledgers,
runbooks, script text, replay bundles, conformance reports) and assert
structure/existence/schema ids/ordering/freshness. Zero `pi::` calls, zero
binary spawns, zero fixtures driving product behavior.

| File | Tests | Rationale |
|---|---|---|
| `ci_artifact_retention` | 8 | Asserts runbook/run_all.sh text, replay-bundle schema, diagnostics artifacts; precedent: archived gate-script tests. |
| `conformance_regression_gate` | 12 | Compares stored `tests/ext_conformance/reports/*.json` pass rates against baseline; precedent: `release_evidence_gate.rs` archived for the same conformance-evidence role. |
| `context_intelligence_closeout_gate_contract` | 4 | docs/ contract+evidence JSON schema/purpose checks. |
| `cooperative_priority_lane_evaluation` | 3 | docs/evidence JSON field checks. |
| `cross_surface_swarm_conformance_matrix` | 3 | docs/evidence matrix JSON schema/surface checks. |
| `e2e_replay_bundle_validation` | 35 | Same bead (bd-1f42.8.7) and artifact set as already-archived `e2e_replay_bundles.rs`; validates replay manifest/script text. |
| `fourth_wave_self_healing_closeout_gate_contract` | 6 | docs/ contract+evidence+runbook+README checks. |
| `franken_node_benchmark_resource_gate_contract` | 12 | docs/ contract JSON schema/workload-class checks. |
| `franken_node_claim_contract` | 7 | docs/ contract JSON tier-order checks. |
| `franken_node_compatibility_doctor_contract` | 12 | docs/ contract JSON class-id checks. |
| `franken_node_deterministic_replay_contract` | 12 | docs/ contract JSON checks. |
| `franken_node_event_loop_io_parity_contract` | 10 | docs/ contract JSON checks. |
| `franken_node_executable_conformance_harness_contract` | 5 | docs/ contract JSON checks. |
| `franken_node_kernel_extraction_boundary_manifest` | 13 | docs/ manifest JSON module-boundary checks. |
| `franken_node_migration_assistant_contract` | 13 | docs/ contract JSON checks. |
| `franken_node_multi_tier_execution_contract` | 12 | docs/ contract JSON tier checks. |
| `franken_node_package_interop_contract` | 11 | docs/ contract JSON scenario checks. |
| `franken_node_practical_finish_contract` | 10 | docs/ contract JSON gate-contract checks. |
| `franken_node_remediation_backlog_contract` | 11 | docs/ contract JSON telemetry-source checks. |
| `franken_node_runtime_integration_contract` | 11 | docs/ contract JSON crate-dep checks. |
| `franken_node_runtime_substrate_contract` | 10 | docs/ contract JSON workload-id checks. |
| `franken_node_security_sandbox_contract` | 10 | docs/ contract JSON checks. |
| `franken_node_semantic_compat_contract` | 19 | docs/ contract JSON matrix checks (+ e2e_results artifact existence). |
| `franken_node_shadow_canary_rollout_contract` | 12 | docs/ contract JSON state checks. |
| `franken_node_unified_test_certification_contract` | 12 | docs/ contract JSON dimension-id checks. |
| `non_mock_rubric_gate` | 24 | Validates docs/non-mock-rubric.json + coverage-baseline-map + testing-policy + suite_classification shapes and src path existence; precedent: `non_mock_compliance_gate.rs` archived (same retired rubric program). |
| `nrun_evidence_protocol` | 8 | docs/ contract+evidence JSON; file-local statistical verification math only. |
| `perf_drift_watch` | 7 | docs/ contract+evidence JSON; file-local CUSUM/BOCPD math on stored series only. |
| `proof_carrying_swarm_test_fabric_closeout_gate_contract` | 7 | docs/ contract+evidence+runbook+README checks. |
| `provider_discrepancy_classification` | 24 | docs/provider-discrepancy-classification.json + artifact-contract structure only (the `common::TestHarness` import is unused; no product behavior exercised). |
| `release_evidence_ledger` | 7 | docs/ ledger contract+evidence checks + `.beads/issues.jsonl` owning-bead existence cross-reference. |
| `remote_validation_proof_ledger_contract` | 4 | docs/ contract + README index + golden_corpus examples.json checks. |
| `runtime_intelligence_closeout_gate_contract` | 7 | docs/ contract+evidence+runbook+README checks. |
| `semantic_context_graph_contract` | 7 | docs/ contract JSON checks. |
| `semantic_workspace_graph_contract` | 6 | docs/ contract JSON + README evidence checks. |
| `sequential_budget_gate` | 7 | docs/ contract+evidence JSON; file-local sequential-test math only. |
| `startup_benchmark` | 4 | docs/ contract JSON + file-local percentile/bootstrap math + mock-artifact verification; no benchmark binary is spawned. |
| `swarm_progress_slo_closeout_gate_contract` | 7 | docs/ contract+evidence+runbook+README checks. |
| `swarm_progress_slo_contract` | 6 | docs/ contract JSON checks. |
| `swarm_replay_closeout_gate_contract` | 4 | docs/ contract+evidence JSON checks. |
| `swarm_replay_trace_contract` | 8 | docs/ contract + trace-fixture shape validation; fixtures are validated, never drive product code. |
| `validation_broker_closeout_gate_contract` | 4 | docs/ contract+evidence JSON checks. |
| `validation_broker_contract` | 13 | docs/ contract+evidence+runbook+README checks. |
| `variance_gating` | 6 | docs/ contract JSON checks + file-local noise-score math. |
| `waiver_ledger` | 7 | docs/ waiver ledger + evidence JSON checks. |

Total moved tests: **440**.

## KEEP — product behavior exercised (39 files)

| File | Reason kept |
|---|---|
| `baseline_modeling_evidence` | Calls `pi::connectors::http`, `pi::extensions`, `pi::tools::ToolRegistry`. |
| `bayesian_explanation_evidence` | Same product calls as above. |
| `bench_schema` | Task-named keep; 13 product-code hits (bench schema against product types). |
| `capability_denial_matrix` | Drives `pi::tools::ToolRegistry` + extension runtime. |
| `ci_cross_platform_matrix` | Spawns `which` (binary spawn); validates QA matrix artifact generation, not pure docs shape. Ambiguous => keep. |
| `ci_evidence_bundle` | Spawns `git` to validate evidence freshness/history; binary spawn. |
| `clean_release_commit` | Drives `common::TestHarness` + `validate_jsonl_v2_only` + spawns python3; exercises harness behavior. |
| `conformal_budget_calibration` | Calls `pi::package_manager::hex_encode`. |
| `counting_taxonomy_contract` | Runs `scripts/ci/generate_parity_evidence.py` + validator (process spawns) beyond artifact shape. Ambiguous => keep. |
| `cross_surface_parity` | Reviewed on instruction: exercises `pi::error`/`pi::session`/`pi::model` parity behavior (59 tests). Stays. |
| `dropin_config_differential` | `pi::config` parity behavior — stays per task rule (parity PROGRAM retired, parity behavior tested natively). |
| `dropin_extension_ui_differential` | Spawns the real `pi` binary (`CARGO_BIN_EXE_pi`). |
| `dropin_rpc_differential` | Spawns the real `pi` binary over RPC. |
| `dropin_session_error_parity` | `pi::error` + `pi::session` parity behavior. |
| `dropin_slash_differential` | `pi::interactive::SlashCommand` behavior. |
| `dropin_tool_io_differential` | `pi::tools` + `pi::sse` tool I/O parity. |
| `e2e_agent_loop` | E2E agent loop over product code (12 product hits). |
| `e2e_artifact_retention_triage` | Drives `TestHarness` logging/redaction/artifact-index behavior; more than docs-shape assertions. Ambiguous => keep. |
| `e2e_cli` | 50 product-code hits; core CLI e2e. |
| `ext_conformance_generated` | `pi::extensions` runtime + git spawns. |
| `ext_conformance_matrix` | `pi::extension_conformance_matrix` + `pi::extension_inclusion`. |
| `ext_provenance_verification` | `pi::conformance::snapshot` product module. |
| `extension_lockfile_provenance` | `pi::package_manager` behavior. |
| `extensions_manifest` | `pi::extensions` PROTOCOL_VERSION behavior. |
| `franken_node_compat_harness` | Spawns node runtime against fixtures; drives runtime behavior. |
| `incident_evidence_bundle` | `pi::extensions` behavior. |
| `incident_evidence_bundle_sec53` | `pi::extensions` + risk-action behavior. |
| `ledger_calibration_sec35` | `pi::connectors`/`pi::extensions`/`ToolRegistry` behavior. |
| `node_bun_api_matrix` | `pi::extensions_js` + Bun.spawn product matrix. |
| `perf_budgets` | `pi::perf_build` product module + git spawns. |
| `provider_factory` | `pi::providers` factory behavior. |
| `provider_smoke_matrix` | Task-named keep; product smoke matrix (7 hits). |
| `readme_evidence_checker` | Spawns python3 `scripts/check_readme_evidence_freshness.py`; tests an on-disk script's behavior, not just artifact shape. Ambiguous => keep. |
| `readme_tool_inventory` | Calls `pi::xdev::default_tier`/`default_enabled_tools`; README checked against the product's own tier table (product is source of truth). |
| `release_readiness` | `pi::semantic_workspace_graph` constants + git spawns. |
| `runtime_risk_quantile_evidence` | `pi::connectors`/`pi::extensions`/`ToolRegistry` behavior. |
| `semantic_workspace_graph_builder` | Task-named keep; 16 product hits (builder behavior). |
| `swarm_replay_ingestor` | `pi::swarm_replay` product module. |
| `validate_e2e_artifact_schema` | Exercises `common::logging` validation/redaction + harness log behavior beyond docs-shape assertions. Ambiguous => keep. |

## Suite classification repair

`tests/suite_classification.toml` before: 5 listed files missing from
`tests/` top level, 42 on-disk files unclassified. After: every one of the
372 remaining `tests/*.rs` files is listed exactly once; no missing entries;
all three suites non-empty (unit 154, vcr 160, e2e 58). Python validation
(tomllib parse + on-disk cross-check) passes.

Removed: the 45 moved files plus the 5 stale entries (`ci_full_suite_gate`,
`e2e_replay_bundles`, `release_evidence_gate` — all verified present under
`tests/historical/`; `sec_traceability_matrix`, `self_update` — same).

Newly classified (42), per `docs/testing-policy.md`:

- **unit (21):** `browser_pointer`, `browser_semantic_selectors` (active tests
  are option/schema/mock-refusal validation with no peers or network; live
  Chromium tests are `#[ignore]`d; precedent `browser.rs`/`browser_remote_pointer` = unit),
  `eval_async_js`, `eval_bridge_ownership`, `eval_browser_prelude`,
  `eval_cell_imports`, `eval_data_modules`, `eval_display`, `eval_file_js`,
  `eval_js_packages`, `eval_live_display`, `eval_module_reload`, `eval_modules`,
  `eval_per_call`, `eval_python_bridge`, `eval_python_packages`,
  `eval_python_rich`, `eval_soft_timeout`, `eval_typescript` (deterministic
  local kernel runs; no cassettes/network/checked-in fixtures; precedent
  `eval.rs` = unit), `session_text_recovery` (self-authored temp session
  workspaces; precedent `session_workdir_recovery` = unit), `undici_shim`
  (deterministic extension-runtime module resolution; precedent
  `extensions_registration` = unit), `virtual_http_server` (in-runtime virtual
  HTTP; header confirms no OS listener and no external network).
- **vcr (18):** `browser_diagnostics`, `browser_downloads`,
  `browser_frame_uploads`, `browser_snapshot_state`, `browser_storage_state`,
  `browser_text_input`, `browser_wait` (deterministic loopback CDP protocol
  peers drive `pi::browser`; live-Chromium tests `#[ignore]`d; precedent
  `browser_cdp` = vcr), `compaction_privacy_wire` (loopback TcpListener
  fixtures), `debug_attach` (TcpListener DAP peer fixture), `debug_sessions`
  (ownership-fixture adapters), `eval_packages` (one test binds a loopback
  mock pip-index listener; unit forbids mock servers),
  `ext_local_behavior_fixtures` (extension fixture corpus), `fold_rpc`
  (provider stub replaying a fixed turn + fixture sessions; no network),
  `goal_borrowed`, `goal_progress`, `session_control_native_prompts` (loopback
  mock provider peers), `lsp_symbol_source` (python3 protocol-peer fixture),
  `url_notebook_read` (saved .ipynb fixture file drives `pi::url_read`).
- **e2e (2):** `debug_terminal` (real PTY/process lifecycle effects; real
  python3 debug targets), `doctor_broker_native` (spawns the real `pi` binary
  via `CARGO_BIN_EXE`).

## Dangling references found (NOT edited — for coordinator routing)

`scripts/verify_local.sh`, `scripts/check_module_reachability.py`,
`scripts/build_cache.py`, `scripts/check_ubs_staged_delta.py`, and
`docs/development.md` contain **no** references to moved basenames.

References that do exist (all in non-gate tooling):

1. `scripts/build_swarm_operator_runpack.py` (retired swarm/RCH runpack
   builder; lane ids carry the `_rch` suffix):
   - `tests/cross_surface_swarm_conformance_matrix.rs` paths + `rch exec ...
     cargo test --test cross_surface_swarm_conformance_matrix` command:
     lines 29786, 29789, 29795, 30007, 30135.
   - `tests/semantic_context_graph_contract.rs` paths + `--test` command:
     lines 19456, 19464, 19632, 19718, 38409.
   - `tests/semantic_workspace_graph_contract.rs` paths + `--test` command:
     lines 19457, 19465, 19633, 19719, 38414.
   - lane-id/gate references to moved test names (no file path):
     `context_intelligence_closeout_gate_contract_rch` (822, 20064, 20068,
     38443, 38447), `fourth_wave_self_healing_closeout_gate_contract` (38761),
     `proof_carrying_swarm_test_fabric_closeout_gate_contract_rch` (1089,
     30275, 39167, 39173), `runtime_intelligence_closeout_gate_contract_rch`
     (866, 20614, 20706, 20710, 38551, 38555).
2. `scripts/perf/rebuild_evidence_bundle.py`: `ci_artifact_retention` suite
   entry + `tests/ci_artifact_retention_report.json` artifact path (lines
   80-81).
3. `README.md` prose mentions (descriptions, not paths): `release_evidence_ledger`
   (2962), `sequential_budget_gate` (2964), `perf_drift_watch` (2965),
   `startup_benchmark_runner` (2967 — names the runner tool, not the moved
   test stem), `variance_gate` (2968 — names the gate, not the moved stem).
4. `scripts/check_swarm_runpack_freshness.py` mentions
   `tests/swarm_progress_slo_contract.rs` only inside synthetic fixture data
   it writes to a temp root (lines 811, 824) — not a real reference.

## Verification summary

- `git status`: 45 renames, 0 content changes; only owned files touched
  (`tests/*.rs` moves, `tests/suite_classification.toml`, this audit doc).
- `cargo metadata --no-deps --format-version 1`: 417 -> 372 test targets.
- `cargo fmt --check`: clean.
- Classification validation: TOML parses; every `tests/*.rs` basename listed
  exactly once; every listed basename exists; unit/vcr/e2e all non-empty.