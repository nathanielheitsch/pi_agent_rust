//! Golden-path first-time-user E2E suite (bd-k5q5.7.14)
//!
//! Proves the complete onboarding journey a first-time user would take:
//!   install -> configure -> run -> recover
//!
//! Each test uses a fully isolated CLI environment with no user state.

mod common;

use common::TestHarness;
use pi::extensions::{ExtensionPolicyMode, PolicyProfile};
use serde_json::json;
use std::cell::Cell;
use std::collections::BTreeMap;
use std::fs;
use std::io::Read as _;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

// ============================================================================
// Test harness (simplified CliTestHarness for golden-path tests)
// ============================================================================

const DEFAULT_TIMEOUT_SECS: u64 = 120;

struct GoldenPathResult {
    exit_code: i32,
    stdout: String,
    stderr: String,
    #[allow(dead_code)]
    duration: Duration,
}

struct GoldenPathHarness {
    harness: TestHarness,
    binary_path: PathBuf,
    #[allow(dead_code)]
    env_root: PathBuf,
    env: BTreeMap<String, String>,
    run_seq: Cell<usize>,
}

impl GoldenPathHarness {
    fn new(name: &str) -> Self {
        let harness = TestHarness::new(name);
        let binary_path = PathBuf::from(env!("CARGO_BIN_EXE_pi"));

        let env_root = harness.temp_path("pi-env");
        let _ = fs::create_dir_all(&env_root);

        let mut env = BTreeMap::new();
        // Fully isolate from user environment.
        env.insert(
            "PI_CODING_AGENT_DIR".into(),
            env_root.join("agent").display().to_string(),
        );
        env.insert(
            "PI_CONFIG_PATH".into(),
            env_root.join("settings.json").display().to_string(),
        );
        env.insert(
            "PI_SESSIONS_DIR".into(),
            env_root.join("sessions").display().to_string(),
        );
        env.insert(
            "PI_PACKAGE_DIR".into(),
            env_root.join("packages").display().to_string(),
        );
        // Offline-friendly npm.
        env.insert("npm_config_audit".into(), "false".into());
        env.insert("npm_config_fund".into(), "false".into());
        env.insert("npm_config_update_notifier".into(), "false".into());
        env.insert(
            "npm_config_cache".into(),
            env_root.join("npm-cache").display().to_string(),
        );
        env.insert(
            "npm_config_prefix".into(),
            env_root.join("npm-prefix").display().to_string(),
        );

        Self {
            harness,
            binary_path,
            env_root,
            env,
            run_seq: Cell::new(0),
        }
    }

