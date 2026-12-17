use super::{JsCellResponse, JsKernel};
use std::time::{Duration, Instant};

fn cell(kernel: &JsKernel, code: &str) -> JsCellResponse {
    kernel
        .submit(code.to_string(), Instant::now() + Duration::from_secs(5))
        .unwrap()
        .recv_timeout(Duration::from_secs(10))
        .expect("kernel must answer the cell")
}

#[test]
fn caught_allocation_failure_can_continue_within_the_same_finite_cap() {
    let kernel =
        JsKernel::spawn_in_with_memory_limit(&std::env::current_dir().unwrap(), 8 * 1024 * 1024) // ubs:ignore[rust.ownership.unwrap-expect] -- This capped test requires a current directory and a successfully created kernel.
            .unwrap();
    let response = succeeds(
        &kernel,
        "globalThis.kept = 17; let caught = false; try { 'x'.repeat(40_000_000) } catch (_) { caught = true }; [caught, kept]",
    );
    assert_eq!(response.result.as_deref(), Some("[true,17]"));
    assert_eq!(succeeds(&kernel, "kept").result.as_deref(), Some("17"));
}

#[test]
fn uncaught_allocation_failure_preserves_receipts_and_next_cell_runs() {
    let kernel =
        JsKernel::spawn_in_with_memory_limit(&std::env::current_dir().unwrap(), 8 * 1024 * 1024) // ubs:ignore[rust.ownership.unwrap-expect] -- This capped test requires a current directory and a successfully created kernel.
            .unwrap();
    succeeds(&kernel, "globalThis.beforeOom = 17");
    let response = cell(
        &kernel,
        "console.log('oom receipt'); globalThis.partial = 'x'.repeat(40_000_000)",
    );
    assert!(!response.ok, "allocation failure must fail the cell");
    assert!(
        response.allocation_failure
            || response
                .error
                .as_deref()
                .is_some_and(|error| error.to_ascii_lowercase().contains("memory")),
        "failure must come from allocation pressure, not the cell deadline"
    );
    assert!(response.console.contains("oom receipt"));
    let next = succeeds(&kernel, "[typeof beforeOom, typeof partial]");
    assert!(matches!(
        next.result.as_deref(),
        Some("[\"undefined\",\"undefined\"]" | "[\"number\",\"undefined\"]")
    ));
}

#[test]
fn independent_per_call_kernels_have_separate_namespaces_and_each_get_a_cap() {
    let cwd = std::env::current_dir().unwrap(); // ubs:ignore[rust.ownership.unwrap-expect] -- Both isolated kernels need the same test working directory.
    let first = JsKernel::spawn_in_with_memory_limit(&cwd, 8 * 1024 * 1024).unwrap(); // ubs:ignore[rust.ownership.unwrap-expect] -- The first capped kernel is required to exercise its private namespace.
    let second = JsKernel::spawn_in_with_memory_limit(&cwd, 8 * 1024 * 1024).unwrap(); // ubs:ignore[rust.ownership.unwrap-expect] -- The second capped kernel is required to verify namespace isolation.
    succeeds(
        &first,
        "globalThis.privateMarker = 31; 'x'.repeat(2_000_000).length",
    );
    assert_eq!(
        succeeds(&first, "privateMarker").result.as_deref(),
        Some("31")
    );
    let allocation = cell(&first, "'x'.repeat(40_000_000)");
    assert!(
        !allocation.ok,
        "first kernel must remain within its own cap"
    );
    assert_eq!(
        succeeds(&second, "typeof privateMarker").result.as_deref(),
        Some("\"undefined\"")
    );
}

fn succeeds(kernel: &JsKernel, code: &str) -> JsCellResponse {
    let response = cell(kernel, code);
    assert!(response.ok, "cell failed: {:?}", response.error);
    response
}

#[test]
fn rquickjs_typed_allocation_error_is_marked_for_host_retirement() {
    let runtime = rquickjs::Runtime::new().unwrap(); // ubs:ignore[rust.ownership.unwrap-expect] -- This focused test needs a concrete QuickJS runtime to construct the typed allocation error.
    let context = rquickjs::Context::full(&runtime).unwrap(); // ubs:ignore[rust.ownership.unwrap-expect] -- The allocation error response must be exercised in a valid QuickJS context.
    context.with(|ctx| {
        let response = super::error_response(&ctx, &rquickjs::Error::Allocation);
        assert!(!response.ok);
        assert!(response.allocation_failure);
        assert!(response.error.as_deref().unwrap().contains("Allocation")); // ubs:ignore[rust.ownership.unwrap-expect] -- The typed allocation response is required to carry its error payload before this assertion.
    });
}

#[test]
fn serialization_pressure_never_becomes_success_with_a_dropped_result() {
    let runtime = rquickjs::Runtime::new().unwrap(); // ubs:ignore[rust.ownership.unwrap-expect] -- Serialization pressure requires a concrete QuickJS runtime for this focused test.
    runtime.set_memory_limit(8 * 1024 * 1024);
    let context = rquickjs::Context::full(&runtime).unwrap(); // ubs:ignore[rust.ownership.unwrap-expect] -- A valid QuickJS context is required to exercise serialization under the configured memory cap.
    context.with(|ctx| {
        let response = match ctx.eval("'x'.repeat(4_000_000)") {
            Ok(value) => super::extract_result(&ctx, &value, false),
            Err(error) => super::error_response(&ctx, &error),
        };
        assert!(
            !response.ok || response.result.is_some(),
            "typed allocation pressure must not become ok:true with result=None"
        );
    });
}

