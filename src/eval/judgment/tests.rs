//! Native eval/kernel integrations with a controlled provider, not live-model acceptance.
use super::*;
use crate::eval::EvalTool;
use crate::model::{
    AssistantMessage, ContentBlock, Message, StopReason, StreamEvent, TextContent, UserContent,
};
use crate::provider::{Context, Provider};
use crate::tools::{Tool, ToolInvocationHost, ToolOutput};
use futures::Stream;
use std::collections::VecDeque;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context as TaskContext, Poll};
use std::time::{Duration, Instant};

const ANSWER: &str = r#"{"q":0.8}"#;

struct ReservationHost;

#[async_trait::async_trait]
impl ToolInvocationHost for ReservationHost {
    async fn call_tool(
        &self,
        _call: crate::model::ToolCall,
        _expected_session: &str,
    ) -> Result<ToolOutput> {
        Err(crate::error::Error::tool(
            "eval",
            "reservation-only fixture",
        ))
    }
}

enum Reply {
    Answer(&'static str),
    Pending,
}

struct RecordedProvider {
    replies: Mutex<VecDeque<Reply>>,
    prompts: Mutex<Vec<String>>,
    dropped: Arc<AtomicBool>,
}

impl RecordedProvider {
    fn new(replies: impl IntoIterator<Item = Reply>) -> Arc<Self> {
        Arc::new(Self {
            replies: Mutex::new(replies.into_iter().collect()),
            prompts: Mutex::new(Vec::new()),
            dropped: Arc::new(AtomicBool::new(false)),
        })
    }

    fn judge(self: &Arc<Self>) -> Judge {
        Judge::new(
            self.clone(),
            StreamOptions {
                api_key: Some("host-only-credential".into()),
                headers: [("X-Host-Binding".into(), "retained-header".into())]
                    .into_iter()
                    .collect(),
                max_tokens: Some(99),
                ..StreamOptions::default()
            },
        )
    }
}

struct PendingReply(Arc<AtomicBool>);

impl Stream for PendingReply {
    type Item = Result<StreamEvent>;
    fn poll_next(self: Pin<&mut Self>, _cx: &mut TaskContext<'_>) -> Poll<Option<Self::Item>> {
        Poll::Pending
    }
}

impl Drop for PendingReply {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

#[async_trait::async_trait]
impl Provider for RecordedProvider {
    fn name(&self) -> &str {
        "fixture"
    }
    fn api(&self) -> &str {
        "fixture-stream"
    }
    fn model_id(&self) -> &str {
        "eval-judge"
    }

    async fn stream(
        &self,
        context: &Context<'_>,
        options: &StreamOptions,
    ) -> Result<Pin<Box<dyn Stream<Item = Result<StreamEvent>> + Send>>> {
        assert!(context.tools.is_empty(), "judgments must not execute tools");
        assert_eq!(context.messages.len(), 1, "no conversation replay");
        assert_eq!(options.api_key.as_deref(), Some("host-only-credential"));
        assert_eq!(
            options.headers.get("X-Host-Binding").map(String::as_str),
            Some("retained-header")
        );
        assert_eq!(options.max_tokens, Some(99));
        let Message::User(message) = &context.messages[0] else {
            panic!("state message");
        };
        let UserContent::Text(text) = &message.content else {
            panic!("text state");
        };
        self.prompts.lock().unwrap().push(text.clone());
        let reply = self
            .replies
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(Reply::Answer(ANSWER));
        match reply {
            Reply::Pending => Ok(Box::pin(PendingReply(Arc::clone(&self.dropped)))),
            Reply::Answer(answer) => {
                let mut message = AssistantMessage {
                    content: vec![ContentBlock::Text(TextContent::new(answer))],
                    stop_reason: StopReason::Stop,
                    ..Default::default()
                };
                message.usage.input = 11;
                message.usage.output = 2;
                Ok(Box::pin(futures::stream::iter([Ok(StreamEvent::Done {
                    reason: StopReason::Stop,
                    message,
                })])))
            }
        }
    }
}

fn request() -> Value {
    json!({"state":{"change":"adds a regression test"},"questions":{
        "q":{"type":"bool","instructions":"Does the change add tests?"}
    }})
}

fn code(kernel: &str) -> String {
    let request = request().to_string();
    if kernel == "js" {
        format!("JSON.parse(await tool.call('__pi_judge', {request})).answers.q.bool")
    } else {
        let request = serde_json::to_string(&request).unwrap();
        format!(
            "import json\nreply = json.loads(await tool.call('__pi_judge', json.loads({request})))\nreply['answers']['q']['bool']"
        )
    }
}

fn text(output: &ToolOutput) -> String {
    output
        .content
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text(text) => Some(text.text.as_str()),
            _ => None,
        })
        .collect()
}

