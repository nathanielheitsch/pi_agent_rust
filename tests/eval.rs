//! Integration tests for the eval tool (bd-cv653.1.4).
//!
//! Acceptance coverage (harness-logged per the global mandate):
//! 1. JS kernel: const → mutate → top-level await, state persists.
//! 2. Python kernel: variable persists; tool.read from inside Python
//!    returns file content.
//! 3. Kernel crash → auto-restart with explicit state loss.
//! 4. Bridge policy: workspace-outside read denied like a direct read.
//! 5. Session end kills the kernel tree (no orphans).
//! 6. Python async cells retain loop/context/task state, preserve bridge
//!    restrictions, and recover from exceptions and host-side timeouts.
//! 7. File-backed Python cells retain state and import context, reload only
//!    explicitly, and reject malformed, oversized, or outside-workspace loads.
//!
//! Logging: structured JSONL per tests/common/logging.rs, v2-validated,
//! recorded as artifacts.
#![recursion_limit = "256"]

mod common;

use async_trait::async_trait;
use common::TestHarness;
use common::logging::validate_jsonl_v2_only;
use futures::Stream;
use pi::agent::{Agent, AgentConfig, AgentSession};
use pi::compaction::ResolvedCompactionSettings;
use pi::error::{Error, Result};
use pi::model::{
    AssistantMessage, ContentBlock, StopReason, StreamEvent, TextContent, ToolCall, Usage,
};
use pi::provider::{Context, Provider, StreamOptions};
use pi::session::{Session, SessionEntry, SessionMessage};
use pi::tools::{Tool, ToolEffects, ToolOutput, ToolRegistry, ToolUpdate};
use serde_json::json;
use std::collections::HashMap;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

struct EvalProgramProvider {
    code: String,
    followup_code: Option<String>,
    calls: AtomicUsize,
}

impl EvalProgramProvider {
    fn message(&self, reason: StopReason, content: Vec<ContentBlock>) -> AssistantMessage {
        AssistantMessage {
            content,
            api: self.api().to_owned(),
            provider: self.name().to_owned(),
            model: self.model_id().to_owned(),
            usage: Usage::default(),
            stop_reason: reason,
            stop_details: None,
            error_message: None,
            timestamp: 0,
        }
    }
}

#[async_trait]
impl Provider for EvalProgramProvider {
    fn name(&self) -> &'static str {
        "eval-concurrency-fixture"
    }
    fn api(&self) -> &'static str {
        "fixture"
    }
    fn model_id(&self) -> &'static str {
        "eval-concurrency-fixture"
    }

    async fn stream(
        &self,
        _context: &Context<'_>,
        _options: &StreamOptions,
    ) -> Result<Pin<Box<dyn Stream<Item = Result<StreamEvent>> + Send>>> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        let program = match call {
            0 => Some(("eval-concurrency-call", self.code.as_str())),
            1 => self
                .followup_code
                .as_deref()
                .map(|code| ("eval-recovery-call", code)),
            _ => None,
        };
        let message = if let Some((id, code)) = program {
            self.message(
                StopReason::ToolUse,
                vec![ContentBlock::ToolCall(ToolCall {
                    id: id.into(),
                    name: "eval".into(),
                    arguments: json!({"kernel":"js", "code":code}),
                    thought_signature: None,
                })],
            )
        } else {
            self.message(
                StopReason::Stop,
                vec![ContentBlock::Text(TextContent::new("done"))],
            )
        };
        let partial = self.message(StopReason::Stop, Vec::new());
        Ok(Box::pin(futures::stream::iter(vec![
            Ok(StreamEvent::Start { partial }),
            Ok(StreamEvent::Done {
                reason: message.stop_reason,
                message,
            }),
        ])))
    }
}

struct ReadProbe {
    gates: Mutex<HashMap<String, futures::channel::oneshot::Receiver<()>>>,
    started: std::sync::mpsc::Sender<(String, String)>,
    active: AtomicUsize,
    maximum_active: AtomicUsize,
}

struct ActiveReadGuard(Arc<ReadProbe>);

impl Drop for ActiveReadGuard {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, Ordering::SeqCst);
    }
}

type AgentEvalResult = (
    Result<AssistantMessage>,
    Arc<asupersync::sync::Mutex<Session>>,
);

struct AgentEvalRun {
    join: Option<std::thread::JoinHandle<AgentEvalResult>>,
    gates: Arc<Mutex<HashMap<String, futures::channel::oneshot::Sender<()>>>>,
    cancel: Option<futures::channel::oneshot::Sender<()>>,
}

impl AgentEvalRun {
    fn release(&self, path: &str) {
        let gate = self.gates.lock().unwrap().remove(path); // ubs:ignore[rust.async.lock-unwrap] -- This short fixture control lock has no await; poison intentionally fails release(), unlike best-effort Drop.
        gate.expect("fixture gate exists")
            .send(())
            .expect("read is held");
    }

    fn release_if_pending(&self, path: &str) -> bool {
        let gate = { self.gates.lock().unwrap().remove(path) };
        gate.is_some_and(|gate| gate.send(()).is_ok())
    }

    fn join(mut self) -> std::thread::Result<AgentEvalResult> {
        let cancel = self.cancel.take();
        let result = self.join.take().expect("Agent runner is available").join();
        drop(cancel);
        result
    }
}

impl Drop for AgentEvalRun {
    fn drop(&mut self) {
        if let Some(cancel) = self.cancel.take() {
            let _ = cancel.send(());
        } else {
            let mut gates = self
                .gates
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for (_, gate) in gates.drain() {
                let _ = gate.send(());
            }
        }
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

#[test]
fn agent_eval_drop_releases_remaining_gates_after_mutex_poisoning() {
    let (release, mut wait) = futures::channel::oneshot::channel();
    let gates = Arc::new(Mutex::new(HashMap::from([("0".to_owned(), release)])));
    let poison_gates = Arc::clone(&gates);
    let intentional_panic = std::panic::catch_unwind(move || {
        let _guard = poison_gates.lock().expect("fresh fixture gate map"); // ubs:ignore[rust.ownership.unwrap-expect] -- The fresh fixture mutex must lock so the intentional panic poisons its held guard.
        panic!("intentional fixture gate-map poisoning"); // ubs:ignore[rust.ownership.panic-macro] -- This caught ordinary panic deliberately creates the poisoned mutex exercised by teardown.
    });
    assert!(intentional_panic.is_err()); // ubs:ignore[rust.panic.assert-macros] -- The fixture must witness the deliberate panic being caught before runner teardown.
    assert!(gates.is_poisoned()); // ubs:ignore[rust.panic.assert-macros] -- Require actual gate-map poison, not merely a caught unrelated failure.
    let runner = AgentEvalRun {
        join: None,
        gates,
        cancel: None,
    };
    drop(runner);
    assert!(matches!(wait.try_recv(), Ok(Some(())))); // ubs:ignore[rust.panic.assert-macros] -- The real oneshot must receive the cleanup send; pending or sender cancellation must fail.
}

struct PendingAdmissionHost {
    gate: Mutex<Option<futures::channel::oneshot::Receiver<()>>>,
    started: std::sync::mpsc::Sender<()>,
    executions: AtomicUsize,
}

#[async_trait]
impl pi::tools::ToolInvocationHost for PendingAdmissionHost {
    async fn call_tool(&self, call: ToolCall, _expected_session: &str) -> Result<ToolOutput> {
        self.executions.fetch_add(1, Ordering::SeqCst);
        Ok(ToolOutput {
            content: vec![ContentBlock::Text(TextContent::new(
                call.arguments["path"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
            ))],
            details: None,
            is_error: false,
        })
    }

    async fn reserve_eval_read(
        &self,
        _call: &ToolCall,
        _expected_session: &str,
    ) -> Result<Option<pi::tools::EvalReadAdmission>> {
        let _ = self.started.send(());
        let gate = self
            .gate
            .lock()
            .unwrap()
            .take()
            .expect("one admission lookup");
        gate.await
            .map_err(|_| Error::tool("eval", "fixture admission gate dropped"))?;
        Ok(None)
    }

    async fn call_tool_for_eval(
        &self,
        _admission: pi::tools::EvalReadAdmission,
    ) -> Result<ToolOutput> {
        Err(Error::tool("eval", "fixture never grants read admission"))
    }
}

#[expect(
    clippy::unnecessary_wraps,
    reason = "Fixture must match the typed secret-discovery callback Result signature."
)]
const fn no_secrets(_: &[&str]) -> Result<Vec<String>> {
    Ok(Vec::new())
}

struct GatedReadTool(Arc<ReadProbe>);

#[async_trait]
impl Tool for GatedReadTool {
    fn name(&self) -> &'static str {
        "read"
    }
    fn label(&self) -> &'static str {
        "Fixture read"
    }
    fn description(&self) -> &'static str {
        "Controllable native read for eval scheduling tests."
    }
    fn parameters(&self) -> serde_json::Value {
        json!({"type":"object", "properties":{"path":{"type":"string"}}, "required":["path"]})
    }
    fn effects(&self) -> ToolEffects {
        ToolEffects::read()
    }
    fn effects_for_input(&self, _input: &serde_json::Value) -> ToolEffects {
        ToolEffects::read()
    }

    async fn execute(
        &self,
        tool_call_id: &str,
        input: serde_json::Value,
        _on_update: Option<Box<dyn Fn(ToolUpdate) + Send + Sync>>,
    ) -> Result<ToolOutput> {
        let path = input
            .get("path")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| Error::tool("read", "fixture path missing"))?
            .to_owned();
        let gate = self
            .0
            .gates
            .lock()
            .unwrap()
            .remove(&path)
            .ok_or_else(|| Error::tool("read", "unexpected fixture read"))?;
        let active = self.0.active.fetch_add(1, Ordering::SeqCst) + 1;
        let _active_guard = ActiveReadGuard(Arc::clone(&self.0));
        self.0.maximum_active.fetch_max(active, Ordering::SeqCst);
        let _ = self.0.started.send((path.clone(), tool_call_id.to_owned()));
        let released = gate.await;
        released.map_err(|_| Error::tool("read", "fixture gate dropped"))?;
        let content = if path.starts_with("huge") {
            "x".repeat(1_100_000)
        } else {
            format!("R{path}")
        };
        Ok(ToolOutput {
            content: vec![ContentBlock::Text(TextContent::new(content))],
            details: None,
            is_error: false,
        })
    }
}