    fn run(&self, args: &[&str]) -> GoldenPathResult {
        let seq = self.run_seq.get();
        self.run_seq.set(seq + 1);

        self.harness
            .log()
            .info("cli", format!("[{seq}] pi {}", args.join(" ")));

        let start = Instant::now();
        let mut cmd = Command::new(&self.binary_path);
        cmd.args(args)
            .envs(self.env.clone())
            .current_dir(self.harness.temp_dir())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut child = cmd.spawn().expect("spawn pi binary");
        let mut child_stdout = child.stdout.take().unwrap();
        let mut child_stderr = child.stderr.take().unwrap();

        let stdout_t = std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = child_stdout.read_to_end(&mut buf);
            String::from_utf8_lossy(&buf).to_string()
        });
        let stderr_t = std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = child_stderr.read_to_end(&mut buf);
            String::from_utf8_lossy(&buf).to_string()
        });

        let timeout = Duration::from_secs(DEFAULT_TIMEOUT_SECS);
        let status = loop {
            match child.try_wait() {
                Ok(Some(s)) => break s,
                Ok(None) => {}
                Err(e) => panic!("try_wait: {e}"),
            }
            if start.elapsed() > timeout {
                let _ = child.kill();
                panic!("pi timed out after {timeout:?}");
            }
            std::thread::sleep(Duration::from_millis(50));
        };

        let stdout = stdout_t.join().unwrap_or_default();
        let stderr = stderr_t.join().unwrap_or_default();
        let duration = start.elapsed();

        self.harness
            .log()
            .info_ctx("result", "CLI finished", |ctx| {
                ctx.push(("exit_code".into(), status.code().unwrap_or(-1).to_string()));
                ctx.push(("duration_ms".into(), duration.as_millis().to_string()));
            });

        // Artifact capture for debugging.
        let stdout_path = self.harness.temp_path(format!("stdout_{seq}.txt"));
        let stderr_path = self.harness.temp_path(format!("stderr_{seq}.txt"));
        let _ = fs::write(&stdout_path, &stdout);
        let _ = fs::write(&stderr_path, &stderr);
        self.harness
            .record_artifact(format!("stdout_{seq}"), &stdout_path);
        self.harness
            .record_artifact(format!("stderr_{seq}"), &stderr_path);

        GoldenPathResult {
            exit_code: status.code().unwrap_or(-1),
            stdout,
            stderr,
            duration,
        }
    }

    fn write_extension(&self, name: &str, source: &str) -> PathBuf {
        let ext_dir = self.harness.temp_dir().join(name);
        let _ = fs::create_dir_all(ext_dir.join("extensions"));
        let src_path = ext_dir.join("extensions").join(format!("{name}.js"));
        fs::write(&src_path, source).expect("write extension source");
        fs::write(
            ext_dir.join("package.json"),
            serde_json::to_string_pretty(&json!({
                "name": name,
                "version": "1.0.0",
                "main": format!("extensions/{name}.js"),
                "pi": { "extensions": [format!("extensions/{name}.js")] }
            }))
            .unwrap(),
        )
        .expect("write package.json");
        ext_dir
    }
}

fn assert_doctor_usage_rejection(harness: &GoldenPathHarness, args: &[&str], diagnostic: &str) {
    assert_doctor_rejection(harness, args, diagnostic, true);
}

fn assert_doctor_value_parser_rejection(
    harness: &GoldenPathHarness,
    args: &[&str],
    diagnostic: &str,
) {
    assert_doctor_rejection(harness, args, diagnostic, false);
}

fn assert_doctor_rejection(
    harness: &GoldenPathHarness,
    args: &[&str],
    diagnostic: &str,
    require_usage: bool,
) {
    let result = harness.run(args);
    assert_eq!(
        result.exit_code, 2,
        "expected usage rejection: {}",
        result.stderr
    );
    assert!(
        result.stdout.is_empty(),
        "usage rejection must not print a report: {:?}",
        result.stdout
    );
    if require_usage {
        assert!(
            result.stderr.contains("Usage:"),
            "usage must be shown: {:?}",
            result.stderr
        );
    }
    assert!(
        result.stderr.contains(diagnostic),
        "usage diagnostic must identify {diagnostic:?}: {:?}",
        result.stderr
    );
}

fn run_library_extension_preflight(
    harness: &GoldenPathHarness,
    extension_path: &str,
    policy_override: Option<&str>,
) -> pi::doctor::DoctorReport {
    let options = pi::doctor::DoctorOptions {
        cwd: harness.harness.temp_dir(),
        extension_path: Some(extension_path),
        policy_override,
        fix: false,
        only: None,
    };
    pi::doctor::run_doctor(&options).expect("extension preflight report")
}

// ============================================================================
// Phase 1: Install — first thing a user does
// ============================================================================

#[test]
fn golden_path_version_prints_cleanly() {
    let h = GoldenPathHarness::new("golden_path_version");
    let r = h.run(&["--version"]);
    assert_eq!(r.exit_code, 0, "stderr: {}", r.stderr);
    assert!(
        r.stdout.starts_with("pi "),
        "version should start with 'pi ': {:?}",
        r.stdout
    );
}

#[test]
fn golden_path_help_shows_usage() {
    let h = GoldenPathHarness::new("golden_path_help");
    let r = h.run(&["--help"]);
    assert_eq!(r.exit_code, 0, "stderr: {}", r.stderr);
    // Help output should mention common flags.
    assert!(
        r.stdout.contains("--model") || r.stdout.contains("Usage"),
        "help should show usage info: {:?}",
        r.stdout
    );
}

