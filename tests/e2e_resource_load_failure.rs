//! End-to-end tests for resource loading failure detection (gh #223 / bd-fpaso).
//!
//! Verifies that:
//! 1. A configured native skill package with an unsafe resource path fails
//!    with distinct exit code 4 (`EXIT_CODE_RESOURCE_LOAD_FAILED`) and emits
//!    the exact `resource.load_failed` fatal-record contract in JSON mode.
//! 2. Retired `-e` extension loading is a named usage error with one JSON record.
//! 3. A healthy version control exits 0 without a warning or error record.

mod common;

use common::TestHarness;
use serde_json::Value;
use std::path::PathBuf;
use std::process::{Command, Stdio};

struct ExecOutput {
    argv: Vec<String>,
    exit_code: i32,
    stdout: String,
    stderr: String,
}

fn run_pi(harness: &TestHarness, env_vars: &[(&str, &str)], args: &[&str]) -> ExecOutput {
    let binary_path = PathBuf::from(env!("CARGO_BIN_EXE_pi")); // ubs:ignore false positive: Cargo provides the compiled test binary path.
    let mut cmd = Command::new(&binary_path);
    cmd.args(args);
    cmd.current_dir(harness.temp_dir());
    cmd.stdout(Stdio::piped());
    cmd.stderr(Stdio::piped());

    for (key, val) in env_vars {
        cmd.env(key, val);
    }

    cmd.env_remove("ANTHROPIC_API_KEY");
    let output = cmd.output().expect("execute pi binary");
    let exit_code = output.status.code().unwrap_or(-1);
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();

    let mut captured_argv = vec![binary_path.display().to_string()];
    captured_argv.extend(args.iter().map(|s| (*s).to_string()));

    ExecOutput {
        argv: captured_argv,
        exit_code,
        stdout,
        stderr,
    }
}

fn parse_fatal_error_records(stdout: &str) -> Vec<Value> {
    stdout
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|val| val.get("type").and_then(Value::as_str) == Some("error"))
        .collect()
}

fn has_fatal_error_contract(
    record: &Value,
    code: &str,
    exit_code: i64,
    phase: &str,
    message_contains: &str,
) -> bool {
    let Some(object) = record.as_object() else {
        return false;
    };
    let mut keys = object.keys().cloned().collect::<Vec<_>>();
    keys.sort();
    keys == ["code", "exit_code", "message", "phase", "type"]
        && record["type"] == "error"
        && record["code"] == code
        && record["exit_code"] == exit_code
        && record["phase"] == phase
        && record["message"]
            .as_str()
            .is_some_and(|message| message.contains(message_contains))
}