type AgentEvalHandles = (
    AgentEvalRun,
    std::sync::mpsc::Receiver<(String, String)>,
    std::sync::mpsc::Receiver<()>,
    Arc<ReadProbe>,
);

fn start_agent_eval(code: &str, root: &std::path::Path) -> AgentEvalHandles {
    start_agent_eval_with_followup(code, None, root)
}

fn start_agent_eval_with_followup(
    code: &str,
    followup_code: Option<&str>,
    root: &std::path::Path,
) -> AgentEvalHandles {
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let mut gates = HashMap::new();
    let mut gate_receivers = HashMap::new();
    for path in (0..5)
        .map(|index| index.to_string())
        .chain((0..4).map(|index| format!("huge{index}")))
    {
        let (release, wait) = futures::channel::oneshot::channel();
        gates.insert(path.clone(), release); // ubs:ignore[rust.collections.clone-in-loop] -- The fixed nine-key fixture needs separate owned keys for release and receiver maps.
        gate_receivers.insert(path, wait);
    }
    let read = Arc::new(ReadProbe {
        gates: Mutex::new(gate_receivers),
        started: started_tx,
        active: AtomicUsize::new(0),
        maximum_active: AtomicUsize::new(0),
    });
    let gates = Arc::new(Mutex::new(gates));
    let provider: Arc<dyn Provider> = Arc::new(EvalProgramProvider {
        code: code.to_owned(),
        followup_code: followup_code.map(str::to_owned),
        calls: AtomicUsize::new(0),
    });
    let tools = ToolRegistry::from_tools(vec![
        Box::new(pi::eval::EvalTool::new(root)),
        Box::new(GatedReadTool(Arc::clone(&read))),
        Box::new(pi::tools::WriteTool::new(root)),
    ]);
    let agent = Agent::new(provider, tools, AgentConfig::default());
    let (update_tx, update_rx) = std::sync::mpsc::channel();
    let session = Arc::new(asupersync::sync::Mutex::new(Session::create_with_dir(
        Some(root.to_path_buf()),
    )));
    let session_for_task = Arc::clone(&session);
    let (cancel_tx, cancel_rx) = futures::channel::oneshot::channel();
    let task = std::thread::spawn(move || {
        let mut agent_session = AgentSession::new(
            agent,
            Arc::clone(&session_for_task),
            false,
            ResolvedCompactionSettings::default(),
        );
        let operation = Box::pin(agent_session.run_text(
            "run eval concurrency fixture".into(),
            move |event| {
                if let pi::agent::AgentEvent::ToolExecutionUpdate { partial_result, .. } = event {
                    let text = partial_result
                        .content
                        .iter()
                        .filter_map(|block| match block {
                            ContentBlock::Text(text) => Some(text.text.as_str()),
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                        .join("\n");
                    if text.contains("MIXED_REFUSAL_OBSERVED")
                        || text.contains("PRESSURE_ALLOCATION_FAILED")
                    {
                        let _ = update_tx.send(());
                    }
                }
            },
        ));
        let cancel = Box::pin(cancel_rx);
        let result = block_on_local(async move {
            match futures::future::select(operation, cancel).await {
                futures::future::Either::Left((result, _)) => result,
                futures::future::Either::Right((_, operation)) => {
                    drop(operation);
                    Err(Error::tool("eval", "fixture dropped the pinned Agent run"))
                }
            }
        });
        (result, session_for_task)
    });
    (
        AgentEvalRun {
            join: Some(task),
            gates,
            cancel: Some(cancel_tx),
        },
        started_rx,
        update_rx,
        read,
    )
}

fn eval_result_details(
    session: &Arc<asupersync::sync::Mutex<Session>>,
) -> (String, serde_json::Value) {
    block_on_local(async {
        let cx = asupersync::Cx::for_testing();
        let session = session.lock(&cx).await.expect("lock session");
        for entry in session.entries_for_current_path() {
            if let SessionEntry::Message(entry) = entry
                && let SessionMessage::ToolResult {
                    tool_name,
                    content,
                    details,
                    ..
                } = &entry.message
                && tool_name == "eval"
            {
                let text = content
                    .iter()
                    .filter_map(|block| match block {
                        ContentBlock::Text(text) => Some(text.text.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                return (text, details.clone().unwrap_or(serde_json::Value::Null));
            }
        }
        panic!("Agent session did not record the eval ToolResult") // ubs:ignore[rust.ownership.panic-macro] -- This fixture must fail if the real Agent session omitted its eval result.
    })
}

#[test]
#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "Literal braces belong to guest JS source code, not Rust formatting."
)]
fn agent_eval_overlaps_four_native_reads_and_preserves_ordered_delivery_and_receipts() {
    let case = "agent_eval_overlaps_four_native_reads_and_preserves_ordered_delivery_and_receipts";
    let harness = TestHarness::new(case);
    let root = harness.temp_path(".");
    let (runner, started, _updates, probe) = start_agent_eval(
        "await Promise.all(Array.from({length:5},(_,i)=>tool.call('read',{path:String(i)})))",
        &root,
    );
    let mut ids = HashMap::new();
    for expected in 0..4 {
        let (path, call_id) = started
            .recv_timeout(Duration::from_secs(10))
            .expect("four reads start");
        assert_eq!(
            path,
            expected.to_string(), // ubs:ignore[rust.perf.string-alloc-in-loop] -- Four fixed start witnesses need owned expected path strings to verify input order.
            "reservations start in input order"
        );
        ids.insert(path, call_id);
    }
    assert!(
        started.recv_timeout(Duration::from_millis(30)).is_err(),
        "fifth read waits while all four peers are held"
    );

    for path in ["3", "2", "1"] {
        runner.release(path);
        assert!(
            started.recv_timeout(Duration::from_millis(20)).is_err(),
            "completed but undelivered replies retain their four slots"
        );
    }
    runner.release("0");
    let (fifth, fifth_id) = started
        .recv_timeout(Duration::from_secs(10))
        .expect("delivery of the head releases one slot");
    assert_eq!(fifth, "4");
    ids.insert(fifth, fifth_id);
    runner.release_if_pending("4");

    let (result, session) = runner.join().expect("Agent worker thread");
    result.expect("Agent run completes through production host");
    assert_eq!(probe.maximum_active.load(Ordering::SeqCst), 4);
    let (text, details) = eval_result_details(&session);
    assert!(
        text.contains("[\"R0\",\"R1\",\"R2\",\"R3\",\"R4\"]"),
        "Promise.all preserves input order: {text}"
    );
    let calls = details["toolCalls"]["calls"]
        .as_array()
        .expect("native tool receipts");
    assert_eq!(calls.len(), 5);
    for (index, call) in calls.iter().enumerate() {
        let path = index.to_string(); // ubs:ignore[rust.perf.string-alloc-in-loop] -- The preceding five-receipt assertion bounds these owned path keys used for native-ID lookup.
        assert_eq!(call["toolCallId"], ids[&path]);
        assert_eq!(call["status"], "completed");
        assert_eq!(call["isError"], false);
    }
    finish_case(&harness, case);
}

#[test]
#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "Literal braces belong to guest JS source code, not Rust formatting."
)]
#[expect(
    clippy::too_many_lines,
    reason = "Keep the ordered pressure, release, Promise and native-receipt assertions together."
)]
fn agent_eval_result_overflow_drops_new_body_and_closes_queued_admission() {
    let case = "agent_eval_result_overflow_drops_new_body_and_closes_queued_admission";
    let harness = TestHarness::new(case);
    let root = harness.temp_path(".");
    let code = r"
const paths = ['huge0','huge1','huge2','huge3','4'];
const perPath = new Array(paths.length);
const settled = await Promise.all(paths.map((path, index) =>
    tool.result('read', {path}).then(
        () => {
            perPath[index] = {path, status: 'fulfilled'};
            return true;
        },
        error => {
            perPath[index] = {
                path,
                status: 'rejected',
                error: {
                    name: String(error?.name ?? typeof error).slice(0, 32),
                    code: typeof error?.code === 'string' ? error.code.slice(0, 64) : null,
                    message: String(error?.message ?? error).slice(0, 128)
                }
            };
            return false;
        }
    )
));
console.log('EVAL_OVERFLOW_PATH_STATUS=' + JSON.stringify(perPath));
settled
";
    let (runner, started, _updates, probe) = start_agent_eval(code, &root);
    let mut first_starts = Vec::with_capacity(4);
    for expected in 0..4 {
        let start = started.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(start.0, format!("huge{expected}")); // ubs:ignore[rust.perf.string-alloc-in-loop] -- Four fixed huge-read starts need their formatted expected path values for order checks.
        first_starts.push(start);
    }
    for path in ["huge3", "huge2", "huge1"] {
        runner.release(path);
    }
    assert!(
        started.recv_timeout(Duration::from_millis(30)).is_err(),
        "the fifth effect is still behind four undelivered structured replies"
    );
    runner.release("huge0");
    // Release this gate defensively so a regression cannot strand the Agent
    // thread; the assertion below still proves whether execute was reached.
    runner.release("4");
    let (result, session) = runner.join().expect("Agent worker thread");
    result.expect("overflow is returned as a caught bridge error");
    let later_starts = started.try_iter().collect::<Vec<_>>();
    assert!(
        later_starts.iter().all(|(path, _)| path != "4"),
        "overflow must close queued admission without a fifth Tool::execute: {later_starts:?}"
    );
    assert_eq!(probe.maximum_active.load(Ordering::SeqCst), 4);
    let (text, details) = eval_result_details(&session);
    assert!(
        text.contains("false"),
        "oversized aggregate results reject at least one Promise: {text}"
    );
    let calls = details["toolCalls"]["calls"]
        .as_array()
        .expect("native receipts");
    // Observe only bounded identities/statuses, never structured result bodies.
    let per_path = text
        .lines()
        .find_map(|line| line.strip_prefix("EVAL_OVERFLOW_PATH_STATUS="))
        .map_or_else(
            || "<missing per-path observation>".to_owned(),
            |line| line.chars().take(8192).collect::<String>(),
        );
    let starts = first_starts
        .iter()
        .map(|(path, id)| {
            json!({
                "path": path.chars().take(16).collect::<String>(),
                "toolCallId": id.chars().take(64).collect::<String>()
            })
        })
        .collect::<Vec<_>>();
    let receipts = calls
        .iter()
        .take(64)
        .map(|call| {
            json!({
                "toolCallId": call["toolCallId"].as_str().unwrap_or("<missing>")
                    .chars().take(64).collect::<String>(),
                "status": call["status"].as_str().unwrap_or("<missing>")
                    .chars().take(32).collect::<String>()
            })
        })
        .collect::<Vec<_>>();
    harness.log().info(
        "overflow_observation",
        json!({
            "perPath": per_path,
            "firstFourStarts": starts,
            "terminalReceipts": receipts,
            "receiptCount": calls.len(),
            "receiptObservationLimit": 64
        })
        .to_string(),
    );
    let per_path: Vec<serde_json::Value> =
        serde_json::from_str(&per_path).expect("complete per-path Promise observations");
    assert_eq!(
        per_path.len(),
        5,
        "all five guest Promises remain observable"
    );
    for ((path, status), observation) in [
        ("huge0", "rejected"),
        ("huge1", "fulfilled"),
        ("huge2", "fulfilled"),
        ("huge3", "fulfilled"),
        ("4", "rejected"),
    ]
    .into_iter()
    .zip(&per_path)
    {
        assert_eq!(observation["path"], path);
        assert_eq!(observation["status"], status);
    }
    for (index, message) in [
        (
            0,
            "EVAL_BRIDGE_LIMIT: concurrent result byte budget exceeded",
        ),
        (
            4,
            "EVAL_BRIDGE_LIMIT: queued bridge operations were revoked",
        ),
    ] {
        assert_eq!(per_path[index]["error"]["name"], "Error");
        assert_eq!(
            per_path[index]["error"].get("code"),
            Some(&serde_json::Value::Null)
        );
        assert_eq!(per_path[index]["error"]["message"], message);
    }
    assert!(
        per_path[1..4]
            .iter()
            .all(|observation| observation.get("error").is_none())
    );

    // The fifth refusal occurs before native reservation. Only the four
    // actually started reads have native IDs; delivery rejection is separate
    // from their successful native completion.
    assert_eq!(calls.len(), 4);
    assert_eq!(calls.len(), first_starts.len());
    let mut receipt_ids = std::collections::HashSet::new();
    for (call, (_, id)) in calls.iter().zip(&first_starts) {
        let receipt_id = call["toolCallId"].as_str().expect("native receipt ID");
        assert_eq!(receipt_id, id.as_str());
        assert!(receipt_ids.insert(receipt_id), "native IDs must be unique");
        assert_eq!(call["tool"], "read");
        assert_eq!(call["status"], "completed");
        assert_eq!(call["isError"], false);
    }
    assert_eq!(probe.active.load(Ordering::SeqCst), 0);
    finish_case(&harness, case);
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "Keep allocation failure, native drain, and same-session recovery in one causal fixture."
)]
#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "Literal braces belong to guest JS source code, not Rust formatting."
)]
fn agent_eval_uncaught_allocation_pressure_drains_reads_and_recovers_same_session() {
    let case = "agent_eval_uncaught_allocation_pressure_drains_reads_and_recovers_same_session";
    let harness = TestHarness::new(case);
    let root = harness.temp_path(".");
    // EvalTool::new uses the actual default 64 MiB JS cap; this is a valid
    // fixed-size allocation request above that cap, not a string-length limit.
    let code = "const pending=Array.from({length:5},(_,i)=>tool.call('read',{path:String(i)})); setTimeout(()=>{try{new ArrayBuffer(80_000_000);}catch(error){console.log('PRESSURE_ALLOCATION_FAILED');throw error;}throw new Error('PRESSURE_ALLOCATION_UNEXPECTED_SUCCESS');},2000); await Promise.all(pending)";
    let (runner, started, updates, probe) =
        start_agent_eval_with_followup(code, Some("424242"), &root);
    let mut first_starts = Vec::new();
    for expected in 0..4 {
        let start = started
            .recv_timeout(Duration::from_secs(10))
            .expect("four admitted reads start");
        assert_eq!(start.0, expected.to_string()); // ubs:ignore[rust.perf.string-alloc-in-loop] -- Four held pressure-fixture reads require owned expected path strings to prove start order.
        assert!(
            !start.1.is_empty(),
            "a real native call ID accompanies each start"
        );
        first_starts.push(start);
    }
    assert_eq!(probe.active.load(Ordering::SeqCst), 4);
    assert_eq!(probe.maximum_active.load(Ordering::SeqCst), 4);
    updates
        .recv_timeout(Duration::from_secs(10))
        .expect("the actual allocation fails while four native reads remain held");
    assert_eq!(probe.active.load(Ordering::SeqCst), 4);
    // This is a post-allocation-failure guest marker, not an observation of
    // a held native producer response or an exited/rebuilt realm.
    for path in ["0", "1", "2", "3", "4"] {
        runner.release_if_pending(path);
    }
    let (result, session) = runner.join().expect("Agent worker thread");
    result.expect("Agent completes the pressure failure and actual follow-up eval");
    let starts = started.try_iter().collect::<Vec<_>>();
    assert!(
        starts.iter().all(|(path, _)| path != "4"),
        "failed allocation must not admit a fifth read: {starts:?}"
    );
    assert!(
        starts.is_empty(),
        "only the original four reads execute: {starts:?}"
    );
    assert_eq!(probe.maximum_active.load(Ordering::SeqCst), 4);
    assert_eq!(probe.active.load(Ordering::SeqCst), 0);

    // Inspect the real ordered tool results from the same AgentSession, not
    // the provider's final assistant text or a synthesized recovery output.
    let eval_results = block_on_local(async {
        let cx = asupersync::Cx::for_testing();
        let session = session.lock(&cx).await.expect("lock session");
        let mut recorded = Vec::new();
        for entry in session.entries_for_current_path() {
            if let SessionEntry::Message(entry) = entry
                && let SessionMessage::ToolResult {
                    tool_call_id,
                    tool_name,
                    content,
                    details,
                    is_error,
                    ..
                } = &entry.message
            {
                let text = content
                    .iter()
                    .filter_map(|block| match block {
                        ContentBlock::Text(text) => Some(text.text.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                recorded.push((
                    tool_call_id.clone(),
                    tool_name.clone(),
                    *is_error,
                    text,
                    details.clone().unwrap_or(serde_json::Value::Null),
                ));
            }
        }
        recorded
    });
    assert_eq!(
        eval_results.len(),
        2,
        "both actual eval calls must be recorded"
    );
    let (first_id, first_name, first_is_error, first_text, first_details) = &eval_results[0];
    let (recovery_id, recovery_name, recovery_is_error, recovery_text, recovery_details) =
        &eval_results[1];
    assert_eq!(first_name, "eval");
    assert_eq!(recovery_name, "eval");
    assert_eq!(first_id, "eval-concurrency-call");
    assert_eq!(recovery_id, "eval-recovery-call");
    assert_ne!(first_id, recovery_id);
    assert!(
        *first_is_error,
        "uncaught pressure is a real failed eval result"
    );
    assert_eq!(first_details["kernel"], "js");
    assert_eq!(first_details["errorKind"], "exception");
    assert!(first_text.contains("PRESSURE_ALLOCATION_FAILED"));
    assert!(
        first_text.contains("out of memory"),
        "the fixed over-cap ArrayBuffer reports its allocator exception: {first_text}"
    );
    for substitute in [
        "EVAL_MEMORY_LIMIT",
        "EVAL_TIMEOUT",
        "EVAL_CANCELLED",
        "EVAL_SESSION_CHANGED",
        "EVAL_SESSION_UNAVAILABLE",
        "PRESSURE_ALLOCATION_UNEXPECTED_SUCCESS",
    ] {
        assert!(
            !first_text.contains(substitute),
            "not a substitute failure: {first_text}"
        );
    }
    let calls = first_details["toolCalls"]["calls"]
        .as_array()
        .expect("native receipts on the actual failed eval result");
    assert_eq!(calls.len(), 4);
    assert_eq!(calls.len(), first_starts.len());
    let mut receipt_ids = std::collections::HashSet::new();
    for (call, (_, id)) in calls.iter().zip(&first_starts) {
        let receipt_id = call["toolCallId"].as_str().expect("native receipt ID");
        assert_eq!(receipt_id, id.as_str());
        assert!(receipt_ids.insert(receipt_id), "native IDs must be unique");
        assert_eq!(call["tool"], "read");
        assert_eq!(call["status"], "completed");
        assert_eq!(call["isError"], false);
    }
    assert!(!*recovery_is_error, "the actual follow-up eval succeeds");
    assert_eq!(recovery_details["kernel"], "js");
    assert!(
        recovery_text.lines().any(|line| line == "424242"),
        "the real follow-up cell returns its fixed recovery value: {recovery_text}"
    );
    finish_case(&harness, case);
}

#[test]
fn agent_eval_input_limits_reject_oversized_calls_before_native_execution() {
    let case = "agent_eval_input_limits_reject_oversized_calls_before_native_execution";
    let harness = TestHarness::new(case);
    let root = harness.temp_path(".");
    let code = "await tool.call('read',{path:'0',pad:'x'.repeat(270000)}).then(()=>true,error=>error.message.includes('EVAL_ASYNC_LIMIT'))";
    let (runner, started, _updates, _probe) = start_agent_eval(code, &root);
    let (result, session) = runner.join().expect("Agent worker thread");
    result.expect("oversized per-call input is caught in the cell");
    assert!(
        started.try_recv().is_err(),
        "over-256-KiB request never reaches Tool::execute"
    );
    let (text, details) = eval_result_details(&session);
    assert!(text.contains("true"));
    assert!(
        details
            .get("toolCalls")
            .is_none_or(|calls| { calls["calls"].as_array().is_some_and(Vec::is_empty) }),
        "malformed preadmission input has no native receipt: {details:?}"
    );
    finish_case(&harness, case);
}

#[test]
#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "Literal braces belong to guest JS source code, not Rust formatting."
)]
fn agent_eval_aggregate_input_limit_rejects_fifth_request_without_receipt() {
    let case = "agent_eval_aggregate_input_limit_rejects_fifth_request_without_receipt";
    let harness = TestHarness::new(case);
    let root = harness.temp_path(".");
    let code = "await Promise.all(Array.from({length:5},(_,i)=>tool.call('read',{path:String(i),pad:'x'.repeat(220000)}).then(()=>true,()=>false)))";
    let (runner, started, _updates, _probe) = start_agent_eval(code, &root);
    for expected in 0..4 {
        let (path, _) = started
            .recv_timeout(Duration::from_secs(10))
            .expect("first four inputs fit aggregate queue budget");
        assert_eq!(path, expected.to_string()); // ubs:ignore[rust.perf.string-alloc-in-loop] -- Exactly four admitted input-budget reads require expected path strings before testing fifth-request refusal.
    }
    for path in ["0", "1", "2", "3"] {
        runner.release(path);
    }
    let (result, session) = runner.join().expect("Agent worker thread");
    result.expect("aggregate input refusal is caught and cell completes");
    assert!(
        started.try_recv().is_err(),
        "fifth input never reaches Tool::execute"
    );
    let (_text, details) = eval_result_details(&session);
    assert_eq!(details["toolCalls"]["calls"].as_array().unwrap().len(), 4);
    finish_case(&harness, case);
}

#[test]
#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "Literal braces belong to guest JS source code, not Rust formatting."
)]
fn agent_eval_sync_timer_refusal_returns_directly_and_recovers_async_delivery() {
    let case = "agent_eval_sync_timer_refusal_returns_directly_and_recovers_async_delivery";
    let harness = TestHarness::new(case);
    let root = harness.temp_path(".");
    let code = r"
const pending = Array.from({length:4},(_,i)=>tool.call('read',{path:String(i)}));
let syncError = '';
setTimeout(() => { try { tool.read('timer'); } catch (error) { syncError = error.message; console.log('MIXED_REFUSAL_OBSERVED'); } }, 0);
const values = await Promise.all(pending);
await sleep(0);
[values, syncError]
";
    let (runner, started, updates, probe) = start_agent_eval(code, &root);
    for expected in 0..4 {
        let (path, _) = started
            .recv_timeout(Duration::from_secs(10))
            .expect("four reads start");
        assert_eq!(path, expected.to_string()); // ubs:ignore[rust.perf.string-alloc-in-loop] -- This timer-refusal fixture checks four held read starts with their owned expected path values.
    }
    updates
        .recv_timeout(Duration::from_secs(10))
        .expect("sync refusal is observed before read peers are released");
    for path in ["3", "2", "1", "0"] {
        runner.release(path);
    }
    let (result, session) = runner.join().expect("Agent worker thread");
    result.expect("caught transport refusal lets the cell finish");
    assert_eq!(probe.maximum_active.load(Ordering::SeqCst), 4);
    let (text, details) = eval_result_details(&session);
    assert!(
        text.contains("EVAL_BRIDGE_MIXED_MODE"),
        "sync helper receives the explicit refusal: {text}"
    );
    let calls = details["toolCalls"]["calls"]
        .as_array()
        .expect("attempt receipts");
    assert_eq!(
        calls.len(),
        5,
        "four reads and one well-formed refused read are correlated"
    );
    assert_eq!(calls[4]["tool"], "read");
    assert_eq!(calls[4]["status"], "failed");
    assert_eq!(calls[4]["isError"], true);
    finish_case(&harness, case);
}