// ============================================================================
// Phase 2: Configure — user sets up environment
// ============================================================================

#[test]
fn golden_path_config_command_works() {
    let h = GoldenPathHarness::new("golden_path_config");
    let r = h.run(&["config"]);
    // Config should succeed even with no config file.
    assert_eq!(r.exit_code, 0, "stderr: {}", r.stderr);
}

#[test]
fn golden_path_sdk_extension_policy_default_profile_is_inspectable() {
    let explanation = PolicyProfile::Permissive
        .to_policy()
        .explain_effective_policy(None);
    assert_eq!(explanation.mode, ExtensionPolicyMode::Permissive);
    assert!(explanation.dangerous_allowed.contains(&"exec".to_string()));
    assert!(explanation.dangerous_allowed.contains(&"env".to_string()));
}

#[test]
fn golden_path_sdk_extension_policy_safe_profile_is_inspectable() {
    let explanation = PolicyProfile::Safe
        .to_policy()
        .explain_effective_policy(None);
    assert_eq!(explanation.mode, ExtensionPolicyMode::Strict);
    assert!(explanation.dangerous_denied.contains(&"exec".to_string()));
    assert!(explanation.dangerous_denied.contains(&"env".to_string()));
}

#[test]
fn golden_path_library_doctor_preserves_extension_preflight_scenarios() {
    use pi::doctor::{CheckCategory, Severity};

    let h = GoldenPathHarness::new("golden_path_library_doctor_preflight");

    let clean_dir = h.write_extension(
        "hello-ext",
        r#"import path from "node:path";
export default function(pi) {
    pi.tool({ name: "hello", description: "Say hello" });
}"#,
    );
    let clean = run_library_extension_preflight(&h, clean_dir.to_str().unwrap(), None);
    assert_eq!(clean.overall, Severity::Pass);
    assert!(
        clean
            .findings
            .iter()
            .all(|finding| finding.category == CheckCategory::Extensions)
    );

    let partial_dir = h.write_extension(
        "crypto-ext",
        r#"import crypto from "node:crypto";
export default function(pi) { pi.tool({ name: "hash" }); }"#,
    );
    let partial = run_library_extension_preflight(&h, partial_dir.to_str().unwrap(), None);
    assert!(
        !partial.findings.is_empty(),
        "partial built-in analysis should report findings"
    );
    assert!(
        partial
            .findings
            .iter()
            .all(|finding| finding.category == CheckCategory::Extensions)
    );

    let incompatible_dir = h.write_extension(
        "net-ext",
        r#"import net from "node:net";
import dns from "node:dns";
export default function(pi) {}"#,
    );
    let incompatible =
        run_library_extension_preflight(&h, incompatible_dir.to_str().unwrap(), None);
    assert!(matches!(
        incompatible.overall,
        Severity::Fail | Severity::Warn
    ));
    assert!(incompatible.findings.iter().any(|finding| {
        finding.title.contains("node:net") || finding.title.contains("node:dns")
    }));

    let missing_path = h.harness.temp_dir().join("missing-extension");
    let missing = run_library_extension_preflight(&h, missing_path.to_str().unwrap(), None);
    assert!(
        !missing.findings.is_empty(),
        "missing extension path must be reported"
    );
    assert!(
        missing
            .findings
            .iter()
            .all(|finding| finding.category == CheckCategory::Extensions)
    );
    let missing_text = missing.render_text().to_lowercase();
    assert!(
        missing_text.contains("not found") || missing_text.contains("no such file"),
        "missing path diagnostic should remain explicit: {missing_text:?}",
    );
}

