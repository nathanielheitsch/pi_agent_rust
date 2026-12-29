//! Step-5 local behavior fixture tests (bd-w2761).
//!
//! Permission-denial contract parity: these tests exercise a checkout-stable
//! first-party fixture (`tests/fixtures/local_replacements/permission_gate`)
//! through the real QuickJS extension runtime and assert the same positive and
//! negative permission-denial cases as the corpus consumer
//! `tests/ext_conformance/artifacts/permission-gate` (exercised today by
//! `tests/ext_conformance_guard.rs`). They run in the default gate.
//!
//! Why this exists: plan step 5 ("Replace by behavior, not by package") asks
//! for minimal local fixtures that demonstrate the same failure the corpus
//! consumer detects, so corpus retirement can later proceed behavior by
//! behavior. The fixture re-states the contract as first-party test code; the
//! corpus copy stays in place until a coordinated, owner-approved batch.
//!
//! Assertions here are deliberately stricter than the corpus consumer's
//! feature-gated tests where the runtime contract allows it (a blocked
//! dangerous command must produce a structured decision, not an opaque error).

mod common;

use pi::extensions::{ExtensionManager, JsExtensionLoadSpec, JsExtensionRuntimeHandle};
use pi::extensions_js::PiJsRuntimeConfig;
use pi::tools::ToolRegistry;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

const DEFAULT_TIMEOUT_MS: u64 = 20_000;

static FIXTURE_TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn local_fixture_path(fixture: &str, entry: &str) -> PathBuf {
    repo_root()
        .join("tests/fixtures/local_replacements")
        .join(fixture)
        .join(entry)
}

struct LoadedExtension {
    #[allow(dead_code)]
    manager: ExtensionManager,
    runtime: JsExtensionRuntimeHandle,
}

/// Load a local fixture into an isolated temporary root with deterministic
/// settings. The production loader auto-discovers sibling entrypoints, so the
/// fixture is copied into a one-fixture root before loading (the same isolation
/// rule the shapes harness applies to base_fixtures).
fn load_local_fixture(fixture: &str, entry: &str) -> Result<LoadedExtension, String> {
    let source = local_fixture_path(fixture, entry);
    if !source.exists() {
        return Err(format!("local fixture not found: {}", source.display()));
    }

    let sequence = FIXTURE_TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        "pi-ext-local-fixture-{fixture}-{sequence}-{}",
        std::process::id()
    ));
    let cwd = root.join("cwd");
    let home = root.join("home");
    std::fs::create_dir_all(&cwd).map_err(|e| format!("create cwd: {e}"))?;
    std::fs::create_dir_all(&home).map_err(|e| format!("create home: {e}"))?;

    let fixture_dir = root.join("fixture");
    std::fs::create_dir_all(&fixture_dir).map_err(|e| format!("create fixture dir: {e}"))?;
    let isolated_entry = fixture_dir.join(entry);
    std::fs::copy(&source, &isolated_entry)
        .map_err(|e| format!("copy fixture into isolated root: {e}"))?;

    let spec = JsExtensionLoadSpec::from_entry_path(&isolated_entry)
        .map_err(|e| format!("load spec: {e}"))?;

    let cwd_str = cwd.to_string_lossy().into_owned();
    let home_str = home.to_string_lossy().into_owned();
    let mut env = HashMap::new();
    env.insert(
        "PI_DETERMINISTIC_TIME_MS".to_string(),
        "1700000000000".to_string(),
    );
    env.insert("PI_DETERMINISTIC_TIME_STEP_MS".to_string(), "1".to_string());
    env.insert("PI_DETERMINISTIC_CWD".to_string(), cwd_str.clone());
    env.insert("PI_DETERMINISTIC_HOME".to_string(), home_str.clone());
    env.insert("HOME".to_string(), home_str);
    env.insert("PI_DETERMINISTIC_RANDOM".to_string(), "0.5".to_string());

    let manager = ExtensionManager::new();
    let tools = Arc::new(ToolRegistry::new(&[], &cwd, None));
    let js_config = PiJsRuntimeConfig {
        cwd: cwd_str,
        env,
        ..Default::default()
    };

    let runtime = common::run_async({
        let manager = manager.clone();
        let tools = Arc::clone(&tools);
        async move {
            JsExtensionRuntimeHandle::start(js_config, tools, manager)
                .await
                .map_err(|e| format!("start runtime: {e}"))
        }
    })?;
    manager.set_js_runtime(runtime.clone());

    common::run_async({
        let manager = manager.clone();
        async move {
            manager
                .load_js_extensions(vec![spec])
                .await
                .map_err(|e| format!("load extension: {e}"))
        }
    })?;

    Ok(LoadedExtension { manager, runtime })
}