#[test]
fn agent_eval_sync_timer_refusal_is_observed_while_async_write_barrier_waits() {
    let case = "agent_eval_sync_timer_refusal_is_observed_while_async_write_barrier_waits";
    let harness = TestHarness::new(case);
    let root = harness.temp_path(".");
    let code = r"
const read = tool.call('read',{path:'0'});
const write = tool.call('write',{path:'barrier.txt',content:'written'});
let refused = false;
setTimeout(() => { try { tool.read('timer'); } catch (error) { refused = error.message.includes('EVAL_BRIDGE_MIXED_MODE'); console.log('MIXED_REFUSAL_OBSERVED'); } }, 0);
await Promise.all([read,write]);
refused
";
    let (runner, started, updates, _probe) = start_agent_eval(code, &root);
    assert_eq!(
        started.recv_timeout(Duration::from_secs(10)).unwrap().0,
        "0"
    );
    updates
        .recv_timeout(Duration::from_secs(10))
        .expect("sync refusal is observed while the write barrier waits");
    assert!(
        !root.join("barrier.txt").exists(),
        "write has not run while the earlier read is held"
    );
    runner.release("0");
    let (result, _session) = runner.join().expect("Agent worker thread");
    result.expect("async barrier completes after direct mixed refusal");
    finish_case(&harness, case);
}