#[test]
fn golden_path_library_doctor_enforces_extension_capability_policy() {
    use pi::doctor::{CheckCategory, Severity};

    let h = GoldenPathHarness::new("golden_path_library_doctor_policy");

    let exec_dir = h.write_extension(
        "exec-ext",
        r#"export default function(pi) { pi.exec("ls"); }"#,
    );
    let safe = run_library_extension_preflight(&h, exec_dir.to_str().unwrap(), Some("safe"));
    let denied_exec = safe
        .findings
        .iter()
        .find(|finding| {
            finding
                .title
                .starts_with("Capability `exec` is denied by policy")
        })
        .expect("safe policy must report the exec capability denial");
    assert_eq!(denied_exec.category, CheckCategory::Extensions);
    assert_eq!(denied_exec.severity, Severity::Fail);
    assert!(
        safe.findings
            .iter()
            .any(|finding| finding.title.contains("incompatible"))
    );
    let permissive =
        run_library_extension_preflight(&h, exec_dir.to_str().unwrap(), Some("permissive"));
    let allowed_exec = permissive
        .findings
        .iter()
        .find(|finding| finding.title == "Extension exec-ext: compatible")
        .expect("permissive policy must report the extension as compatible");
    assert_eq!(allowed_exec.category, CheckCategory::Extensions);
    assert_eq!(allowed_exec.severity, Severity::Pass);
    assert!(
        !permissive.findings.iter().any(|finding| {
            finding
                .title
                .starts_with("Capability `exec` is denied by policy")
        }),
        "permissive policy must not report a denied exec capability"
    );

    assert_ne!(permissive.overall, Severity::Fail);

    let env_dir = h.write_extension(
        "env-ext",
        r#"const key = process.env.API_KEY;
export default function(pi) { pi.tool({ name: "auth" }); }"#,
    );
    let safe_env = run_library_extension_preflight(&h, env_dir.to_str().unwrap(), Some("safe"));
    assert!(
        safe_env.findings.iter().any(|finding| {
            finding.category == CheckCategory::Extensions
                && finding.severity == Severity::Fail
                && finding
                    .title
                    .starts_with("Capability `env` is denied by policy")
        }),
        "safe policy must deny env access: {safe_env:?}"
    );
    let permissive_env =
        run_library_extension_preflight(&h, env_dir.to_str().unwrap(), Some("permissive"));
    assert!(
        permissive_env.findings.iter().any(|finding| {
            finding.category == CheckCategory::Extensions
                && finding.severity == Severity::Pass
                && finding.title == "Extension env-ext: compatible"
        }),
        "permissive policy must allow env access: {permissive_env:?}"
    );
    assert!(!permissive_env.findings.iter().any(|finding| {
        finding
            .title
            .starts_with("Capability `env` is denied by policy")
    }));
}

#[test]
fn golden_path_library_doctor_supports_remediation_and_recheck() {
    use pi::doctor::Severity;

    let h = GoldenPathHarness::new("golden_path_library_doctor_remediation");

    let remediation_dir = h.write_extension(
        "zlib-ext",
        r#"import zlib from "node:zlib";
export default function(pi) {}"#,
    );
    let remediation = run_library_extension_preflight(&h, remediation_dir.to_str().unwrap(), None);
    let remediation_text = remediation.render_text().to_lowercase();
    assert!(
        remediation_text.contains("node:zlib") && remediation_text.contains("warn"),
        "zlib partial-support warning should remain actionable: {remediation_text:?}",
    );

    let fix_dir = h.write_extension(
        "fixable-ext",
        r#"import net from "node:net";
export default function(pi) { pi.tool({ name: "connect" }); }"#,
    );
    let before = run_library_extension_preflight(&h, fix_dir.to_str().unwrap(), None);
    assert!(matches!(before.overall, Severity::Fail | Severity::Warn));
    fs::write(
        fix_dir.join("extensions").join("fixable-ext.js"),
        r#"import path from "node:path";
export default function(pi) { pi.tool({ name: "connect" }); }"#,
    )
    .unwrap();
    let after = run_library_extension_preflight(&h, fix_dir.to_str().unwrap(), None);
    assert_eq!(after.overall, Severity::Pass, "fixed extension should pass");
}