fn runtime() -> asupersync::runtime::Runtime {
    asupersync::runtime::RuntimeBuilder::current_thread()
        .blocking_threads(1, 8)
        .build()
        .unwrap()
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
fn model_selection_is_explicit_bounded_and_rejects_guest_credentials() {
    assert!(Selection::parse(&json!({"provider":"fixture","model":"family/model"})).is_ok());
    for selection in [
        Value::Null,
        json!("fixture/model"),
        json!({}),
        json!({"provider":"fixture","model":""}),
        json!({"provider":"fixture","model":"x","api_key":"CANARY"}),
        json!({"provider":"fixture","model":"x","base_url":"http://other"}),
        json!({"provider":" fixture","model":"x"}),
        json!({"provider":"fixture","model":"x\n"}),
        json!({"provider":"fixture","model":"界".repeat(86)}),
    ] {
        let error = Selection::parse(&selection).unwrap_err().to_string();
        assert!(error.contains("EVAL_INPUT"));
        assert!(!error.contains("CANARY"));
    }
}

#[test]
fn invalid_or_conflicting_selection_never_waits_or_resets_a_kernel() {
    let dir = tempfile::tempdir().unwrap();
    let provider = RecordedProvider::new([]);
    let tool = EvalTool::new(dir.path()).with_judge(provider.judge());
    runtime().block_on(async {
        tool.execute(
            "seed",
            json!({"kernel":"js","code":"globalThis.keep = 7"}),
            None,
        )
        .await
        .unwrap();
        let lease = tool.execution.lock().await;
        for selection in [Value::Null, json!({"provider":"fixture","model":"x"})] {
            let mut invalid = tool.execute(
                "invalid",
                json!({
                    "kernel":"js","code":"globalThis.keep = 99","reset":true,"judge_model":selection
                }),
                None,
            );
            assert!(matches!(
                futures::poll!(invalid.as_mut()),
                Poll::Ready(Err(_))
            ));
        }
        drop(lease);
        let kept = tool
            .execute("kept", json!({"kernel":"js","code":"keep"}), None)
            .await
            .unwrap();
        assert_eq!(text(&kept).trim(), "7");
        assert_eq!(kept.details.unwrap()["cell"], 2);
    });
    assert!(provider.prompts.lock().unwrap().is_empty());
}

#[test]
fn both_native_kernels_return_typed_results_and_host_owned_usage_receipts() {
    for kernel in ["js", "python"] {
        if kernel == "python" && !python_available() {
            continue;
        }
        let dir = tempfile::tempdir().unwrap();
        let provider = RecordedProvider::new([]);
        let tool = EvalTool::new(dir.path()).with_judge(provider.judge());
        runtime().block_on(async {
            let expected = if kernel == "js" {
                [(1, "(js kernel started)\n0.8"), (2, "0.8")]
            } else {
                [(1, "(kernel started)\n0.8"), (2, "0.8")]
            };
            for (cell, expected) in expected {
                let output = tool
                    .execute("judge", json!({"kernel":kernel,"code":code(kernel)}), None)
                    .await
                    .unwrap();
                assert!(!output.is_error, "{}", text(&output));
                assert_eq!(text(&output).trim_end(), expected);
                let details = output.details.unwrap();
                assert_eq!(details["cell"], cell);
                let attempts = details["judgments"]["attempts"].as_array().unwrap();
                assert_eq!(attempts.len(), 1, "new cell, new receipt scope");
                assert_eq!(attempts[0]["status"], "completed");
                assert_eq!(attempts[0]["provider"], "fixture");
                assert_eq!(attempts[0]["modelId"], "eval-judge");
                assert_eq!(attempts[0]["usage"]["input"], 11);
                assert_eq!(attempts[0]["usageKnown"], true);
                assert!(!details.to_string().contains("host-only-credential"));
            }
        });
        assert_eq!(provider.prompts.lock().unwrap().len(), 2);
    }
}

#[test]
fn unbound_judgments_and_nested_result_operations_do_not_expand_tool_authority() {
    let dir = tempfile::tempdir().unwrap();
    let unbound = EvalTool::new(dir.path());
    let output = runtime()
        .block_on(unbound.execute("unbound", json!({"kernel":"js","code":code("js")}), None))
        .unwrap();
    assert!(output.is_error);
    assert!(text(&output).contains("PI_JUDGE_UNBOUND"));
    assert!(output.details.unwrap().get("judgments").is_none());
    let provider = RecordedProvider::new([]);
    let tool = EvalTool::new(dir.path()).with_judge(provider.judge());
    let nested = format!("await tool.result('__pi_judge', {})", request());
    let output = runtime()
        .block_on(tool.execute("nested", json!({"kernel":"js","code":nested}), None))
        .unwrap();
    assert!(output.is_error);
    assert!(text(&output).contains("EVAL_BRIDGE_DENIED"));
    assert!(provider.prompts.lock().unwrap().is_empty());
    assert!(tool.effects_for_input(&json!({"code":"42"})).networks());
    assert!(!unbound.effects_for_input(&json!({"code":"42"})).networks());
}

#[test]
fn live_privacy_is_applied_to_dynamic_state_and_never_retained_between_cells() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("evidence.txt"), "SESSION-CANARY").unwrap();
    let provider = RecordedProvider::new([]);
    let tool = EvalTool::new(dir.path()).with_judge(provider.judge());
    let input = json!({"kernel":"js","code":
        "await tool.call('__pi_judge', {state:await tool.call('read',{path:'evidence.txt'}),questions:{q:{type:'bool',instructions:'Evaluate'}}}); 'discarded verdict'"
    });
    runtime().block_on(async {
        for replacement in ["redacted-one", "redacted-two"] {
            let protect = |parts: &[&str]| -> Result<Vec<String>> {
                Ok(parts
                    .iter()
                    .map(|part| part.replace("SESSION-CANARY", replacement))
                    .collect())
            };
            let output = tool
                .execute_with_auxiliary_privacy("private", input.clone(), None, &protect)
                .await
                .unwrap();
            assert!(!output.is_error, "{}", text(&output));
            assert_eq!(
                output.details.unwrap()["judgments"]["attempts"][0]["status"],
                "completed"
            );
        }
        let blocked = |_parts: &[&str]| -> Result<Vec<String>> {
            Err(Error::validation(
                "PI_SECRET_BLOCK: SESSION-CANARY must not escape",
            ))
        };
        let output = tool
            .execute_with_auxiliary_privacy("blocked", input, None, &blocked)
            .await
            .unwrap();
        assert!(output.is_error);
        assert!(!text(&output).contains("SESSION-CANARY"));
        assert_eq!(
            output.details.unwrap()["judgments"]["attempts"][0]["usageKnown"],
            false
        );
    });
    let prompts = provider.prompts.lock().unwrap();
    assert_eq!(prompts.len(), 2, "blocked before provider admission");
    assert!(prompts[0].contains("redacted-one"));
    assert!(prompts[1].contains("redacted-two"));
    assert!(
        prompts
            .iter()
            .all(|prompt| !prompt.contains("SESSION-CANARY"))
    );
}