#[test]
fn agent_eval_nonmixed_synchronous_native_read_remains_serial() {
    let case = "agent_eval_nonmixed_synchronous_native_read_remains_serial";
    let harness = TestHarness::new(case);
    let root = harness.temp_path(".");
    let (runner, started, _updates, probe) = start_agent_eval("tool.read('0')", &root);
    let (path, _) = started
        .recv_timeout(Duration::from_secs(10))
        .expect("sync read starts");
    assert_eq!(path, "0");
    runner.release("0");
    let (result, session) = runner.join().expect("Agent worker thread");
    result.expect("nonmixed synchronous call completes");
    assert_eq!(probe.maximum_active.load(Ordering::SeqCst), 1);
    let (text, details) = eval_result_details(&session);
    assert!(text.contains("R0"));
    assert_eq!(details["toolCalls"]["calls"][0]["status"], "completed");
    finish_case(&harness, case);
}

#[test]
fn agent_eval_write_barrier_waits_for_prior_read_and_blocks_later_read() {
    let case = "agent_eval_write_barrier_waits_for_prior_read_and_blocks_later_read";
    let harness = TestHarness::new(case);
    let root = harness.temp_path(".");
    let output = root.join("barrier.txt");
    let code = "await Promise.all([tool.call('read',{path:'0'}),tool.call('write',{path:'barrier.txt',content:'written'}),tool.call('read',{path:'1'})])";
    let (runner, started, _updates, probe) = start_agent_eval(code, &root);
    assert_eq!(
        started.recv_timeout(Duration::from_secs(10)).unwrap().0,
        "0"
    );
    assert!(
        !output.exists(),
        "write barrier waits for the earlier held read"
    );
    assert!(
        started.recv_timeout(Duration::from_millis(20)).is_err(),
        "later read cannot overtake the write barrier"
    );
    runner.release("0");
    assert_eq!(
        started.recv_timeout(Duration::from_secs(10)).unwrap().0,
        "1"
    );
    assert_eq!(std::fs::read_to_string(&output).unwrap(), "written");
    runner.release("1");
    let (result, session) = runner.join().expect("Agent worker thread");
    result.expect("read-write-read barrier sequence completes");
    assert_eq!(probe.maximum_active.load(Ordering::SeqCst), 1);
    finish_case(&harness, case);
    let _ = session;
}