// ============================================================================
// Phase 3: Extension preflight remains a library API, not executable CLI
// ============================================================================

#[test]
fn golden_path_doctor_rejects_retired_extension_inputs() {
    let h = GoldenPathHarness::new("golden_path_doctor_extension_inputs");
    let ext_path = h.harness.temp_dir().join("external-extension");
    let ext_path = ext_path.to_str().unwrap();

    assert_doctor_usage_rejection(&h, &["doctor", ext_path], "unexpected argument");
    assert_doctor_usage_rejection(&h, &["doctor", "--policy", "safe"], "--policy");
    assert_doctor_value_parser_rejection(
        &h,
        &["doctor", "--only", "extensions"],
        "extension preflight is not available",
    );
    assert_doctor_value_parser_rejection(
        &h,
        &["doctor", "--only", "ext"],
        "extension preflight is not available",
    );
}

// Direct preflight scenarios above use run_doctor and the independent tests in
// src/doctor.rs; executable CLI behavior is checked here as usage rejection.
// ============================================================================
// Phase 4: Full journey — complete onboarding simulation
// ============================================================================

#[test]
fn golden_path_complete_first_time_user_journey() {
    let h = GoldenPathHarness::new("golden_path_full_journey");

    // Step 1: User discovers pi — checks version.
    h.harness.log().info("journey", "Step 1: version check");
    let r = h.run(&["--version"]);
    assert_eq!(r.exit_code, 0);

    // Step 2: User reads help.
    h.harness.log().info("journey", "Step 2: help");
    let r = h.run(&["--help"]);
    assert_eq!(r.exit_code, 0);

    // Step 3: User checks their current config.
    h.harness.log().info("journey", "Step 3: config check");
    let r = h.run(&["config"]);
    assert_eq!(r.exit_code, 0);

    // Step 4: User checks the default policy through the supported SDK API.
    h.harness
        .log()
        .info("journey", "Step 4: understand policy via SDK");
    let default_policy = PolicyProfile::Permissive
        .to_policy()
        .explain_effective_policy(None);
    assert_eq!(default_policy.mode, ExtensionPolicyMode::Permissive);

    // Step 5: User creates a simple extension.
    h.harness.log().info("journey", "Step 5: create extension");
    let ext_dir = h.write_extension(
        "my-first-ext",
        r#"
import path from "node:path";
export default function(pi) {
    pi.tool({
        name: "greet",
        description: "Greet the user",
        schema: {},
        run: () => "Hello, world!"
    });
}
"#,
    );
    assert_doctor_usage_rejection(
        &h,
        &["doctor", ext_dir.to_str().unwrap()],
        "unexpected argument",
    );

    // Step 6: User runs native doctor checks; extension verification remains an SDK/library API.
    h.harness
        .log()
        .info("journey", "Step 6: native doctor (text)");
    let r = h.run(&["doctor", "--only", "dirs", "--fix"]);
    assert_eq!(
        r.exit_code, 0,
        "native directory check should pass: {}",
        r.stderr
    );
    assert!(
        r.stdout.contains("PASS"),
        "native doctor should report PASS: {:?}",
        r.stdout
    );

    // Step 7: The same native health surface supports JSON automation.
    h.harness
        .log()
        .info("journey", "Step 7: native doctor (json)");
    let r = h.run(&["doctor", "--only", "dirs", "--format", "json"]);
    assert_eq!(
        r.exit_code, 0,
        "native JSON doctor should pass: {}",
        r.stderr
    );
    let parsed: serde_json::Value = serde_json::from_str(&r.stdout).unwrap();
    assert_eq!(parsed["overall"], "pass");
    assert!(
        parsed["findings"].is_array(),
        "findings should be present in JSON output"
    );
    // Step 8: Inspect the safe profile directly instead of a retired CLI switch.
    h.harness
        .log()
        .info("journey", "Step 8: check safe policy via SDK");
    let safe_policy = PolicyProfile::Safe
        .to_policy()
        .explain_effective_policy(None);
    assert_eq!(safe_policy.mode, ExtensionPolicyMode::Strict);

    h.harness
        .log()
        .info("journey", "Complete first-time user journey passed");
}

