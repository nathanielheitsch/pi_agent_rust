//! Reachable EvalTool coverage for JavaScript timers and async host calls.
mod common;

use common::TestHarness;
use pi::model::{ContentBlock, TextContent, ToolCall};
use pi::tools::{Tool, ToolInvocationHost, ToolOutput};
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};

fn block_on<F: std::future::Future>(future: F) -> F::Output {
    asupersync::runtime::RuntimeBuilder::current_thread()
        .blocking_threads(1, 8)
        .build()
        .unwrap()
        .block_on(future)
}

fn text(output: &ToolOutput) -> String {
    output
        .content
        .iter()
        .filter_map(|block| match block {
            pi::model::ContentBlock::Text(text) => Some(text.text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn python_available() -> bool {
    std::process::Command::new("python3")
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success())
}

struct CatalogHost {
    metadata_calls: AtomicUsize,
    native_calls: AtomicUsize,
    clamped_list_calls: AtomicUsize,
    oversized_response: bool,
}

#[async_trait::async_trait]
impl ToolInvocationHost for CatalogHost {
    async fn call_tool(&self, call: ToolCall, expected_session: &str) -> pi::PiResult<ToolOutput> {
        self.native_calls.fetch_add(1, Ordering::SeqCst);
        assert_eq!(expected_session, "catalog-session");
        assert_eq!(call.name, "read");
        Ok(ToolOutput {
            content: vec![ContentBlock::Text(TextContent::new("native-read"))],
            details: None,
            is_error: false,
        })
    }

    async fn discover_tools(
        &self,
        expected_session: &str,
        request: pi::tools::ToolDiscoveryRequest,
    ) -> pi::PiResult<pi::tools::ToolDiscoveryResult> {
        assert_eq!(expected_session, "catalog-session");
        self.metadata_calls.fetch_add(1, Ordering::SeqCst);
        if self.oversized_response {
            return serde_json::from_value(json!({
                "status": "described",
                "version": 7,
                "tool": {
                    "name": "read",
                    "description": "Read a file",
                    "description_truncated": false,
                    "schema_exposure": "provider"
                },
                "parameters": {"description": "x".repeat(20_000)}
            }))
            .map_err(|error| pi::Error::tool("fixture", error.to_string()));
        }
        match request {
            pi::tools::ToolDiscoveryRequest::List {
                query,
                limit,
                after,
            } => {
                match query.as_deref() {
                    Some("read") => {
                        assert!(limit == Some(4) || limit == Some(32)); // ubs:ignore[rust.panic.assert-macros] -- This catalog fixture must observe the requested four-item page or the documented 32-item clamp.
                        assert_eq!(after.as_deref(), Some("prior"));
                        if limit == Some(32) {
                            self.clamped_list_calls.fetch_add(1, Ordering::SeqCst);
                        }
                    }
                    Some(query) if query.len() == 128 && query.chars().all(|ch| ch == 'é') => {
                        assert_eq!(limit, Some(1));
                        assert!(after.is_none()); // ubs:ignore[rust.panic.assert-macros] -- The controlled Unicode query must arrive without a pagination cursor.
                    }
                    other => panic!("unexpected metadata query: {other:?}"), // ubs:ignore[rust.ownership.panic-macro] -- Any other query violates this fixture's explicit guest catalog program.
                }
                serde_json::from_value(json!({
                    "status": "list",
                    "version": 7,
                    "tools": [{
                        "name": "read",
                        "description": "Read a file",
                        "description_truncated": false,
                        "schema_exposure": "provider"
                    }],
                    "truncated": true,
                    "next_after": "read"
                }))
                .map_err(|error| pi::Error::tool("fixture", error.to_string()))
            }
            pi::tools::ToolDiscoveryRequest::Describe { name } => {
                assert_eq!(name, "read");
                serde_json::from_value(json!({
                    "status": "described",
                    "version": 7,
                    "tool": {
                        "name": "read",
                        "description": "Read a file",
                        "description_truncated": false,
                        "schema_exposure": "provider"
                    },
                    "parameters": {
                        "type": "object",
                        "properties": {"path": {"type": "string"}},
                        "required": ["path"]
                    }
                }))
                .map_err(|error| pi::Error::tool("fixture", error.to_string()))
            }
        }
    }
}

#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "Literal braces belong to guest JS/Python source code, not Rust formatting."
)]
#[expect(
    clippy::too_many_lines,
    reason = "Keep paired-language metadata, native-budget and invalid-input checks together with shared authority counters."
)]
#[test]
fn js_and_python_catalog_helpers_use_metadata_only_agent_bridge() {
    let harness = TestHarness::new("eval_catalog_helpers_use_metadata_only_agent_bridge");
    let root = harness.temp_path(".");
    let mut tool = pi::eval::EvalTool::new(&root);
    tool.bind_job_session_scope(pi::jobs::JobSessionScope::fixed("catalog-session"));
    let host = CatalogHost {
        metadata_calls: AtomicUsize::new(0),
        native_calls: AtomicUsize::new(0),
        clamped_list_calls: AtomicUsize::new(0),
        oversized_response: false,
    };
    let protect = |parts: &[&str]| -> pi::PiResult<Vec<String>> {
        Ok(parts.iter().map(|part| (*part).to_string()).collect())
    };
    let runtime = asupersync::runtime::RuntimeBuilder::current_thread() // ubs:ignore[rust.ownership.unwrap-expect] -- This fixture requires its local runtime to initialize before exercising real eval catalog dispatch.
        .blocking_threads(1, 8)
        .build()
        .unwrap();

    let mut cases = vec![(
        "js",
        "const p = await tool.discover({query:'read',limit:4,after:'prior'}); const wide = await tool.discover({query:'read',limit:99,after:'prior'}); const unicode = await tool.discover({query:'é'.repeat(64),limit:1}); const raw = JSON.parse(await tool.call('__pi_tool_catalog',{action:'list',query:'é'.repeat(64),limit:1})); const d = await tool.describe('read'); `${p.status}:${p.version}:${p.tools[0].name}:${p.next_after}:${d.parameters.properties.path.type}:${wide.status}:${unicode.tools[0].name}:${raw.tools[0].name}`",
    )];
    if python_available() {
        cases.push((
            "python",
            "import json\npage = await tool.discover({'query': 'read', 'limit': 4, 'after': 'prior'})\nwide = await tool.discover({'query': 'read', 'limit': 99, 'after': 'prior'})\nunicode = await tool.discover({'query': 'é'*64, 'limit': 1})\nraw = json.loads(await tool.call('__pi_tool_catalog', {'action':'list','query':'é'*64,'limit':1}))\ndescription = await tool.describe('read')\nf\"{page['status']}:{page['version']}:{page['tools'][0]['name']}:{page['next_after']}:{description['parameters']['properties']['path']['type']}:{wide['status']}:{unicode['tools'][0]['name']}:{raw['tools'][0]['name']}\"",
        ));
    }
    for (kernel, code) in &cases {
        let output = runtime // ubs:ignore[rust.ownership.unwrap-expect] -- The controlled catalog program must return an actual tool result rather than a host execution error.
            .block_on(tool.execute_with_host(
                "catalog",
                json!({"kernel": kernel, "code": code}),
                None,
                &protect,
                &host,
            ))
            .unwrap();
        assert!(!output.is_error, "{kernel}: {}", text(&output)); // ubs:ignore[rust.panic.assert-macros] -- Successful guest catalog decoding must produce a non-error eval ToolResult.
        assert!(
            // ubs:ignore[rust.panic.assert-macros] -- This controlled catalog program must retain the decoded page, schema, clamp and Unicode metadata payload.
            text(&output).contains("list:7:read:read:string:list:read:read"),
            "{kernel}: {}",
            text(&output)
        );
        assert!(
            // ubs:ignore[rust.panic.assert-macros] -- Metadata-only dispatch must not create a native tool receipt in this fixture.
            output
                .details
                .as_ref()
                .is_none_or(|details| details.get("toolCalls").is_none())
        );
    }
    assert_eq!(host.metadata_calls.load(Ordering::SeqCst), cases.len() * 5);
    assert_eq!(host.native_calls.load(Ordering::SeqCst), 0);
    assert_eq!(host.clamped_list_calls.load(Ordering::SeqCst), cases.len());

    for (kernel, code) in [
        (
            "js",
            "for (let i=0;i<64;i++) { if (i===32) await tool.discover({query:'read',limit:4,after:'prior'}); await tool.call('read',{path:'fixture'}); } 'native-64-ok'",
        ),
        (
            "python",
            "for index in range(64):\n    if index == 32:\n        await tool.discover({'query': 'read', 'limit': 4, 'after': 'prior'})\n    await tool.call('read', {'path': 'fixture'})\n'native-64-ok'",
        ),
    ] {
        if kernel == "python" && !python_available() {
            continue;
        }
        let output = runtime // ubs:ignore[rust.ownership.unwrap-expect] -- The controlled 64-native-call program requires a real ToolResult to verify metadata does not consume native receipt budget.
            .block_on(tool.execute_with_host(
                "catalog-does-not-charge-native-budget",
                json!({"kernel": kernel, "code": code}),
                None,
                &protect,
                &host,
            ))
            .unwrap();
        assert!(!output.is_error, "{kernel}: {}", text(&output)); // ubs:ignore[rust.panic.assert-macros] -- The controlled metadata-plus-64-native-call exercise must complete without an eval error.
        assert!(
            text(&output).contains("native-64-ok"),
            "{kernel}: {}",
            text(&output)
        );
        assert_eq!(
            output.details.as_ref().unwrap()["toolCalls"]["calls"]
                .as_array()
                .unwrap()
                .len(),
            64
        );
    }

    for (kernel, code) in [
        (
            "js",
            "const invalid=[{limit:0},{limit:'1'},{query:'\\u0001'},{query:'é'.repeat(65)},{query:'\\ud800'}]; const errors=[]; for (const options of invalid) { try { await tool.discover(options); } catch (error) { errors.push(String(error)); } } errors.length===invalid.length && errors.every(error=>error.includes('EVAL_TOOL_CATALOG_INPUT'))",
        ),
        (
            "python",
            "invalid = [{'limit': 0}, {'limit': '1'}, {'query': '\\x01'}, {'query': 'é'*65}, {'query': '\\ud800'}]\nerrors = []\nfor options in invalid:\n    try:\n        await tool.discover(options)\n    except Exception as error:\n        errors.append(str(error))\nlen(errors) == len(invalid) and all('EVAL_TOOL_CATALOG_INPUT' in error for error in errors)",
        ),
    ] {
        if kernel == "python" && !python_available() {
            continue;
        }
        let output = runtime // ubs:ignore[rust.ownership.unwrap-expect] -- The controlled invalid-input program must return a real ToolResult for its caught catalog validation failures.
            .block_on(tool.execute_with_host(
                "invalid-catalog-limit",
                json!({"kernel": kernel, "code": code}),
                None,
                &protect,
                &host,
            ))
            .unwrap();
        assert!(!output.is_error, "{kernel}: {}", text(&output));
        assert!(
            text(&output).to_ascii_lowercase().contains("true"),
            "{kernel}: {}",
            text(&output)
        );
    }
    assert_eq!(host.metadata_calls.load(Ordering::SeqCst), cases.len() * 6);
    assert_eq!(host.native_calls.load(Ordering::SeqCst), cases.len() * 64);
}

