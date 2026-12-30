#![allow(clippy::doc_markdown)]
#![allow(clippy::too_many_lines)]
#![allow(clippy::cast_precision_loss)]

//! Local provider failure diagnostics, replay artifacts and triage runbooks.

use serde_json::Value;
use std::path::{Path, PathBuf};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn load_text(path: &Path) -> Option<String> {
    std::fs::read_to_string(path).ok()
}

fn load_json(path: &Path) -> Option<Value> {
    let text = load_text(path)?;
    serde_json::from_str(&text).ok()
}

// ═══════════════════════════════════════════════════════════════════════
// Failure digest schema validation
// ═══════════════════════════════════════════════════════════════════════

#[test]
fn failure_digest_schema_has_required_fields() {
    // Validate that the failure_digest generation produces the expected schema
    // by checking the run_all.sh script contains the required fields
    let root = repo_root();
    let script_path = root.join("scripts/e2e/run_all.sh");
    let content = load_text(&script_path).expect("run_all.sh must exist");

    let required_digest_fields = [
        "schema",
        "suite",
        "root_cause_class",
        "impacted_scenario_ids",
        "first_failing_assertion",
        "remediation_pointer",
    ];

    for field in &required_digest_fields {
        assert!(
            content.contains(field),
            "run_all.sh must generate failure_digest with field: {field}"
        );
    }

    // Verify remediation pointer includes replay commands
    let replay_fields = [
        "replay_command",
        "suite_replay_command",
        "targeted_test_replay_command",
    ];

    for field in &replay_fields {
        assert!(
            content.contains(field),
            "failure_digest remediation_pointer must include: {field}"
        );
    }

    eprintln!("[OK] Failure digest schema has required fields");
}

#[test]
fn failure_digest_includes_root_cause_classification() {
    let root = repo_root();
    let script_path = root.join("scripts/e2e/run_all.sh");
    let content = load_text(&script_path).expect("run_all.sh must exist");

    // Root cause classification taxonomy
    let root_causes = [
        "timeout",
        "assertion_failure",
        "permission_denied",
        "network_io",
        "missing_file",
        "panic",
    ];

    for cause in &root_causes {
        assert!(
            content.contains(cause),
            "run_all.sh must classify root cause: {cause}"
        );
    }

    eprintln!("[OK] Failure digest includes root cause classification");
}

// ═══════════════════════════════════════════════════════════════════════
// Replay bundle validation
// ═══════════════════════════════════════════════════════════════════════

#[test]
fn replay_bundle_artifact_exists_and_valid() {
    let root = repo_root();
    let bundle_path = root.join("tests/full_suite_gate/replay_bundle.json");

    // replay_bundle may not exist if the full runner hasn't been executed,
    // but if it does, validate its schema
    if let Some(bundle) = load_json(&bundle_path) {
        assert!(
            bundle.get("schema").is_some(),
            "replay_bundle must have schema field"
        );
        assert!(
            bundle.get("environment").is_some(),
            "replay_bundle must have environment context"
        );
        assert!(
            bundle.get("one_command_replay").is_some(),
            "replay_bundle must have one_command_replay"
        );
        eprintln!("[OK] replay_bundle.json exists and has valid schema");
    } else {
        eprintln!("[SKIP] replay_bundle.json not present (generated during full E2E run)");
    }
}

// ═══════════════════════════════════════════════════════════════════════
// Evidence contract validation
// ═══════════════════════════════════════════════════════════════════════

#[test]
fn evidence_contract_schema_enforced_in_runner() {
    let root = repo_root();
    let script_path = root.join("scripts/e2e/run_all.sh");
    let content = load_text(&script_path).expect("run_all.sh must exist");

    // Evidence contract must be generated
    assert!(
        content.contains("evidence_contract"),
        "run_all.sh must generate evidence_contract"
    );

    // Must include environment manifest
    assert!(
        content.contains("environment.json"),
        "run_all.sh must generate environment.json"
    );

    // Must include artifact-index
    assert!(
        content.contains("artifact-index") || content.contains("artifact_index"),
        "run_all.sh must generate artifact-index"
    );

    // Must include failure diagnostics
    assert!(
        content.contains("failure_diagnostics") || content.contains("failure_digest"),
        "run_all.sh must generate failure diagnostics"
    );

    eprintln!("[OK] Evidence contract schema enforced in runner");
}