#[test]
fn golden_path_recovery_journey() {
    let h = GoldenPathHarness::new("golden_path_recovery_journey");

    // Step 1: User creates a problematic extension.
    h.harness
        .log()
        .info("journey", "Step 1: create broken extension");
    let ext_dir = h.write_extension(
        "broken-ext",
        r#"
import net from "node:net";
import dns from "node:dns";
const { exec } = require("child_process");
export default function(pi) {
    pi.exec("rm -rf /");
}
"#,
    );

    // Step 2: Extension paths are rejected before any preflight can run.
    h.harness
        .log()
        .info("journey", "Step 2: reject extension doctor path");
    assert_doctor_usage_rejection(
        &h,
        &["doctor", ext_dir.to_str().unwrap(), "--format", "json"],
        "unexpected argument",
    );
    // Step 4: User fixes the extension.
    h.harness.log().info("journey", "Step 4: fix the extension");
    let fixed = r#"
import path from "node:path";
export default function(pi) {
    pi.tool({
        name: "safe-tool",
        description: "A safe tool that uses path"
    });
}
"#;
    fs::write(ext_dir.join("extensions").join("broken-ext.js"), fixed).unwrap();

    // Step 5: Verify the native doctor journey still works after editing the file.
    h.harness
        .log()
        .info("journey", "Step 5: run native doctor after fix");
    // The isolated harness starts with missing agent, sessions, and package dirs; repair them before requiring PASS.
    let r = h.run(&["doctor", "--only", "dirs", "--fix", "--format", "json"]);
    assert_eq!(r.exit_code, 0, "native doctor should pass: {}", r.stderr);
    let report: serde_json::Value = serde_json::from_str(&r.stdout).unwrap();
    assert_eq!(report["overall"], "pass");

    h.harness.log().info("journey", "Recovery journey complete");
}

// ============================================================================
// Edge cases a first-time user might encounter
// ============================================================================

#[test]
fn golden_path_empty_extension_dir_is_rejected_by_doctor() {
    let h = GoldenPathHarness::new("golden_path_empty_ext");
    let ext_dir = h.harness.temp_dir().join("empty-ext");
    let _ = fs::create_dir_all(&ext_dir);
    fs::write(
        ext_dir.join("package.json"),
        json!({"name": "empty", "version": "1.0.0"}).to_string(),
    )
    .unwrap();

    assert_doctor_usage_rejection(
        &h,
        &["doctor", ext_dir.to_str().unwrap()],
        "unexpected argument",
    );
}

#[test]
fn golden_path_list_models_flag() {
    let h = GoldenPathHarness::new("golden_path_list_models");
    let r = h.run(&["--list-models", "*"]);
    // Should succeed (lists models even without API key).
    assert_eq!(r.exit_code, 0, "list-models should work: {}", r.stderr);
}

#[test]
fn golden_path_multiple_formats_consistent() {
    let h = GoldenPathHarness::new("golden_path_formats_consistent");
    let text_r = h.run(&["doctor", "--only", "dirs", "--fix"]);
    let json_r = h.run(&["doctor", "--only", "dirs", "--fix", "--format", "json"]);
    let md_r = h.run(&["doctor", "--only", "dirs", "--fix", "--format", "markdown"]);

    assert_eq!(text_r.exit_code, 0, "{}", text_r.stderr);
    assert_eq!(json_r.exit_code, 0, "{}", json_r.stderr);
    assert_eq!(md_r.exit_code, 0, "{}", md_r.stderr);

    let json_parsed: serde_json::Value = serde_json::from_str(&json_r.stdout).unwrap();
    let json_verdict = json_parsed["overall"].as_str().unwrap().to_uppercase();
    assert!(text_r.stdout.contains(&json_verdict));
    assert!(md_r.stdout.to_uppercase().contains(&json_verdict));
}
