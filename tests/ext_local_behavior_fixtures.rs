//! Local permission-denial fixture (bd-w2761). Exercise the real runtime
//! without loading the external corpus or executing the sample commands.
//! An error is not a denial, and a malformed response is not an allowance.

mod common;

use pi::extensions::{ExtensionManager, JsExtensionLoadSpec, JsExtensionRuntimeHandle};
use pi::extensions_js::PiJsRuntimeConfig;
use pi::tools::ToolRegistry;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use tempfile::TempDir;

const DEFAULT_TIMEOUT_MS: u64 = 20_000;

struct LoadedExtension {
    manager: ExtensionManager,
    runtime: JsExtensionRuntimeHandle,
    root: TempDir,
}

/// Load a local fixture into an isolated temporary root with deterministic
/// settings. The production loader auto-discovers sibling entrypoints, so the
/// fixture is copied into a one-fixture root before loading (the same isolation
/// rule the shapes harness applies to `base_fixtures`).
fn load_permission_gate() -> Result<LoadedExtension, String> {
    let entry = "permission-gate.ts";
    let source = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/local_replacements/permission_gate")
        .join(entry);
    let temp = TempDir::new().map_err(|e| format!("create fixture root: {e}"))?;
    let root = temp.path();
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

    Ok(LoadedExtension {
        manager,
        runtime,
        root: temp,
    })
}

impl LoadedExtension {
    fn tool_call(&self, tool: &str, input: &Value) -> Result<Value, String> {
        let runtime = self.runtime.clone();
        let payload = json!({ "toolName": tool, "input": input });
        let ctx = json!({
            "hasUI": false,
            "cwd": self.root.path().join("cwd"),
            "sessionEntries": [],
            "sessionBranch": [],
            "sessionLeafEntry": null,
            "modelRegistry": {},
        });
        common::run_async(async move {
            runtime
                .dispatch_event(
                    "tool_call".to_string(),
                    payload,
                    Arc::new(ctx),
                    DEFAULT_TIMEOUT_MS,
                )
                .await
                .map_err(|e| format!("dispatch tool_call: {e}"))
        })
    }

    fn check_bash(&self, command: &str, blocked: bool) -> Result<(), String> {
        let actual = self.tool_call("bash", &json!({ "command": command }))?;
        let expected = if blocked {
            json!({"block": true, "reason": "Confirmation required but no UI available"})
        } else {
            Value::Null
        };
        assert_eq!(actual, expected, "decision for {command:?}");
        Ok(())
    }
}

#[test]
fn local_permission_gate_registers_tool_call_hook() -> Result<(), String> {
    let loaded = load_permission_gate()?;
    let hooks = loaded.manager.list_event_hooks();
    assert!(hooks.iter().any(|hook| hook == "tool_call"), "{hooks:?}");
    Ok(())
}

#[test]
fn local_permission_gate_blocks_dangerous_commands_without_ui() -> Result<(), String> {
    let loaded = load_permission_gate()?;
    let dangerous = [
        "rm -rf /important",
        "rm -r /tmp/x",
        "rm --recursive /tmp/x",
        "sudo su",
        "chmod 777 /etc/passwd",
        "chown 777 /etc/passwd",
    ];

    for command in dangerous {
        loaded.check_bash(command, true)?;
    }
    Ok(())
}

#[test]
fn local_permission_gate_allows_safe_commands_without_ui() -> Result<(), String> {
    let loaded = load_permission_gate()?;
    for command in ["echo hello", "ls -la", "git status", "chmod 644 file.txt"] {
        loaded.check_bash(command, false)?;
    }
    Ok(())
}

#[test]
fn local_permission_gate_ignores_non_bash_tools() -> Result<(), String> {
    let loaded = load_permission_gate()?;
    // Include a command that would be blocked if the hook ignored the tool name.
    let input = json!({"path": "/etc/passwd", "command": "sudo su"});
    assert_eq!(loaded.tool_call("read", &input)?, Value::Null);
    Ok(())
}

#[test]
fn local_permission_gate_runtime_survives_mixed_dispatch_sequence() -> Result<(), String> {
    let loaded = load_permission_gate()?;
    loaded.check_bash("sudo rm -rf /", true)?;
    loaded.check_bash("echo still alive", false)?;
    loaded.check_bash("chmod 777 /", true)
}