#[test]
fn agent_eval_metadata_request_is_a_barrier_between_reads() {
    let case = "agent_eval_metadata_request_is_a_barrier_between_reads";
    let harness = TestHarness::new(case);
    let root = harness.temp_path(".");
    let code = "await Promise.all([tool.call('read',{path:'0'}),tool.discover(),tool.call('read',{path:'1'})])";
    let (runner, started, _updates, _probe) = start_agent_eval(code, &root);
    assert_eq!(
        started.recv_timeout(Duration::from_secs(10)).unwrap().0,
        "0"
    );
    assert!(
        started.recv_timeout(Duration::from_millis(30)).is_err(),
        "metadata barrier prevents the later read from overtaking the first"
    );
    runner.release("0");
    assert_eq!(
        started.recv_timeout(Duration::from_secs(10)).unwrap().0,
        "1"
    );
    runner.release("1");
    let (result, _session) = runner.join().expect("Agent worker thread");
    result.expect("metadata barrier sequence completes");
    finish_case(&harness, case);
}

#[test]
#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "Literal braces belong to guest JS source code, not Rust formatting."
)]
fn dropping_agent_runner_drops_pinned_eval_future_with_peer_gates_held() {
    let case = "dropping_agent_runner_drops_pinned_eval_future_with_peer_gates_held";
    let harness = TestHarness::new(case);
    let root = harness.temp_path(".");
    let (runner, started, _updates, probe) = start_agent_eval(
        "await Promise.all(Array.from({length:4},(_,i)=>tool.call('read',{path:String(i)})))",
        &root,
    );
    for expected in 0..4 {
        assert_eq!(
            started.recv_timeout(Duration::from_secs(10)).unwrap().0,
            expected.to_string()
        );
    }
    drop(runner);
    assert_eq!(
        probe.active.load(Ordering::SeqCst),
        0,
        "dropping the pinned Agent future synchronously drops held native reads"
    );
    assert!(
        started.try_recv().is_err(),
        "drop does not admit a fifth read"
    );
    finish_case(&harness, case);
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "Keep the one-poll callback switch and its causal witnesses together."
)]
fn agent_eval_callback_session_switch_revokes_later_read_admission() {
    struct StartThenSwitchRead {
        inner: GatedReadTool,
    }

    #[async_trait]
    impl Tool for StartThenSwitchRead {
        fn name(&self) -> &str {
            self.inner.name()
        }
        fn label(&self) -> &str {
            self.inner.label()
        }
        fn description(&self) -> &str {
            self.inner.description()
        }
        fn parameters(&self) -> serde_json::Value {
            self.inner.parameters()
        }
        fn effects(&self) -> ToolEffects {
            self.inner.effects()
        }
        fn effects_for_input(&self, input: &serde_json::Value) -> ToolEffects {
            self.inner.effects_for_input(input)
        }

        async fn execute(
            &self,
            tool_call_id: &str,
            input: serde_json::Value,
            on_update: Option<Box<dyn Fn(ToolUpdate) + Send + Sync>>,
        ) -> Result<ToolOutput> {
            if input.get("path").and_then(serde_json::Value::as_str) != Some("0") {
                return self.inner.execute(tool_call_id, input, on_update).await;
            }
            let update = on_update.ok_or_else(|| {
                Error::tool("read", "fixture requires the real Agent update callback")
            })?;
            let mut held = self.inner.execute(tool_call_id, input, None);
            // One poll enters the real native tool, publishes its start witness,
            // installs ActiveReadGuard, then parks on its unreleased read gate.
            assert!(
                futures::poll!(held.as_mut()).is_pending(),
                "the first native read must be held before session replacement"
            );
            assert_eq!(self.inner.0.active.load(Ordering::SeqCst), 1);
            assert_eq!(self.inner.0.maximum_active.load(Ordering::SeqCst), 1);
            update(ToolUpdate {
                content: vec![ContentBlock::Text(TextContent::new("SWITCH_SESSION_NOW"))],
                details: None,
            });
            // The supplied Agent callback has now rebound the resolver, while
            // this same native future/guard is still held by its original gate.
            held.await
        }
    }

    let case = "agent_eval_callback_session_switch_revokes_later_read_admission";
    let harness = TestHarness::new(case);
    let root = harness.temp_path(".");
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let mut releases = HashMap::new();
    let mut waits = HashMap::new();
    for index in 0..2 {
        let path = index.to_string();
        let (release, wait) = futures::channel::oneshot::channel();
        releases.insert(path.clone(), release); // ubs:ignore[rust.collections.clone-in-loop] -- The fixed two-key callback fixture needs distinct owned keys in release and wait maps.
        waits.insert(path, wait);
    }
    let read = Arc::new(ReadProbe {
        gates: Mutex::new(waits),
        started: started_tx,
        active: AtomicUsize::new(0),
        maximum_active: AtomicUsize::new(0),
    });
    let releases = Arc::new(Mutex::new(releases));
    let code = "const first=tool.call('read',{path:'0'}); const barrier=tool.call('write',{path:'session-switch.txt',content:'must not write'}); setTimeout(()=>tool.call('read',{path:'1'}).catch(()=>{}),0); await Promise.all([first,barrier])";
    let provider: Arc<dyn Provider> = Arc::new(EvalProgramProvider {
        code: code.into(),
        followup_code: None,
        calls: AtomicUsize::new(0),
    });
    let tools = ToolRegistry::from_tools(vec![
        Box::new(pi::eval::EvalTool::new(&root)),
        Box::new(StartThenSwitchRead {
            inner: GatedReadTool(Arc::clone(&read)),
        }),
        Box::new(pi::tools::WriteTool::new(&root)),
    ]);
    let scope = tools.job_session_scope();
    let agent = Agent::new(provider, tools, AgentConfig::default());
    let queued_write_path = root.join("session-switch.txt");
    let session = Arc::new(asupersync::sync::Mutex::new(Session::create_with_dir(
        Some(root),
    )));
    let session_for_task = Arc::clone(&session);
    let (switch_tx, switch_rx) = std::sync::mpsc::channel();
    let task = std::thread::spawn(move || {
        let mut agent_session = AgentSession::new(
            agent,
            Arc::clone(&session_for_task),
            false,
            ResolvedCompactionSettings::default(),
        );
        let result = block_on_local(agent_session.run_text(
            "run eval session switch fixture".into(),
            move |event| {
                if let pi::agent::AgentEvent::ToolExecutionUpdate { partial_result, .. } = event {
                    let text = partial_result
                        .content
                        .iter()
                        .filter_map(|block| match block {
                            ContentBlock::Text(text) => Some(text.text.as_str()),
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                        .join("\n");
                    if text.contains("SWITCH_SESSION_NOW") {
                        let replacement: pi::jobs::JobSessionIdResolver =
                            Arc::new(|| Box::pin(async { Some("replacement-session".to_owned()) }));
                        scope.bind(replacement);
                        let _ = switch_tx.send(());
                    }
                }
            },
        ));
        (result, session_for_task)
    });
    let runner = AgentEvalRun {
        join: Some(task),
        gates: Arc::clone(&releases),
        cancel: None,
    };
    assert_eq!(
        started_rx.recv_timeout(Duration::from_secs(10)).unwrap().0,
        "0"
    );
    switch_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("output callback changes the live shared session resolver");
    runner.release_if_pending("0");
    runner.release_if_pending("1");
    let (_result, session) = runner.join().expect("Agent worker thread");
    let (text, _) = eval_result_details(&session);
    assert!(
        text.contains("EVAL_SESSION_CHANGED") || text.contains("EVAL_SESSION_UNAVAILABLE"),
        "the original cell reports its stale session owner: {text}"
    );
    assert!(
        started_rx.try_recv().is_err(),
        "no later read reaches Tool::execute after session replacement"
    );
    assert!(
        !queued_write_path.exists(),
        "callback-driven session replacement blocks the queued internal barrier effect"
    );
    assert_eq!(read.active.load(Ordering::SeqCst), 0);
    finish_case(&harness, case);
}

#[test]
fn pending_read_classification_does_not_block_mixed_sync_refusal_or_later_barrier() {
    let case = "pending_read_classification_does_not_block_mixed_sync_refusal_or_later_barrier";
    let harness = TestHarness::new(case);
    let root = harness.temp_path(".");
    let (admission_tx, admission_rx) = futures::channel::oneshot::channel();
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let host = Arc::new(PendingAdmissionHost {
        gate: Mutex::new(Some(admission_rx)),
        started: started_tx,
        executions: AtomicUsize::new(0),
    });
    let (update_tx, update_rx) = std::sync::mpsc::channel();
    let code = "const read=tool.call('read',{path:'pending'}); let refusal=''; setTimeout(()=>{try{tool.read('timer')}catch(error){refusal=error.message; console.log('PENDING_REFUSAL_OBSERVED')}},0); const value=await read; [value,refusal]";
    let tool = pi::eval::EvalTool::new(&root);
    let host_for_task = Arc::clone(&host);
    let task = std::thread::spawn(move || {
        let callback = Box::new(move |update: ToolUpdate| {
            let text = update
                .content
                .iter()
                .filter_map(|block| match block {
                    ContentBlock::Text(text) => Some(text.text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n");
            if text.contains("PENDING_REFUSAL_OBSERVED") {
                let _ = update_tx.send(());
            }
        });
        block_on_local(tool.execute_with_host(
            "pending-admission",
            json!({"kernel":"js", "code":code}),
            Some(callback),
            &no_secrets,
            host_for_task.as_ref(),
        ))
    });
    started_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("native classification is waiting on the fixture gate");
    update_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("timer sync refusal returns while classification is pending");
    assert_eq!(
        host.executions.load(Ordering::SeqCst),
        0,
        "no barrier tool execution before classification settles"
    );
    admission_tx.send(()).expect("release classification");
    let result = task
        .join()
        .expect("eval scheduler thread")
        .expect("None admission returns to the ordered barrier");
    assert_eq!(host.executions.load(Ordering::SeqCst), 1);
    assert!(result.content.iter().any(|block| matches!(block,
        ContentBlock::Text(text) if text.text.contains("EVAL_BRIDGE_MIXED_MODE")
    )));
    let calls = &result.details.as_ref().unwrap()["toolCalls"]["calls"];
    assert_eq!(calls.as_array().unwrap().len(), 2);
    assert_eq!(calls[0]["status"], "completed");
    assert_eq!(calls[1]["status"], "failed");
    finish_case(&harness, case);
}

fn finish_case(harness: &TestHarness, case: &str) {
    harness
        .log()
        .info("verify", format!("case '{case}' assertions passed"));
    let path = harness.temp_path(format!("{case}.jsonl"));
    harness
        .write_jsonl_logs(&path)
        .expect("write JSONL test logs");
    let payload = std::fs::read_to_string(&path).expect("read JSONL test logs");
    let errors = validate_jsonl_v2_only(&payload);
    assert!(errors.is_empty(), "JSONL v2 validation errors: {errors:?}");
}

fn block_on_local<F: std::future::Future>(future: F) -> F::Output {
    let runtime = asupersync::runtime::RuntimeBuilder::current_thread()
        .blocking_threads(1, 8)
        .build()
        .expect("failed to build test runtime");
    runtime.block_on(future)
}

fn first_text(output: &ToolOutput) -> &str {
    output
        .content
        .iter()
        .find_map(|block| match block {
            pi::model::ContentBlock::Text(text) => Some(text.text.as_str()),
            _ => None,
        })
        .unwrap_or("")
}

fn python_available() -> bool {
    std::process::Command::new("python3")
        .arg("--version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

#[test]
fn js_and_python_kernels_acceptance_cycle() {
    let case = "js_and_python_kernels_acceptance_cycle";
    let harness = TestHarness::new(case);
    let root = harness.temp_path(".");
    let tool = pi::eval::EvalTool::new(&root);

    // JS: const + mutate + top-level await across cells.
    let out = block_on_local(tool.execute(
        "c1",
        json!({"kernel": "js", "code": "const base = 40; let acc = base;"}),
        None,
    ))
    .expect("js cell 1");
    assert!(!out.is_error, "js cell 1: {}", first_text(&out));
    let out =
        block_on_local(tool.execute("c2", json!({"kernel": "js", "code": "acc += 2; acc"}), None))
            .expect("js cell 2");
    assert!(
        first_text(&out).contains("42"),
        "js cell 2: {}",
        first_text(&out)
    );
    let out = block_on_local(tool.execute(
        "c3",
        json!({"kernel": "js", "code": "await Promise.resolve(base + acc)"}),
        None,
    ))
    .expect("js await cell");
    let text = first_text(&out);
    harness
        .log()
        .info("verify", format!("js await cell: {text}"));
    assert!(text.contains("82"), "top-level await must settle: {text}");

    // Python: persist + tool.read bridge.
    if !python_available() {
        harness.log().info(
            "skip",
            "python3 unavailable; python cells skipped".to_string(),
        );
        finish_case(&harness, case);
        return;
    }
    std::fs::write(root.join("data.txt"), "bridge-payload-77\n").expect("fixture");
    let out = block_on_local(tool.execute(
        "c4",
        json!({"kernel": "python", "code": "marker = 'kept'\nmarker"}),
        None,
    ))
    .expect("py cell 1");
    assert!(!out.is_error, "py cell 1: {}", first_text(&out));
    let out = block_on_local(
        tool.execute(
            "c5",
            json!({"kernel": "python", "code": "content = tool.read('data.txt')\n(marker, 'bridge-payload-77' in content)"}),
            None,
        ),
    )
    .expect("py bridge cell");
    let text = first_text(&out);
    harness
        .log()
        .info("verify", format!("py bridge cell: {text}"));
    assert!(
        text.contains("kept") && text.contains("True"),
        "persistence + bridge read: {text}"
    );
    finish_case(&harness, case);
}

#[test]
fn kernel_crash_and_bridge_denial() {
    let case = "kernel_crash_and_bridge_denial";
    let harness = TestHarness::new(case);
    if !python_available() {
        return;
    }
    let root = harness.temp_path(".");
    let tool = pi::eval::EvalTool::new(&root);

    let out =
        block_on_local(tool.execute("c1", json!({"kernel": "python", "code": "y = 7"}), None))
            .expect("seed");
    assert!(!out.is_error);
    let err = block_on_local(tool.execute(
        "c2",
        json!({"kernel": "python", "code": "import os\nos._exit(3)"}),
        None,
    ))
    .expect_err("crash must surface");
    harness.log().info("verify", format!("crash error: {err}"));
    assert!(err.to_string().contains("EVAL_KERNEL_CRASH"), "{err}");

    let out = block_on_local(tool.execute(
        "c3",
        json!({"kernel": "python", "code": "'y' in dir()"}),
        None,
    ))
    .expect("restarted");
    let text = first_text(&out);
    harness
        .log()
        .info("verify", format!("post-crash state: {text}"));
    assert!(
        text.contains("False"),
        "state must be lost after crash: {text}"
    );

    let out = block_on_local(tool.execute(
        "c4",
        json!({"kernel": "python", "code": "tool.read('/etc/passwd')"}),
        None,
    ))
    .expect("outside read");
    let text = first_text(&out);
    harness
        .log()
        .info("verify", format!("outside read result: {text}"));
    assert!(
        out.is_error || text.contains("denied") || text.contains("outside"),
        "workspace-outside read must be denied: {text}"
    );
    finish_case(&harness, case);
}

#[test]
fn registry_exposes_eval_by_default() {
    let case = "registry_exposes_eval_by_default";
    let harness = TestHarness::new(case);
    let root = harness.temp_path(".");
    let registry = pi::tools::ToolRegistry::new(&["eval"], &root, None::<&pi::config::Config>);
    let names: Vec<&str> = registry.tools().iter().map(|tool| tool.name()).collect();
    harness
        .log()
        .info("verify", format!("registry tools: {names:?}"));
    assert!(names.contains(&"eval"), "eval must register: {names:?}");
    finish_case(&harness, case);
}

fn python_cell(harness: &TestHarness, tool: &pi::eval::EvalTool, code: &str) -> ToolOutput {
    harness.log().info("cell_input", code.to_string());
    let output = block_on_local(tool.execute(
        "async-cell",
        json!({"kernel": "python", "code": code}),
        None,
    ))
    .expect("Python cell protocol");
    harness
        .log()
        .info("cell_output", first_text(&output).to_string());
    output
}

#[test]
fn python_async_state_loop_context_and_tasks_survive_cells() {
    let case = "python_async_state_loop_context_and_tasks_survive_cells";
    let harness = TestHarness::new(case);
    if !python_available() {
        return;
    }
    let tool = pi::eval::EvalTool::new(&harness.temp_path("."));
    let out = python_cell(
        &harness,
        &tool,
        "import asyncio, contextvars\nloop = asyncio.get_running_loop()\nkey = contextvars.ContextVar('key')\nkey.set(40)\nevent = asyncio.Event()\nasync def later():\n    await event.wait()\n    return 2\ntask = asyncio.create_task(later())\nNone",
    );
    assert!(!out.is_error, "{}", first_text(&out));
    let out = python_cell(
        &harness,
        &tool,
        "event.set()\nvalue = key.get() + await task\n(value, asyncio.get_running_loop() is loop)",
    );
    assert!(!out.is_error, "{}", first_text(&out));
    assert_eq!(first_text(&out).trim(), "(42, True)");
    let out = python_cell(&harness, &tool, "await asyncio.sleep(0, result=value)");
    assert!(!out.is_error, "{}", first_text(&out));
    assert_eq!(first_text(&out).trim(), "42");
    finish_case(&harness, case);
}

#[test]
fn python_async_compile_and_exception_recovery() {
    let case = "python_async_compile_and_exception_recovery";
    let harness = TestHarness::new(case);
    if !python_available() {
        return;
    }
    let tool = pi::eval::EvalTool::new(&harness.temp_path("."));
    let out = python_cell(&harness, &tool, "sentinel = 7\nimport asyncio");
    assert!(!out.is_error, "{}", first_text(&out));
    let out = python_cell(&harness, &tool, "sentinel = 9\nyield 1");
    assert!(out.is_error);
    assert!(first_text(&out).contains("SyntaxError"));
    for code in ["raise SystemExit(3)", "raise asyncio.CancelledError()"] {
        let out = python_cell(&harness, &tool, code);
        assert!(out.is_error, "{}", first_text(&out));
        let out = python_cell(&harness, &tool, "await asyncio.sleep(0, result=sentinel)");
        assert!(!out.is_error, "{}", first_text(&out));
        assert_eq!(first_text(&out).trim(), "7");
    }
    finish_case(&harness, case);
}

#[test]
fn python_async_bridge_preserves_host_whitelist() {
    let case = "python_async_bridge_preserves_host_whitelist";
    let harness = TestHarness::new(case);
    if !python_available() {
        return;
    }
    let root = harness.temp_path(".");
    std::fs::write(root.join("data.txt"), "async-bridge-verified\n").expect("fixture");
    let tool = pi::eval::EvalTool::new(&root);
    let out = python_cell(
        &harness,
        &tool,
        "import asyncio\nresults = await asyncio.gather(tool.call('read', {'path': 'data.txt'}), tool.call('read', {'path': 'data.txt'}))\nlen(results) == 2 and all('async-bridge-verified' in text for text in results)",
    );
    assert!(!out.is_error, "{}", first_text(&out));
    assert!(first_text(&out).trim().ends_with("True"));
    let out = python_cell(
        &harness,
        &tool,
        "await tool.call('write', {'path': 'must-not-exist', 'content': 'forbidden'})",
    );
    assert!(out.is_error);
    assert!(first_text(&out).contains("EVAL_BRIDGE_DENIED"));
    assert!(!root.join("must-not-exist").exists());
    let out = python_cell(
        &harness,
        &tool,
        "'async-bridge-verified' in tool.read('data.txt')",
    );
    assert!(!out.is_error, "{}", first_text(&out));
    assert_eq!(first_text(&out).trim(), "True");
    finish_case(&harness, case);
}

#[test]
fn python_async_timeout_discards_state_and_restarts() {
    let case = "python_async_timeout_discards_state_and_restarts";
    let harness = TestHarness::new(case);
    if !python_available() {
        return;
    }
    let tool = pi::eval::EvalTool::new(&harness.temp_path("."));
    let error = block_on_local(tool.execute(
        "timeout-cell",
        json!({"kernel": "python", "timeout_secs": 1, "code": "import asyncio\nmarker = 99\nawait asyncio.sleep(60)"}),
        None,
    ))
    .expect_err("host must terminate the async cell");
    harness.log().info("timeout", error.to_string());
    assert!(error.to_string().contains("EVAL_TIMEOUT"));
    let out = python_cell(
        &harness,
        &tool,
        "import asyncio\n(await asyncio.sleep(0, result=42), 'marker' in globals())",
    );
    assert!(!out.is_error, "{}", first_text(&out));
    assert!(first_text(&out).contains("(42, False)"));
    finish_case(&harness, case);
}

#[test]
fn python_async_statements_capture_stdout_and_stderr() {
    let case = "python_async_statements_capture_stdout_and_stderr";
    let harness = TestHarness::new(case);
    if !python_available() {
        return;
    }
    let tool = pi::eval::EvalTool::new(&harness.temp_path("."));
    let out = python_cell(
        &harness,
        &tool,
        "import sys\nfrom contextlib import asynccontextmanager\n@asynccontextmanager\nasync def scope():\n    yield 40\nasync def values():\n    for x in range(2):\n        yield x\nasync with scope() as total:\n    print('async-stdout')\nasync for x in values():\n    total += x\nprint('async-stderr', file=sys.stderr)\ntotal",
    );
    assert!(!out.is_error, "{}", first_text(&out));
    assert!(first_text(&out).contains("async-stdout\nasync-stderr\n41"));
    finish_case(&harness, case);
}

#[test]
fn python_coroutine_value_is_not_implicitly_awaited() {
    let case = "python_coroutine_value_is_not_implicitly_awaited";
    let harness = TestHarness::new(case);
    if !python_available() {
        return;
    }
    let tool = pi::eval::EvalTool::new(&harness.temp_path("."));
    let out = python_cell(
        &harness,
        &tool,
        "async def later():\n    raise ValueError('must not run')\ncoro = later()\ncoro",
    );
    assert!(!out.is_error, "{}", first_text(&out));
    assert!(first_text(&out).contains("coroutine object"));
    let out = python_cell(&harness, &tool, "coro.close()");
    assert!(!out.is_error, "{}", first_text(&out));
    finish_case(&harness, case);
}

#[test]
fn python_load_async_script_imports_and_reloads() {
    let case = "python_load_async_script_imports_and_reloads";
    let harness = TestHarness::new(case);
    if !python_available() {
        return;
    }
    let root = harness.temp_path(".");
    std::fs::create_dir_all(root.join("scripts")).expect("script directory");
    std::fs::write(root.join("scripts/sibling.py"), "BASE = 40\n").expect("sibling module");
    let script = root.join("scripts/setup file.py");
    std::fs::write(&script, "import asyncio\nfrom pathlib import Path\nfrom sibling import BASE\nload_count = globals().get('load_count', 0) + 1\nanswer = await asyncio.sleep(0, result=BASE + 2)\nasync def later():\n    import sibling\n    return sibling.BASE\n(answer, Path(__file__).name, load_count)\n").expect("async script");
    let tool = pi::eval::EvalTool::new(&root);
    let out = python_cell(&harness, &tool, "%load \"scripts/setup file.py\"");
    assert!(!out.is_error, "{}", first_text(&out));
    assert!(first_text(&out).contains("(42, 'setup file.py', 1)"));
    let out = python_cell(&harness, &tool, "await later()");
    assert!(!out.is_error, "{}", first_text(&out));
    assert_eq!(first_text(&out).trim(), "40");
    std::fs::write(&script, "load_count += 1\nanswer = 43\n").expect("edit script");
    let out = python_cell(&harness, &tool, "(load_count, answer)");
    assert_eq!(first_text(&out).trim(), "(1, 42)");
    let out = python_cell(&harness, &tool, "%load \"scripts/setup file.py\"");
    assert!(!out.is_error, "{}", first_text(&out));
    let out = python_cell(&harness, &tool, "(load_count, answer)");
    assert_eq!(first_text(&out).trim(), "(2, 43)");
    finish_case(&harness, case);
}

#[test]
fn python_load_compile_failure_retains_state_and_runtime_errors_name_script() {
    let case = "python_load_compile_failure_retains_state_and_runtime_errors_name_script";
    let harness = TestHarness::new(case);
    if !python_available() {
        return;
    }
    let root = harness.temp_path(".");
    std::fs::write(root.join("bad.py"), "sentinel = 9\nyield 1\n").expect("bad script");
    std::fs::write(
        root.join("failed.py"),
        "sentinel = 8\nraise ValueError('loaded-failure')\n",
    )
    .expect("failing script");
    let tool = pi::eval::EvalTool::new(&root);
    let out = python_cell(
        &harness,
        &tool,
        "import sys\nsentinel = 7\n__file__ = 'previous.py'\nold_path = list(sys.path)",
    );
    assert!(!out.is_error, "{}", first_text(&out));
    let out = python_cell(&harness, &tool, "%load bad.py");
    assert!(out.is_error);
    assert!(first_text(&out).contains("bad.py"));
    assert!(first_text(&out).contains("SyntaxError"));
    let out = python_cell(
        &harness,
        &tool,
        "(sentinel, __file__, old_path == sys.path)",
    );
    assert_eq!(first_text(&out).trim(), "(7, 'previous.py', True)");
    let out = python_cell(&harness, &tool, "%load failed.py");
    assert!(out.is_error);
    assert!(first_text(&out).contains("failed.py"));
    assert!(first_text(&out).contains("line 2"));
    assert!(first_text(&out).contains("loaded-failure"));
    let out = python_cell(&harness, &tool, "sentinel");
    assert_eq!(first_text(&out).trim(), "8");
    finish_case(&harness, case);
}

#[test]
fn python_load_rejects_bad_commands_urls_and_nonfiles() {
    let case = "python_load_rejects_bad_commands_urls_and_nonfiles";
    let harness = TestHarness::new(case);
    if !python_available() {
        return;
    }
    let root = harness.temp_path(".");
    std::fs::write(root.join("setup.py"), "sentinel = 99\n").expect("script");
    let tool = pi::eval::EvalTool::new(&root);
    let out = python_cell(&harness, &tool, "sentinel = 7");
    assert!(!out.is_error, "{}", first_text(&out));
    for (command, expected) in [
        ("%load", "EVAL_LOAD_USAGE"),
        ("%load setup.py extra", "EVAL_LOAD_USAGE"),
        ("%load \"unterminated", "EVAL_LOAD_USAGE"),
        ("%load setup.py\nsentinel = 8", "EVAL_LOAD_USAGE"),
        (
            "%pip install --managed --pi-test-invalid-option example",
            "EVAL_PIP_OPTION",
        ),
        ("%load https://example.invalid/code.py", "EVAL_LOAD_PATH"),
        ("%load artifact://example", "EVAL_LOAD_PATH"),
        ("%load local://example", "EVAL_LOAD_PATH"),
        ("%load .", "regular file"),
        ("%load missing.py", "FileNotFoundError"),
    ] {
        let out = python_cell(&harness, &tool, command);
        assert!(out.is_error, "{}", first_text(&out));
        assert!(first_text(&out).contains(expected), "{}", first_text(&out));
    }
    let out = python_cell(&harness, &tool, "sentinel");
    assert_eq!(first_text(&out).trim(), "7");
    finish_case(&harness, case);
}

#[test]
fn python_load_limits_and_source_encodings() {
    let case = "python_load_limits_and_source_encodings";
    let harness = TestHarness::new(case);
    if !python_available() {
        return;
    }
    let root = harness.temp_path(".");
    let script = root.join("large.py");
    std::fs::write(&script, vec![b'#'; 2 * 1024 * 1024]).expect("boundary script");
    let tool = pi::eval::EvalTool::new(&root);
    let out = python_cell(&harness, &tool, "%load large.py");
    assert!(!out.is_error, "{}", first_text(&out));
    std::fs::write(&script, vec![b'#'; 2 * 1024 * 1024 + 1]).expect("oversized script");
    let out = python_cell(&harness, &tool, "%load large.py");
    assert!(out.is_error);
    assert!(first_text(&out).contains("EVAL_LOAD_LIMIT"));
    std::fs::write(
        root.join("latin.py"),
        b"# coding: latin-1\nanswer = 'caf\xe9'\nanswer\n",
    )
    .expect("encoded script");
    let out = python_cell(&harness, &tool, "%load latin.py");
    assert!(!out.is_error, "{}", first_text(&out));
    assert_eq!(first_text(&out).trim(), "'café'");
    std::fs::write(root.join("bom.py"), b"\xef\xbb\xbfanswer = 43\nanswer\n").expect("BOM script");
    let out = python_cell(&harness, &tool, "%load bom.py");
    assert!(!out.is_error, "{}", first_text(&out));
    assert_eq!(first_text(&out).trim(), "43");
    finish_case(&harness, case);
}

#[test]
fn python_load_paths_remain_workspace_anchored() {
    let case = "python_load_paths_remain_workspace_anchored";
    let harness = TestHarness::new(case);
    if !python_available() {
        return;
    }
    let root = harness.temp_path("workspace");
    std::fs::create_dir_all(root.join("other")).expect("workspace");
    std::fs::write(root.join("setup.py"), "answer = 42\nanswer\n").expect("workspace script");
    std::fs::write(root.join("other/setup.py"), "answer = 99\nanswer\n").expect("other script");
    let outside = harness.temp_path("outside.py");
    std::fs::write(&outside, "outside_marker = 99\n").expect("outside script");
    let tool = pi::eval::EvalTool::new(&root);
    let out = python_cell(&harness, &tool, "import os\nos.chdir('other')");
    assert!(!out.is_error, "{}", first_text(&out));
    let out = python_cell(&harness, &tool, "%load setup.py");
    assert!(!out.is_error, "{}", first_text(&out));
    assert_eq!(first_text(&out).trim(), "42");
    let out = python_cell(&harness, &tool, "%load ../outside.py");
    assert!(out.is_error);
    assert!(first_text(&out).contains("outside the kernel workspace"));
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&outside, root.join("link.py")).expect("outside symlink");
        let out = python_cell(&harness, &tool, "%load link.py");
        assert!(out.is_error);
        assert!(first_text(&out).contains("outside the kernel workspace"));
    }
    let out = python_cell(&harness, &tool, "'outside_marker' in globals()");
    assert_eq!(first_text(&out).trim(), "False");
    finish_case(&harness, case);
}