#[test]
fn standalone_catalog_refusal_keeps_local_helpers_available() {
    let harness = TestHarness::new("standalone_catalog_refusal_keeps_local_helpers_available");
    let root = harness.temp_path(".");
    std::fs::write(root.join("catalog-local.txt"), "local-bridge-alive").unwrap();
    let tool = pi::eval::EvalTool::new(&root);
    let runtime = asupersync::runtime::RuntimeBuilder::current_thread()
        .blocking_threads(1, 8)
        .build()
        .unwrap();
    let cases = [
        (
            "js",
            "let message = ''; try { await tool.discover(); } catch (error) { message = String(error); } const contents = await tool.call('read', {path:'catalog-local.txt'}); message.includes('EVAL_TOOL_CATALOG_UNAVAILABLE') && contents.includes('local-bridge-alive')",
        ),
        (
            "python",
            "try:\n    await tool.discover()\nexcept Exception as error:\n    message = str(error)\ncontents = tool.read('catalog-local.txt')\n'EVAL_TOOL_CATALOG_UNAVAILABLE' in message and 'local-bridge-alive' in contents",
        ),
    ];
    for (kernel, code) in cases {
        if kernel == "python" && !python_available() {
            continue;
        }
        let output = runtime
            .block_on(tool.execute(
                "standalone-catalog",
                json!({"kernel": kernel, "code": code}),
                None,
            ))
            .unwrap();
        assert!(!output.is_error, "{kernel}: {}", text(&output));
        assert!(
            text(&output).to_ascii_lowercase().contains("true"),
            "{kernel}: {}",
            text(&output)
        );
    }
}