#[test]
fn conformance_summary_lineage_contract_enforced_in_runner() {
    let root = repo_root();
    let script_path = root.join("scripts/e2e/run_all.sh");
    let content = load_text(&script_path).expect("run_all.sh must exist");

    let required_tokens = [
        "conformance.summary_run_id_nonempty",
        "conformance.summary_correlation_id_nonempty",
        "conformance.summary_correlation_id_matches_summary",
        "Emit conformance_summary.run_id from the latest canonical consolidated",
    ];

    for token in &required_tokens {
        assert!(
            content.contains(token),
            "run_all.sh must enforce conformance lineage token: {token}"
        );
    }

    eprintln!("[OK] Conformance summary lineage contract enforced in runner");
}

// ═══════════════════════════════════════════════════════════════════════
// Triage workflow documentation validation
// ═══════════════════════════════════════════════════════════════════════

#[test]
fn triage_workflow_documented_in_runbooks() {
    let root = repo_root();

    // QA runbook must document replay workflow
    let qa_runbook = root.join("docs/qa-runbook.md");
    let qa_content = load_text(&qa_runbook).expect("qa-runbook.md must exist");

    assert!(
        qa_content.contains("Replay Workflow"),
        "QA runbook must document replay workflow"
    );
    assert!(
        qa_content.contains("replay_bundle"),
        "QA runbook must reference replay_bundle artifact"
    );
    assert!(
        qa_content.contains("failure_digest"),
        "QA runbook must reference failure_digest"
    );

    // CI operator runbook must have triage guidance
    let ci_runbook = root.join("docs/ci-operator-runbook.md");
    let ci_content = load_text(&ci_runbook).expect("ci-operator-runbook.md must exist");

    assert!(
        ci_content.contains("Failure Signature"),
        "CI runbook must document failure signatures"
    );
    assert!(
        ci_content.contains("Evidence Artifact"),
        "CI runbook must document evidence artifacts"
    );

    eprintln!("[OK] Triage workflow documented in runbooks");
}

#[test]
fn triage_workflow_covers_provider_failure_patterns() {
    let root = repo_root();

    // CI operator runbook should cover provider-specific failure patterns
    let ci_runbook = root.join("docs/ci-operator-runbook.md");
    let ci_content = load_text(&ci_runbook).expect("ci-operator-runbook.md must exist");

    let provider_patterns = ["provider_streaming", "VCR", "cassette"];

    for pattern in &provider_patterns {
        assert!(
            ci_content.contains(pattern),
            "CI runbook must cover provider failure pattern: {pattern}"
        );
    }

    // Auth troubleshooting doc should exist
    let auth_doc = root.join("docs/provider-auth-troubleshooting.md");
    assert!(
        auth_doc.exists(),
        "provider-auth-troubleshooting.md must exist for triage workflow"
    );

    eprintln!("[OK] Triage workflow covers provider failure patterns");
}

#[test]
fn provider_test_infrastructure_produces_structured_output() {
    let root = repo_root();

    // Verify provider E2E test files exist
    let provider_test_files = [
        "tests/e2e_provider_scenarios.rs",
        "tests/e2e_provider_failure_injection.rs",
        "tests/e2e_cross_provider_parity.rs",
    ];

    for file in &provider_test_files {
        let path = root.join(file);
        assert!(path.exists(), "Provider test file must exist: {file}");
        let content = load_text(&path).unwrap_or_default();
        // Each test should use TestHarness for structured output
        assert!(
            content.contains("TestHarness"),
            "{file}: must use TestHarness for structured artifact output"
        );
    }

    // Verify failure injection tests produce JSONL artifacts
    let injection = root.join("tests/e2e_provider_failure_injection.rs");
    let content = load_text(&injection).expect("failure injection tests must exist");
    assert!(
        content.contains("write_results") || content.contains(".jsonl"),
        "Failure injection tests must produce JSONL artifact output"
    );
    assert!(
        content.contains("InjectionResult"),
        "Failure injection tests must use structured InjectionResult"
    );

    eprintln!("[OK] Provider test infrastructure produces structured output");
}