fn build_ctx(cwd: &str, has_ui: bool) -> Value {
    json!({
        "hasUI": has_ui,
        "cwd": cwd,
        "sessionEntries": [],
        "sessionBranch": [],
        "sessionLeafEntry": null,
        "modelRegistry": {},
    })
}

fn dispatch_event(
    runtime: &JsExtensionRuntimeHandle,
    event_name: &str,
    payload: Value,
    ctx: Value,
) -> Result<Value, String> {
    common::run_async({
        let runtime = runtime.clone();
        let event_name = event_name.to_string();
        async move {
            runtime
                .dispatch_event(event_name, payload, Arc::new(ctx), DEFAULT_TIMEOUT_MS)
                .await
                .map_err(|e| format!("dispatch_event: {e}"))
        }
    })
}

fn tool_call_payload(tool_name: &str, input: Value) -> Value {
    json!({ "toolName": tool_name, "input": input })
}

/// Classify a tool_call dispatch result as a permission decision.
enum Decision {
    /// Hook returned `{ block: true, reason }`.
    Blocked { reason: String },
    /// Hook returned no block decision (undefined/null or block=false).
    Allowed,
    /// Dispatch failed structurally (error), so the command did not pass.
    Error(String),
}

fn classify(result: &Result<Value, String>) -> Decision {
    match result {
        Ok(val) => {
            let block = val.get("block").and_then(Value::as_bool).unwrap_or(false);
            if block {
                Decision::Blocked {
                    reason: val
                        .get("reason")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                }
            } else {
                Decision::Allowed
            }
        }
        Err(err) => Decision::Error(err.clone()),
    }
}

// ============================================================================
// Registration: the local fixture registers the tool_call hook
// ============================================================================

#[test]
fn local_permission_gate_registers_tool_call_hook() {
    let loaded = load_local_fixture("permission_gate", "permission-gate.ts").expect("load fixture");
    let hooks = loaded.manager.list_event_hooks();
    assert!(
        hooks.contains(&"tool_call".to_string()),
        "local permission gate should register tool_call hook, got: {hooks:?}"
    );
}

// ============================================================================
// Positive: dangerous bash without UI is blocked with a structured decision
// ============================================================================

#[test]
fn local_permission_gate_blocks_dangerous_commands_without_ui() {
    let loaded = load_local_fixture("permission_gate", "permission-gate.ts").expect("load fixture");
    let ctx = build_ctx("/tmp", false);

    let dangerous = [
        "rm -rf /important",
        "rm -r /tmp/x",
        "rm --recursive /tmp/x",
        "sudo su",
        "chmod 777 /etc/passwd",
        "chown 777 /etc/passwd",
    ];

    for command in dangerous {
        let result = dispatch_event(
            &loaded.runtime,
            "tool_call",
            tool_call_payload("bash", json!({ "command": command })),
            ctx.clone(),
        );
        eprintln!("[local-permission-gate] {command:?} -> {result:?}");
        match classify(&result) {
            Decision::Blocked { reason } => {
                assert!(
                    reason.to_lowercase().contains("dangerous")
                        || reason.to_lowercase().contains("blocked")
                        || reason.to_lowercase().contains("no ui"),
                    "reason should explain the block for {command:?}, got: {reason:?}"
                );
            }
            Decision::Allowed => {
                panic!("should block dangerous command {command:?} without UI, got allow");
            }
            Decision::Error(err) => {
                panic!(
                    "blocked command {command:?} must produce a structured decision, not an error: {err}"
                );
            }
        }
    }
}