#[test]
fn raw_catalog_bridge_rejects_malformed_types_controls_and_utf8_overflow() {
    let harness =
        TestHarness::new("raw_catalog_bridge_rejects_malformed_types_controls_and_utf8_overflow");
    let mut tool = pi::eval::EvalTool::new(&harness.temp_path("."));
    tool.bind_job_session_scope(pi::jobs::JobSessionScope::fixed("catalog-session"));
    let host = CatalogHost {
        metadata_calls: AtomicUsize::new(0),
        native_calls: AtomicUsize::new(0),
        clamped_list_calls: AtomicUsize::new(0),
        oversized_response: false,
    };
    let protect = |parts: &[&str]| -> pi::PiResult<Vec<String>> {
        Ok(parts.iter().map(|part| (*part).to_string()).collect())
    };
    let runtime = asupersync::runtime::RuntimeBuilder::current_thread()
        .blocking_threads(1, 8)
        .build()
        .unwrap();
    let cases = [
        (
            "js",
            "const requests=[{action:'list',limit:0},{action:'list',limit:'1'},{action:'list',limit:1.5},{action:'list',query:1},{action:'list',query:'\\u0001'},{action:'list',query:'é'.repeat(65)},{action:'describe'}]; const errors=[]; for (const request of requests) { try { await tool.call('__pi_tool_catalog',request); } catch (error) { errors.push(String(error)); } } errors.length===requests.length && errors.every(error=>error.includes('EVAL_TOOL_CATALOG_INPUT'))",
        ),
        (
            "python",
            "requests = [{'action':'list','limit':0}, {'action':'list','limit':'1'}, {'action':'list','limit':1.5}, {'action':'list','query':1}, {'action':'list','query':'\\x01'}, {'action':'list','query':'é'*65}, {'action':'describe'}]\nerrors = []\nfor request in requests:\n    try:\n        await tool.call('__pi_tool_catalog', request)\n    except Exception as error:\n        errors.append(str(error))\nlen(errors) == len(requests) and all('EVAL_TOOL_CATALOG_INPUT' in error for error in errors)",
        ),
    ];
    for (kernel, code) in cases {
        if kernel == "python" && !python_available() {
            continue;
        }
        let output = runtime
            .block_on(tool.execute_with_host(
                "raw-catalog-invalid",
                json!({"kernel": kernel, "code": code}),
                None,
                &protect,
                &host,
            ))
            .unwrap();
        assert!(!output.is_error, "{kernel}: {}", text(&output));
        assert!(
            text(&output).to_ascii_lowercase().contains("true"),
            "{kernel}: {}",
            text(&output)
        );
    }
    assert_eq!(host.metadata_calls.load(Ordering::SeqCst), 0);
    assert_eq!(host.native_calls.load(Ordering::SeqCst), 0);
}