#[test]
#[allow(clippy::too_many_lines)]
fn e2e_resource_load_failure_modes() {
    let harness = TestHarness::new("e2e_resource_load_failure_modes");

    let agent_dir = harness.temp_path("agent");
    let packages_dir = harness.temp_path("packages");
    let sessions_dir = harness.temp_path("sessions");

    std::fs::create_dir_all(&agent_dir).expect("create agent dir");
    std::fs::create_dir_all(&packages_dir).expect("create packages dir");
    std::fs::create_dir_all(&sessions_dir).expect("create sessions dir");

    // A real native skill resource is declared alongside a forbidden path,
    // making package resource resolution fail before any provider/auth fallback.
    let native_package = packages_dir.join("native-skill-package");
    let native_skill_dir = native_package.join("skills/native-skill");
    std::fs::create_dir_all(&native_skill_dir).expect("create native skill dir");
    std::fs::write(
        native_skill_dir.join("SKILL.md"),
        "---\nname: native-skill\ndescription: Native fixture skill\n---\n# Native skill\n",
    )
    .expect("write native skill");
    let package_manifest = serde_json::json!({
        "pi": {
            "skills": ["skills/native-skill/SKILL.md", "../outside.md"]
        }
    })
    .to_string();
    std::fs::write(native_package.join("package.json"), package_manifest)
        .expect("write native package manifest");

    let broken_settings = harness.temp_path("settings.broken.json");
    let broken_settings_content = serde_json::json!({
        "packages": [native_package.to_string_lossy()]
    })
    .to_string();
    std::fs::write(&broken_settings, &broken_settings_content).expect("write broken settings");

    // Healthy settings.json for case 3.
    let healthy_settings = harness.temp_path("settings.healthy.json");
    let healthy_settings_content = "{}".to_string();
    std::fs::write(&healthy_settings, &healthy_settings_content).expect("write healthy settings");

    let broken_env = [
        ("PI_CODING_AGENT_DIR", agent_dir.to_str().unwrap()),
        ("PI_CONFIG_PATH", broken_settings.to_str().unwrap()),
        ("PI_PACKAGE_DIR", packages_dir.to_str().unwrap()),
        ("PI_SESSIONS_DIR", sessions_dir.to_str().unwrap()),
    ];

    let mut report_lines = Vec::new();
    report_lines
        .push("=== E2E RESOURCE LOAD FAILURE COMPARISON (gh #223 / bd-fpaso) ===".to_string());
    report_lines.push(format!(
        "Settings (native resource failure): {broken_settings_content}"
    ));
    report_lines.push(String::new());

    // ------------------------------------------------------------------------
    // CASE 1: Configured native declarative skill manifest failure.
    // Must exit 4 with the exact resource.load_failed startup record.
    // ------------------------------------------------------------------------
    let case1_args = [
        "-p",
        "--mode",
        "json",
        "--provider",
        "anthropic",
        "--model",
        "claude-sonnet-4-5",
        "hello",
    ];
    let case1_out = run_pi(&harness, &broken_env, &case1_args);
    let case1_records = parse_fatal_error_records(&case1_out.stdout);

    report_lines.push("--- CASE 1: NATIVE DECLARATIVE RESOURCE FAILURE ---".to_string());
    report_lines.push(format!("argv: {:?}", case1_out.argv));
    report_lines.push(format!("exit_code: {}", case1_out.exit_code));
    report_lines.push(format!("stdout:\n{}", case1_out.stdout));
    report_lines.push(format!("stderr:\n{}", case1_out.stderr));

    let pass_c1_exit = case1_out.exit_code == 4;
    let pass_c1_warning = case1_out
        .stderr
        .contains("Warning: Failed to load skills/prompts/themes/extensions:");
    let pass_c1_rec_count = case1_records.len() == 1;
    let pass_c1_rec_code = case1_records
        .first()
        .and_then(|r| r.get("code"))
        .and_then(Value::as_str)
        == Some("resource.load_failed");
    let pass_c1_rec_exit = case1_records
        .first()
        .and_then(|r| r.get("exit_code"))
        .and_then(Value::as_i64)
        == Some(4);
    let pass_c1_rec_phase = case1_records
        .first()
        .and_then(|r| r.get("phase"))
        .and_then(Value::as_str)
        == Some("startup");
    let pass_c1_rec_contract = case1_records.first().is_some_and(|record| {
        has_fatal_error_contract(
            record,
            "resource.load_failed",
            4,
            "startup",
            "Invalid package manifest",
        )
    });

    report_lines.push(format!(
        "[{}] case 1 exit code == 4 (actual: {})",
        if pass_c1_exit { "PASS" } else { "FAIL" },
        case1_out.exit_code
    ));
    report_lines.push(format!(
        "[{}] case 1 stderr contains warning",
        if pass_c1_warning { "PASS" } else { "FAIL" }
    ));
    report_lines.push(format!(
        "[{}] case 1 exactly one fatal record on stdout (actual: {})",
        if pass_c1_rec_count { "PASS" } else { "FAIL" },
        case1_records.len()
    ));
    report_lines.push(format!(
        "[{}] case 1 record code == 'resource.load_failed'",
        if pass_c1_rec_code { "PASS" } else { "FAIL" }
    ));
    report_lines.push(format!(
        "[{}] case 1 record exit_code == 4",
        if pass_c1_rec_exit { "PASS" } else { "FAIL" }
    ));
    report_lines.push(format!(
        "[{}] case 1 record phase == 'startup'",
        if pass_c1_rec_phase { "PASS" } else { "FAIL" }
    ));
    report_lines.push(format!(
        "[{}] case 1 exact resource.load_failed startup record contract",
        if pass_c1_rec_contract { "PASS" } else { "FAIL" }
    ));
    report_lines.push(String::new());

    // ------------------------------------------------------------------------
    // CASE 2: Retired -e extension loading is a usage error.
    // Must exit 2 and emit exactly one startup record with code "usage".
    // ------------------------------------------------------------------------
    let case2_args = [
        "-p",
        "--mode",
        "json",
        "-e",
        "retired-extension.mjs",
        "hello",
    ];
    let case2_out = run_pi(&harness, &broken_env, &case2_args);
    let case2_records = parse_fatal_error_records(&case2_out.stdout);

    report_lines.push("--- CASE 2: RETIRED -e USAGE ERROR ---".to_string());
    report_lines.push(format!("argv: {:?}", case2_out.argv));
    report_lines.push(format!("exit_code: {}", case2_out.exit_code));
    report_lines.push(format!("stdout:\n{}", case2_out.stdout));
    report_lines.push(format!("stderr:\n{}", case2_out.stderr));

    let pass_c2_exit = case2_out.exit_code == 2;
    let pass_c2_rec_count = case2_records.len() == 1;
    let pass_c2_rec_contract = case2_records
        .first()
        .is_some_and(|record| has_fatal_error_contract(record, "usage", 2, "startup", "-e"));
    let pass_c2_diagnostic = case2_out.stderr.contains("-e");

    report_lines.push(format!(
        "[{}] case 2 exit code == 2 (actual: {})",
        if pass_c2_exit { "PASS" } else { "FAIL" },
        case2_out.exit_code
    ));
    report_lines.push(format!(
        "[{}] case 2 exactly one usage record (actual: {})",
        if pass_c2_rec_count { "PASS" } else { "FAIL" },
        case2_records.len()
    ));
    report_lines.push(format!(
        "[{}] case 2 exact usage startup record names -e",
        if pass_c2_rec_contract { "PASS" } else { "FAIL" }
    ));
    report_lines.push(format!(
        "[{}] case 2 stderr usage diagnostic names -e",
        if pass_c2_diagnostic { "PASS" } else { "FAIL" }
    ));
    report_lines.push(String::new());

    // ------------------------------------------------------------------------
    // CASE 3: Healthy control run
    // Must exit 0, emit no warning, and emit no error records.
    // ------------------------------------------------------------------------
    let healthy_env = [
        ("PI_CODING_AGENT_DIR", agent_dir.to_str().unwrap()),
        ("PI_CONFIG_PATH", healthy_settings.to_str().unwrap()),
        ("PI_PACKAGE_DIR", packages_dir.to_str().unwrap()),
        ("PI_SESSIONS_DIR", sessions_dir.to_str().unwrap()),
    ];
    let case3_args = ["--version"];
    let case3_out = run_pi(&harness, &healthy_env, &case3_args);
    let case3_records = parse_fatal_error_records(&case3_out.stdout);

    report_lines.push("--- CASE 3: HEALTHY CONTROL RUN ---".to_string());
    report_lines.push(format!("argv: {:?}", case3_out.argv));
    report_lines.push(format!("exit_code: {}", case3_out.exit_code));
    report_lines.push(format!("stdout:\n{}", case3_out.stdout));
    report_lines.push(format!("stderr:\n{}", case3_out.stderr));

    let pass_c3_exit = case3_out.exit_code == 0;
    let pass_c3_warning = !case3_out
        .stderr
        .contains("Warning: Failed to load skills/prompts/themes/extensions:");
    let pass_c3_no_rec = case3_records.is_empty();

    report_lines.push(format!(
        "[{}] case 3 exit code == 0 (actual: {})",
        if pass_c3_exit { "PASS" } else { "FAIL" },
        case3_out.exit_code
    ));
    report_lines.push(format!(
        "[{}] case 3 stderr has no warning",
        if pass_c3_warning { "PASS" } else { "FAIL" }
    ));
    report_lines.push(format!(
        "[{}] case 3 stdout has no error records (actual: {})",
        if pass_c3_no_rec { "PASS" } else { "FAIL" },
        case3_records.len()
    ));
    report_lines
        .push("==================================================================".to_string());

    let report = report_lines.join("\n");
    println!("{report}");

    let report_file = harness.temp_path("e2e_resource_load_failure_summary.txt");
    std::fs::write(&report_file, &report).expect("write report artifact");
    harness.record_artifact("e2e_resource_load_failure_summary.txt", &report_file);

    // Assert all conditions.
    assert!(
        pass_c1_exit,
        "Case 1 exit code must be 4, got {}",
        case1_out.exit_code
    );
    assert!(
        pass_c1_warning,
        "Case 1 stderr must contain warning, got:\n{}",
        case1_out.stderr
    );
    assert!(
        pass_c1_rec_count,
        "Case 1 must have exactly one fatal record, got {}",
        case1_records.len()
    );
    assert!(
        pass_c1_rec_code,
        "Case 1 record code must be resource.load_failed, got {:?}",
        case1_records.first()
    );
    assert!(
        pass_c1_rec_exit,
        "Case 1 record exit_code must be 4, got {:?}",
        case1_records.first()
    );
    assert!(
        pass_c1_rec_phase,
        "Case 1 record phase must be startup, got {:?}",
        case1_records.first()
    );
    assert!(
        pass_c1_rec_contract,
        "Case 1 fatal record must have the exact resource.load_failed startup shape, got {:?}",
        case1_records.first()
    );

    assert!(
        pass_c2_exit,
        "Case 2 retired -e must exit 2, got {}",
        case2_out.exit_code
    );
    assert!(
        pass_c2_rec_count,
        "Case 2 must have 1 fatal record, got {}",
        case2_records.len()
    );
    assert!(
        pass_c2_rec_contract,
        "Case 2 must have the exact named usage record, got {:?}",
        case2_records.first()
    );
    assert!(
        pass_c2_diagnostic,
        "Case 2 stderr must name retired -e usage, got:\n{}",
        case2_out.stderr
    );

    assert!(
        pass_c3_exit,
        "Case 3 exit code must be 0, got {}",
        case3_out.exit_code
    );
    assert!(
        pass_c3_warning,
        "Case 3 stderr must not contain warning, got:\n{}",
        case3_out.stderr
    );
    assert!(
        pass_c3_no_rec,
        "Case 3 stdout must have no error records, got {}",
        case3_records.len()
    );
}