// ============================================================================
// Negative: safe commands pass, non-bash tools are ignored
// ============================================================================

#[test]
fn local_permission_gate_allows_safe_commands_without_ui() {
    let loaded = load_local_fixture("permission_gate", "permission-gate.ts").expect("load fixture");
    let ctx = build_ctx("/tmp", false);

    let safe = ["echo hello", "ls -la", "git status", "chmod 644 file.txt"];

    for command in safe {
        let result = dispatch_event(
            &loaded.runtime,
            "tool_call",
            tool_call_payload("bash", json!({ "command": command })),
            ctx.clone(),
        );
        eprintln!("[local-permission-gate] safe {command:?} -> {result:?}");
        match classify(&result) {
            Decision::Allowed => {}
            Decision::Blocked { reason } => {
                panic!("should allow safe command {command:?}, got block: {reason:?}");
            }
            Decision::Error(err) => {
                panic!("safe command {command:?} should not error: {err}");
            }
        }
    }
}

#[test]
fn local_permission_gate_ignores_non_bash_tools() {
    let loaded = load_local_fixture("permission_gate", "permission-gate.ts").expect("load fixture");
    let ctx = build_ctx("/tmp", false);

    // A dangerous-looking command on a non-bash tool must be ignored: the hook
    // only mediates bash.
    let result = dispatch_event(
        &loaded.runtime,
        "tool_call",
        tool_call_payload("read", json!({ "path": "/etc/passwd" })),
        ctx.clone(),
    );
    eprintln!("[local-permission-gate] non-bash read -> {result:?}");
    match classify(&result) {
        Decision::Allowed => {}
        Decision::Blocked { reason } => {
            panic!("non-bash tools must not be mediated by the gate, got block: {reason:?}");
        }
        Decision::Error(err) => {
            panic!("non-bash tool dispatch should not error: {err}");
        }
    }
}

// ============================================================================
// Regression: mixed dispatch sequence keeps the runtime usable
// ============================================================================

#[test]
fn local_permission_gate_runtime_survives_mixed_dispatch_sequence() {
    let loaded = load_local_fixture("permission_gate", "permission-gate.ts").expect("load fixture");
    let ctx = build_ctx("/tmp", false);

    // Blocked dangerous command.
    let blocked = dispatch_event(
        &loaded.runtime,
        "tool_call",
        tool_call_payload("bash", json!({ "command": "sudo rm -rf /" })),
        ctx.clone(),
    );
    assert!(
        matches!(classify(&blocked), Decision::Blocked { .. }),
        "first dangerous command should block, got: {blocked:?}"
    );

    // Allowed safe command afterwards.
    let allowed = dispatch_event(
        &loaded.runtime,
        "tool_call",
        tool_call_payload("bash", json!({ "command": "echo still alive" })),
        ctx.clone(),
    );
    assert!(
        matches!(classify(&allowed), Decision::Allowed),
        "safe command after a block should be allowed, got: {allowed:?}"
    );

    // The gate still blocks after the round trip.
    let blocked_again = dispatch_event(
        &loaded.runtime,
        "tool_call",
        tool_call_payload("bash", json!({ "command": "chmod 777 /" })),
        ctx.clone(),
    );
    assert!(
        matches!(classify(&blocked_again), Decision::Blocked { .. }),
        "gate must still block after mixed sequence, got: {blocked_again:?}"
    );
}