#[test]
fn oversized_typed_catalog_response_fails_without_native_receipt() {
    let harness = TestHarness::new("oversized_typed_catalog_response_fails_without_native_receipt");
    let mut tool = pi::eval::EvalTool::new(&harness.temp_path("."));
    tool.bind_job_session_scope(pi::jobs::JobSessionScope::fixed("catalog-session"));
    let host = CatalogHost {
        metadata_calls: AtomicUsize::new(0),
        native_calls: AtomicUsize::new(0),
        clamped_list_calls: AtomicUsize::new(0),
        oversized_response: true,
    };
    let protect = |parts: &[&str]| -> pi::PiResult<Vec<String>> {
        Ok(parts.iter().map(|part| (*part).to_string()).collect())
    };
    let runtime = asupersync::runtime::RuntimeBuilder::current_thread()
        .blocking_threads(1, 8)
        .build()
        .unwrap();
    for (kernel, code) in [
        ("js", "await tool.describe('read')"),
        ("python", "await tool.describe('read')"),
    ] {
        if kernel == "python" && !python_available() {
            continue;
        }
        let output = runtime
            .block_on(tool.execute_with_host(
                "oversized-catalog",
                json!({"kernel": kernel, "code": code}),
                None,
                &protect,
                &host,
            ))
            .unwrap();
        assert!(output.is_error, "{kernel}: {}", text(&output));
        assert!(
            text(&output).contains("EVAL_TOOL_CATALOG_LIMIT"),
            "{kernel}: {}",
            text(&output)
        );
        assert!(
            output
                .details
                .as_ref()
                .is_none_or(|details| details.get("toolCalls").is_none())
        );
    }
    let expected_metadata_calls = if python_available() { 2 } else { 1 };
    assert_eq!(
        host.metadata_calls.load(Ordering::SeqCst),
        expected_metadata_calls
    );
    assert_eq!(host.native_calls.load(Ordering::SeqCst), 0);
}

