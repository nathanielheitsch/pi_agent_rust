#![forbid(unsafe_code)]

use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::process::{Command, Stdio};

const PI_TEST_RUNNER: &str = env!("CARGO_BIN_EXE_pi");
const UI_SCENARIOS: &str =
    include_str!("dropin_extension_ui_differential/fixtures/g05_extension_ui_scenarios.json");

/// Canonicalizes extension UI responses by removing volatile fields.
fn canonicalize_ui_response(value: &Value) -> Value {
    match value {
        Value::Array(items) => Value::Array(items.iter().map(canonicalize_ui_response).collect()),
        Value::Object(object) => {
            let mut canonicalized = BTreeMap::new();
            for (key, value) in object {
                if matches!(
                    key.as_str(),
                    "timestamp" | "requestId" | "requestGeneration" | "id" | "timeout"
                ) {
                    continue;
                }
                canonicalized.insert(key.clone(), canonicalize_ui_response(value));
            }
            Value::Object(canonicalized.into_iter().collect())
        }
        primitive => primitive.clone(),
    }
}

#[test]
fn g05_extension_ui_differential_fixture_validation() {
    let scenarios: Value = serde_json::from_str(UI_SCENARIOS).expect("UI scenarios JSON");

    assert_eq!(
        scenarios["schema"],
        "pi.dropin.extension_ui_differential_scenarios.v1"
    );
    assert_eq!(scenarios["bead"], "bd-lnmtp.2.4");
    assert!(
        scenarios["canonicalization"]["volatile_fields"]
            .as_array()
            .is_some_and(|fields| {
                fields
                    .iter()
                    .any(|field| field.as_str() == Some("requestGeneration"))
            }),
        "requestGeneration must be canonicalized across independently assigned RPC epochs"
    );

    let ui_scenarios = scenarios["scenarios"]
        .as_array()
        .expect("UI scenarios array");
    assert!(
        ui_scenarios.len() >= 10,
        "bd-lnmtp.2.4 requires at least 10 UI scenarios, got {}",
        ui_scenarios.len()
    );

    for scenario in ui_scenarios {
        let id = scenario["id"].as_str().expect("scenario id");
        assert!(
            scenario.get("description").is_some(),
            "{id} missing description"
        );
        assert!(scenario.get("requests").is_some(), "{id} missing requests");
        assert!(
            scenario.get("expected_patterns").is_some(),
            "{id} missing expected_patterns"
        );
        for request in scenario["requests"].as_array().expect("scenario requests") {
            if request["type"] == "extension_ui_response"
                && (request.get("requestId").is_some() || request.get("id").is_some())
            {
                assert!(
                    request
                        .get("requestGeneration")
                        .and_then(Value::as_u64)
                        .is_some(),
                    "{id} response must carry an unsigned requestGeneration"
                );
            }
        }
    }
}

#[test]
fn g05_extension_ui_canonicalization_stable() {
    let test_cases = [
        json!({
            "type": "extension_ui_request",
            "id": "req-123",
            "requestGeneration": 7,
            "method": "confirm",
            "title": "Continue?",
            "timestamp": "2026-04-23T00:00:00Z"
        }),
        json!({
            "type": "response",
            "command": "extension_ui_response",
            "success": true,
            "requestId": "req-456",
            "requestGeneration": 8,
            "timestamp": "2026-04-23T00:00:01Z"
        }),
    ];

    for (i, test_case) in test_cases.iter().enumerate() {
        let canonical_once = canonicalize_ui_response(test_case);
        let canonical_twice = canonicalize_ui_response(&canonical_once);

        assert_eq!(
            canonical_once, canonical_twice,
            "Canonicalization not stable for test case {i}"
        );

        if let Value::Object(obj) = &canonical_once {
            assert!(
                !obj.contains_key("timestamp"),
                "timestamp should be removed"
            );
            assert!(
                !obj.contains_key("requestId"),
                "requestId should be removed"
            );
            assert!(
                !obj.contains_key("requestGeneration"),
                "requestGeneration should be removed"
            );
            assert!(!obj.contains_key("id"), "id should be removed");
        }
    }
}

/// The request/response semantics remain covered directly through the public
/// library APIs in `interactive_extension_ui.rs`: `format_confirm_basic`,
/// `format_select_with_options`, `format_input_basic`, `format_editor_basic`,
/// `parse_confirm_yes_variants`, `parse_select_by_number`,
/// `parse_input_passthrough`, `parse_editor_passthrough`,
/// `parse_cancel_keyword`, and `response_id_matches_request`;
/// `capability_prompt.rs` covers `notify` via
/// `notify_request_returns_none_response`.
#[test]
fn g05_extension_ui_retired_loader_is_rejected_before_startup_without_ui_requests() {
    let temp_dir = tempfile::tempdir().expect("create extension UI test directory");
    let extension_path = temp_dir.path().join("legacy-ui-probe.mjs");
    std::fs::write(
        &extension_path,
        r#"export default function init(pi) {
  pi.registerCommand("legacy-ui-probe", {
    handler: async () => {
      await pi.ui("notify", { message: "legacy extension UI must not start" });
      return "unexpected extension execution";
    }
  });
}
"#,
    )
    .expect("write legacy extension probe");

    let output = Command::new(PI_TEST_RUNNER)
        .args(["--mode", "rpc", "--print", "-e"])
        .arg(&extension_path)
        .env_clear()
        .current_dir(temp_dir.path())
        .stdin(Stdio::null())
        .output()
        .expect("run pi executable");
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);

    assert_eq!(
        output.status.code(),
        Some(2),
        "retired extension loader flag must fail during argument parsing; stderr={stderr}"
    );
    assert!(
        stderr.contains("error: unexpected argument '-e' found"),
        "expected exact usage rejection for retired -e loader flag; stderr={stderr}"
    );
    assert!(
        stderr.contains("Usage: pi"),
        "argument rejection should print Clap usage; stderr={stderr}"
    );

    let records = stdout
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .collect::<Vec<_>>();
    assert_eq!(
        records.len(),
        1,
        "RPC-mode argument failure should emit exactly one startup error record; stdout={stdout}"
    );
    let record = &records[0];
    assert_eq!(record["type"], "error");
    assert_eq!(record["code"], "usage");
    assert_eq!(record["phase"], "startup");
    assert_eq!(record["exit_code"], 2);
    assert!(
        record["message"]
            .as_str()
            .is_some_and(|message| message.contains("unexpected argument '-e' found"))
    );
    assert!(
        !stdout.contains("extension_ui_request"),
        "CLI rejected the loader before startup, so it must emit no UI requests; stdout={stdout}"
    );
    assert!(
        !stdout.contains("legacy extension UI must not start"),
        "legacy extension code must not execute; stdout={stdout}"
    );
}