#[test]
fn caught_failures_and_discarded_answers_still_have_bounded_per_cell_receipts() {
    let dir = tempfile::tempdir().unwrap();
    let provider = RecordedProvider::new([Reply::Answer("not a verdict")]);
    let tool = EvalTool::new(dir.path()).with_judge(provider.judge());
    runtime().block_on(async {
        let caught_code = format!("try {{ await tool.call('__pi_judge', {}); }} catch(e) {{}} 'caught'", request());
        let output = tool.execute("caught", json!({"kernel":"js","code":caught_code}), None).await.unwrap();
        assert!(!output.is_error);
        let details = output.details.unwrap();
        assert_eq!(details["judgments"]["attempts"][0]["status"], "failed");
        assert_eq!(details["judgments"]["attempts"][0]["usage"], Value::Null);
        let limited_code = format!("globalThis.denied = ''; for (let i=0;i<17;i++) {{ try {{await tool.call('__pi_judge', {});}} catch(e) {{denied=String(e);}} }} denied", request());
        let output = tool.execute("limit", json!({"kernel":"js","code":limited_code}), None).await.unwrap();
        assert!(!output.is_error);
        assert!(text(&output).contains("PI_JUDGE_LIMIT"));
        assert_eq!(output.details.unwrap()["judgments"]["attempts"].as_array().unwrap().len(), MAX_CALLS);
        let output = tool.execute("fresh-budget", json!({"kernel":"js","code":code("js")}), None).await.unwrap();
        assert!(!output.is_error);
        assert_eq!(output.details.unwrap()["judgments"]["attempts"].as_array().unwrap().len(), 1);
    });
    assert_eq!(provider.prompts.lock().unwrap().len(), 18);
}