#[test]
fn async_js_can_read_workspace_files_and_reuse_globals() {
    let harness = TestHarness::new("async_js_can_read_workspace_files_and_reuse_globals");
    let root = harness.temp_path(".");
    std::fs::write(root.join("input.txt"), "async-bridge-42").unwrap();
    let tool = pi::eval::EvalTool::new(&root);
    let result=block_on(tool.execute("load", json!({"kernel":"js","code":"await sleep(0); globalThis.loaded = await tool.call('read',{path:'input.txt'}); console.log(loaded)"}), None)).unwrap();
    assert!(!result.is_error, "{}", text(&result));
    assert!(text(&result).contains("async-bridge-42"));
    let result = block_on(tool.execute(
        "reuse",
        json!({"kernel":"js","code":"loaded.includes('async-bridge-42')"}),
        None,
    ))
    .unwrap();
    assert!(!result.is_error);
    assert!(text(&result).contains("true"));
}

#[test]
fn async_js_host_bridge_does_not_gain_write_permission() {
    let harness = TestHarness::new("async_js_host_bridge_does_not_gain_write_permission");
    let root = harness.temp_path(".");
    let tool = pi::eval::EvalTool::new(&root);
    let result=block_on(tool.execute("denied",json!({"kernel":"js","code":"await tool.call('write',{path:'forbidden.txt',content:'must not exist'})"}),None)).unwrap();
    assert!(result.is_error, "{}", text(&result));
    assert!(!root.join("forbidden.txt").exists());
    let result = block_on(tool.execute(
        "after",
        json!({"kernel":"js","code":"new Promise(resolve=>setTimeout(resolve,0,42))"}),
        None,
    ))
    .unwrap();
    assert!(!result.is_error, "{}", text(&result));
    assert!(text(&result).contains("42"));
}

#[test]
fn async_js_timeout_is_disclosed_and_next_cell_is_usable() {
    let harness = TestHarness::new("async_js_timeout_is_disclosed_and_next_cell_is_usable");
    let tool = pi::eval::EvalTool::new(&harness.temp_path("."));
    let result=block_on(tool.execute("timeout",json!({"kernel":"js","timeout_secs":1,"code":"globalThis.old=42; await sleep(60000); old=99"}),None)).unwrap();
    assert!(result.is_error);
    assert!(text(&result).contains("EVAL_STATE_RESET"));
    let result =
        block_on(tool.execute("fresh", json!({"kernel":"js","code":"typeof old"}), None)).unwrap();
    assert!(!result.is_error, "{}", text(&result));
    assert!(text(&result).contains("undefined"));
}