#[test]
fn runtime_syntax_errors_do_not_execute_a_cell_twice() {
    for failure in [
        "throw new SyntaxError('runtime marker')",
        "JSON.parse('{')",
        "new RegExp('[')",
        "eval('const =')",
    ] {
        let kernel = JsKernel::spawn().unwrap();
        succeeds(&kernel, "globalThis.executions = 0");
        let response = cell(
            &kernel,
            &format!("globalThis.executions++; console.log('once'); {failure}"),
        );
        assert!(!response.ok, "runtime failure must not become success");
        assert_eq!(response.console, "once\n");
        assert_eq!(succeeds(&kernel, "executions").result.as_deref(), Some("1"));
    }
}

#[test]
fn runtime_syntax_error_cannot_repeat_a_host_tool_call() {
    let kernel = JsKernel::spawn().unwrap();
    let response = kernel
        .submit(
            "tool.read('one.txt'); throw new SyntaxError('after bridge')".into(),
            Instant::now() + Duration::from_secs(5),
        )
        .unwrap();
    let request = kernel.bridge.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(request.tool, "read");
    assert_eq!(request.input["path"], "one.txt");
    request.reply.send(Ok("content".into())).unwrap();
    let outcome = response.recv_timeout(Duration::from_secs(10)).unwrap();
    assert!(!outcome.ok);
    assert!(
        kernel.bridge.try_recv().is_err(),
        "bridge must be called once"
    );
}

#[test]
fn parse_errors_execute_no_prefix_statements() {
    let kernel = JsKernel::spawn().unwrap();
    succeeds(&kernel, "globalThis.parseCount = 0");
    for code in [
        "parseCount++; const = 1",
        "parseCount++; await Promise.resolve(1); const = 1",
    ] {
        assert!(!cell(&kernel, code).ok);
        assert_eq!(succeeds(&kernel, "parseCount").result.as_deref(), Some("0"));
    }
}

#[test]
fn script_lexical_bindings_keep_their_persistent_scope() {
    let kernel = JsKernel::spawn().unwrap();
    succeeds(
        &kernel,
        "let accumulated = 2; const factor = 3; function scale(x) { return x * factor; }",
    );
    assert_eq!(
        succeeds(&kernel, "accumulated += scale(4)")
            .result
            .as_deref(),
        Some("14")
    );
    assert!(!cell(&kernel, "let accumulated = 99").ok);
    assert_eq!(
        succeeds(&kernel, "accumulated").result.as_deref(),
        Some("14")
    );
}

#[test]
fn top_level_await_still_executes_once_and_retains_explicit_globals() {
    let kernel = JsKernel::spawn().unwrap();
    succeeds(&kernel, "globalThis.asyncCount = 0");
    succeeds(
        &kernel,
        "globalThis.asyncCount++; globalThis.answer = await Promise.resolve(42)",
    );
    assert_eq!(
        succeeds(&kernel, "[asyncCount, answer]").result.as_deref(),
        Some("[1,42]")
    );
    assert!(
        !cell(
            &kernel,
            "asyncCount++; await Promise.reject(new SyntaxError('async failure'))"
        )
        .ok
    );
    assert_eq!(succeeds(&kernel, "asyncCount").result.as_deref(), Some("2"));
}

#[test]
fn replacing_function_global_does_not_replace_the_parse_probe() {
    let kernel = JsKernel::spawn().unwrap();
    succeeds(
        &kernel,
        "globalThis.probes = 0; globalThis.Function = () => { probes++; throw new Error('not a parser'); }",
    );
    assert_eq!(succeeds(&kernel, "6 * 7").result.as_deref(), Some("42"));
    succeeds(&kernel, "await Promise.resolve(1)");
    assert_eq!(succeeds(&kernel, "probes").result.as_deref(), Some("0"));
}

#[test]
fn async_looking_literals_and_nested_functions_remain_scripts() {
    let kernel = JsKernel::spawn().unwrap();
    succeeds(
        &kernel,
        "const spelling = 'await tool.read(x)'; let tick = 0; async function next() { return ++tick; }",
    );
    succeeds(&kernel, "/* await */ next()");
    assert_eq!(
        succeeds(&kernel, "[spelling, tick]").result.as_deref(),
        Some("[\"await tool.read(x)\",1]")
    );
}

#[test]
fn top_level_await_reports_its_completion_value_not_the_grammar_wrapper() {
    let kernel = JsKernel::spawn().unwrap();
    succeeds(&kernel, "globalThis.side = 0");
    // Async-grammar cells must serialize the awaited completion. QuickJS hands
    // the wrapper back, so a regression here shows up as `{"value":…}`.
    assert_eq!(
        succeeds(&kernel, "side++; await Promise.resolve(42)")
            .result
            .as_deref(),
        Some("42")
    );
    assert_eq!(succeeds(&kernel, "side").result.as_deref(), Some("1"));
    assert_eq!(
        succeeds(&kernel, "await Promise.resolve({answer: 7})")
            .result
            .as_deref(),
        Some("{\"answer\":7}")
    );
    // An async cell with no completion value is still `undefined`.
    assert!(
        succeeds(&kernel, "await Promise.resolve(1); console.log('done')")
            .result
            .is_none()
    );
    // An explicit `null` completion stays distinguishable from `undefined`.
    assert_eq!(
        succeeds(&kernel, "await Promise.resolve(null)")
            .result
            .as_deref(),
        Some("null")
    );
    assert!(succeeds(&kernel, "undefined").result.is_none());
}

#[test]
fn ordinary_and_promise_objects_named_value_are_not_unwrapped() {
    let kernel = JsKernel::spawn().unwrap();
    for code in [
        "({value: 7, keep: true})",
        "Promise.resolve({value: 7, keep: true})",
    ] {
        let result = succeeds(&kernel, code).result.unwrap();
        let object: serde_json::Value = serde_json::from_str(&result).unwrap();
        assert_eq!(object, serde_json::json!({"value":7,"keep":true}));
    }
}