#[test]
fn per_call_kernels_preserve_host_binding_but_not_guest_state_or_receipts() {
    let dir = tempfile::tempdir().unwrap();
    let provider = RecordedProvider::new([]);
    let tool = EvalTool::new(dir.path()).with_judge(provider.judge());
    runtime().block_on(async {
        tool.execute("seed", json!({"kernel":"js","code":"globalThis.keep = 7"}), None).await.unwrap();
        let private = tool.execute("private", json!({
            "kernel":"js","kernel_mode":"per_call","code":format!("globalThis.keep = 99; {}", code("js"))
        }), None).await.unwrap();
        assert!(!private.is_error);
        assert_eq!(private.details.unwrap()["judgments"]["attempts"][0]["status"], "completed");
        let kept = tool.execute("kept", json!({"kernel":"js","code":"keep"}), None).await.unwrap();
        assert_eq!(text(&kept).trim(), "7");
        assert!(kept.details.unwrap().get("judgments").is_none());
    });
}

#[test]
fn cell_deadline_drops_an_admitted_judgment_and_reports_unknown_usage() {
    let dir = tempfile::tempdir().unwrap();
    let provider = RecordedProvider::new([Reply::Pending]);
    let tool = EvalTool::new(dir.path()).with_judge(provider.judge());
    let started = Instant::now();
    let output = runtime()
        .block_on(tool.execute(
            "deadline",
            json!({
                "kernel":"js","code":code("js"),"timeout_secs":2
            }),
            None,
        ))
        .unwrap();
    assert!(output.is_error);
    assert!(text(&output).contains("EVAL_TIMEOUT"));
    assert!(started.elapsed() < Duration::from_secs(10));
    assert_eq!(
        provider.prompts.lock().unwrap().len(),
        1,
        "causal provider admission"
    );
    assert!(
        provider.dropped.load(Ordering::Acquire),
        "no detached judgment stream"
    );
    let details = output.details.unwrap();
    assert_eq!(details["stateReset"], true);
    assert_eq!(details["judgments"]["attempts"][0]["status"], "incomplete");
    assert_eq!(details["judgments"]["attempts"][0]["usageKnown"], false);
    assert!(tool.execution.try_lock().is_some());
    let fresh = runtime()
        .block_on(tool.execute("fresh", json!({"kernel":"js","code":"42"}), None))
        .unwrap();
    assert!(!fresh.is_error);
    assert_eq!(fresh.details.unwrap()["cell"], 1);
}

#[test]
fn native_host_reservation_rejects_malformed_input_before_counting_attempts() {
    let host = ReservationHost;
    let mut invocation = Invocation::new(None, &json!({}), None)
        .unwrap()
        .with_host(Some(&host));
    invocation.bind_host_session("reservation-owner");
    assert!(
        invocation
            .reserve_js_host_call("__pi_tool_result".into(), json!({}))
            .is_err()
    );
    assert!(invocation.native_receipt_snapshot().is_empty());

    for index in 0..MAX_TOOL_CALLS {
        // The name is deliberately unregistered: well-formed denied host
        // attempts still consume the bounded per-cell admission budget.
        let JsHostReservation::Native(reserved) = invocation
            .reserve_js_host_call("not_registered".into(), json!({"index": index}))
            .unwrap()
        else {
            panic!("well-formed mounted host call gets a receipt"); // ubs:ignore[rust.ownership.panic-macro] -- A well-formed mounted attempt must reserve a real native receipt even when the tool name is denied.
        };
        assert_eq!(reserved.receipt_index(), index);
    }
    assert_eq!(invocation.native_receipt_snapshot().len(), MAX_TOOL_CALLS);
    assert!(
        invocation
            .reserve_js_host_call("not_registered".into(), json!({"index": 64}))
            .is_err()
    );
    assert_eq!(invocation.native_receipt_snapshot().len(), MAX_TOOL_CALLS);
}

#[test]
fn bridge_projection_failure_preserves_the_actual_native_receipt_outcome() {
    let host = ReservationHost;
    let invocation = Invocation::new(None, &json!({}), None)
        .unwrap()
        .with_host(Some(&host));
    let JsHostReservation::Native(reserved) = invocation
        .reserve_js_host_call("read".into(), json!({"path":"fixture"}))
        .unwrap()
    else {
        panic!("mounted host call should reserve natively"); // ubs:ignore[rust.ownership.panic-macro] -- The mounted read fixture requires a native reservation before checking completion projection.
    };
    let mut completion = HostCallCompletion {
        index: reserved.receipt_index(),
        reply: Ok("native success".into()),
        tool_error: false,
    };
    completion.reject_result_budget();
    assert!(invocation.complete_host_call(completion).is_err());
    assert_eq!(
        invocation.native_receipt_snapshot()[0]["status"],
        "completed"
    );
    assert_eq!(invocation.native_receipt_snapshot()[0]["isError"], false);
}

#[test]
fn mixed_mode_refusal_is_a_failed_correlated_native_attempt() {
    let host = ReservationHost;
    let invocation = Invocation::new(None, &json!({}), None)
        .unwrap()
        .with_host(Some(&host));
    let JsHostReservation::Native(reserved) = invocation
        .reserve_js_host_call("read".into(), json!({"path":"fixture"}))
        .unwrap()
    else {
        panic!("mounted host call should reserve natively"); // ubs:ignore[rust.ownership.panic-macro] -- The mounted read fixture requires a native reservation before checking its mixed-mode refusal row.
    };
    let failure = HostCallCompletion::refusal(reserved.receipt_index(), "mixed mode".into());
    assert!(invocation.complete_host_call(failure).is_err());
    assert_eq!(invocation.native_receipt_snapshot()[0]["status"], "failed");
    assert_eq!(invocation.native_receipt_snapshot()[0]["isError"], true);
}

#[test]
fn mixed_mode_validation_rejects_malformed_wrappers_without_classifying_internal_calls() {
    assert!(validate_js_host_call("__pi_tool_result", &json!({}), true).is_err());
    assert_eq!(
        validate_js_host_call("__pi_tool_catalog", &json!({"action":"list"}), true),
        Ok(false)
    );
    assert_eq!(
        validate_js_host_call("read", &json!({"path":"fixture"}), true),
        Ok(true)
    );
}

#[test]
fn scheduler_flush_updates_real_native_receipt_without_losing_native_reply() {
    let host = ReservationHost;
    let invocation = Invocation::new(None, &json!({}), None)
        .unwrap()
        .with_host(Some(&host));
    let JsHostReservation::Native(reserved) = invocation
        .reserve_js_host_call("read".into(), json!({"path":"fixture"}))
        .unwrap()
    else {
        panic!("mounted read reserves natively"); // ubs:ignore[rust.ownership.panic-macro] -- This real mounted-read fixture must reserve a native row before checking flush and reply preservation.
    };
    let index = reserved.receipt_index();
    let completion = HostCallCompletion {
        index,
        reply: Ok("native success".into()),
        tool_error: false,
    };
    let (reply, receiver) = std::sync::mpsc::channel();
    let mut slots = std::collections::VecDeque::from([crate::eval::JsBridgeReplySlot {
        id: 1,
        reply,
        delivery_ack: None,
        input_bytes: 0,
        result_budgeted: true,
        pending_call: None,
        outcome: Some(crate::eval::JsBridgeOutcome::Native(completion)),
        native_read: true,
        native_settled: true,
        sent: false,
        delivery_done: false,
        delivery_discarded: false,
        retained_bytes: 0,
        error_reserve_bytes: 0,
        accounted: false,
        receipt_applied: false,
    }]);
    let mut result_bytes = 0;
    let mut input_bytes = 0;
    assert!(!crate::eval::flush_js_bridge_replies(
        &mut slots,
        &invocation,
        &mut result_bytes,
        &mut input_bytes,
    ));
    assert_eq!(receiver.try_recv().unwrap(), Ok("native success".into()));
    assert_eq!(
        invocation.native_receipt_snapshot()[0]["status"],
        "completed"
    );
    assert_eq!(invocation.native_receipt_snapshot()[0]["isError"], false);
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "Keep reservation, revocation, send, receive, ACK and credit-retirement checks together."
)]
fn reserved_queued_native_revocation_keeps_one_failed_row_until_delivery_ack() {
    struct CountingHost(std::sync::atomic::AtomicUsize);

    #[async_trait::async_trait]
    impl crate::tools::ToolInvocationHost for CountingHost {
        async fn call_tool(
            &self,
            _call: crate::model::ToolCall,
            _expected_session: &str,
        ) -> Result<crate::tools::ToolOutput> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Err(crate::error::Error::tool(
                "eval",
                "unexpected host execution",
            ))
        }

        async fn call_tool_for_eval(
            &self,
            _admission: crate::tools::EvalReadAdmission,
        ) -> Result<crate::tools::ToolOutput> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Err(crate::error::Error::tool(
                "eval",
                "unexpected read execution",
            ))
        }
    }

    let host = CountingHost(std::sync::atomic::AtomicUsize::new(0));
    let mut invocation = Invocation::new(None, &json!({}), None)
        .unwrap()
        .with_host(Some(&host));
    invocation.bind_host_session("reserved-control-owner");
    let input = json!({"path":"fixture"});
    let input_bytes = serde_json::to_vec(&input).unwrap().len();
    let JsHostReservation::Native(reserved) = invocation
        .reserve_js_host_call("read".into(), input)
        .unwrap()
    else {
        panic!("host-backed read must make a real native reservation"); // ubs:ignore[rust.ownership.panic-macro] -- The revocation control must begin with its actual native reservation and original receipt ID.
    };
    let index = reserved.receipt_index();
    let initial = invocation.native_receipt_snapshot();
    assert_eq!(initial.len(), 1);
    assert_eq!(initial[index]["status"], "incomplete");
    let native_id = initial[index]["toolCallId"]
        .as_str()
        .expect("real reservation's native ID")
        .to_owned();

    let assert_failed_row = || {
        let receipts = invocation.native_receipt_snapshot();
        assert_eq!(receipts.len(), 1, "one correlated reserved-native row");
        assert_eq!(
            receipts[index]["toolCallId"].as_str(),
            Some(native_id.as_str())
        );
        assert_eq!(receipts[index]["tool"], "read");
        assert_eq!(receipts[index]["status"], "failed");
        assert_eq!(receipts[index]["isError"], true);
        assert_eq!(host.0.load(std::sync::atomic::Ordering::SeqCst), 0);
    };
    let error = "EVAL_BRIDGE_LIMIT: queued native work was revoked";
    let (ack_tx, ack_rx) = std::sync::mpsc::channel();
    let (reply, receiver) = std::sync::mpsc::channel();
    let mut slots = std::collections::VecDeque::from([crate::eval::JsBridgeReplySlot {
        id: 7, // Transport slot ID, not a fabricated native tool-call ID.
        reply,
        delivery_ack: Some(ack_rx),
        input_bytes,
        result_budgeted: true,
        pending_call: Some(JsHostReservation::Native(reserved)),
        outcome: None,
        native_read: false,
        native_settled: false,
        sent: false,
        delivery_done: false,
        delivery_discarded: false,
        retained_bytes: 0,
        error_reserve_bytes: 0,
        accounted: false,
        receipt_applied: false,
    }]);
    // Model the scheduler's existing input charge at slot construction.
    // No native output body exists; the later error reply still costs bytes.
    let mut retained_input_bytes = input_bytes;
    let mut retained_result_bytes = 0;
    assert!(retained_input_bytes > 0);

    crate::eval::revoke_queued_bridge_operations(&mut slots, &invocation);
    assert!(slots[0].pending_call.is_none());
    assert!(slots[0].native_settled);
    assert!(matches!(
        &slots[0].outcome,
        Some(crate::eval::JsBridgeOutcome::Failed { receipt_index, reason })
            if *receipt_index == index && reason.as_str() == error
    ));
    assert_failed_row();
    assert!(!slots[0].sent);
    assert_eq!(retained_input_bytes, input_bytes);
    assert_eq!(retained_result_bytes, 0);

    // Revoke the same actual reservation again: no second native row or ID.
    crate::eval::revoke_queued_bridge_operations(&mut slots, &invocation);
    assert!(slots[0].pending_call.is_none());
    assert_failed_row();
    assert!(matches!(
        receiver.try_recv(),
        Err(std::sync::mpsc::TryRecvError::Empty)
    ));

    assert!(!crate::eval::flush_js_bridge_replies(
        &mut slots,
        &invocation,
        &mut retained_result_bytes,
        &mut retained_input_bytes,
    ));
    assert_eq!(receiver.try_recv().unwrap(), Err(error.to_owned()));
    assert_eq!(slots.len(), 1);
    assert!(slots[0].sent);
    assert!(!slots[0].delivery_done);
    assert_eq!(slots[0].retained_bytes, error.len());
    assert_eq!(retained_result_bytes, error.len());
    assert_eq!(retained_input_bytes, input_bytes);
    assert_failed_row();

    // Receiving the error is not its delivery ACK: both charges remain live.
    assert!(!crate::eval::flush_js_bridge_replies(
        &mut slots,
        &invocation,
        &mut retained_result_bytes,
        &mut retained_input_bytes,
    ));
    assert_eq!(slots.len(), 1);
    assert!(!slots[0].delivery_done);
    assert_eq!(retained_result_bytes, error.len());
    assert_eq!(retained_input_bytes, input_bytes);

    ack_tx.send(()).unwrap();
    assert!(!crate::eval::flush_js_bridge_replies(
        &mut slots,
        &invocation,
        &mut retained_result_bytes,
        &mut retained_input_bytes,
    ));
    // The real ACK plus native settlement pops the prefix; do not index it.
    assert!(slots.is_empty());
    assert_eq!(retained_input_bytes, 0);
    assert_eq!(retained_result_bytes, 0);
    assert_failed_row();
    crate::eval::revoke_queued_bridge_operations(&mut slots, &invocation);
    assert!(!crate::eval::flush_js_bridge_replies(
        &mut slots,
        &invocation,
        &mut retained_result_bytes,
        &mut retained_input_bytes,
    ));
    assert_failed_row();

    // This observes one correlated terminal row, not an exact count of
    // internal ledger-method writes: revoke and flush may update the same row.
}
