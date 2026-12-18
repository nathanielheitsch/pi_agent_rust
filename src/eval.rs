//! Eval tool (bd-cv653.1.4): persistent code kernels with Jupyter-like cell
//! semantics — state persists across cells within a session.
//!
//! Python uses a retained subprocess and JavaScript a dedicated QuickJS realm.
//! Cells on one tool instance execute exclusively, including SDK callers that
//! bypass agent scheduling. Explicit reset discards only the selected language.
//! Timeout/crash state loss is reported; neither language silently substitutes
//! for the other. Agent-owned cells re-enter the owning Agent's live tool
//! policy; standalone tools retain a read-only local bridge.

use crate::error::{Error, Result};
#[cfg(test)]
use crate::model::ContentBlock;
use crate::tools::{ProcessCleanupMode, ProcessGuard, Tool, ToolEffects, ToolOutput, ToolUpdate};
use futures::StreamExt;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

mod bridge_io;
mod bridge_result;
mod display;
mod isolation;
mod js_kernel;
mod judgment;
mod lifecycle;
mod output;
mod python_runtime;
mod session;
mod transport;

pub(crate) use display::image_dimensions;

/// The kernel server script, shipped inside the binary.
const PY_KERNEL_SERVER: &str = include_str!("eval/py_kernel_server.py");

/// Default per-cell budget.
const DEFAULT_CELL_TIMEOUT_SECS: u64 = 30;

/// Bound outstanding native console frames independently of capture storage.
const JS_OUTPUT_QUEUE: usize = 8;
const MAX_JS_NATIVE_READS_IN_FLIGHT: usize = 4;
// A cell can retain at most64 correlated native attempts plus four async-host
// requests in flight; this transport window leaves headroom to observe sync
// refusals without gating on the four-read capacity.
const MAX_JS_BRIDGE_SLOTS: usize = 128;
const MAX_JS_BRIDGE_INPUT_BYTES: usize = 256 * 1024;
const MAX_JS_RETAINED_BRIDGE_INPUT_BYTES: usize = 1024 * 1024;
const JS_MAX_RETAINED_BRIDGE_RESULTS: usize = 4 * 1024 * 1024;
const JS_MAX_BRIDGE_ERROR_BYTES: usize = 1024 * 1024;
const JS_LIMIT_REPLY: &str = "EVAL_BRIDGE_LIMIT: concurrent result byte budget exceeded";
const JS_MIXED_MODE_REFUSAL: &str = "EVAL_BRIDGE_MIXED_MODE: await outstanding asynchronous tool calls before using synchronous helpers";

enum JsBridgeOutcome {
    Plain(std::result::Result<String, String>),
    Native(judgment::HostCallCompletion),
    Failed {
        receipt_index: usize,
        reason: String,
    },
    LimitExceeded,
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "Track distinct native-settlement, consumer-delivery/ACK/discard, receipt-application and result-credit facts without conflating their lifetimes."
)]
/// State ownership: `sent` is NOT consumer acknowledgement; `delivery_discarded` is NOT
/// native settlement; prefix retirement releases retained credits. These flags control
/// resource/credit ownership and must never be conflated.
struct JsBridgeReplySlot {
    id: u64,
    reply: std::sync::mpsc::Sender<std::result::Result<String, String>>,
    delivery_ack: Option<std::sync::mpsc::Receiver<()>>,
    input_bytes: usize,
    result_budgeted: bool,
    pending_call: Option<judgment::JsHostReservation>,
    outcome: Option<JsBridgeOutcome>,
    native_read: bool,
    native_settled: bool,
    sent: bool,
    delivery_done: bool,
    delivery_discarded: bool,
    retained_bytes: usize,
    error_reserve_bytes: usize,
    accounted: bool,
    receipt_applied: bool,
}

enum JsSchedulerEvent {
    Admission {
        id: u64,
        result: judgment::HostCallAdmissionResult,
    },
    ReadComplete {
        id: u64,
        completion: judgment::HostCallCompletion,
    },
    BarrierHostComplete {
        id: u64,
        completion: judgment::HostCallCompletion,
    },
    SessionCheck(std::result::Result<(), Error>),
    DispatchSessionCheck(std::result::Result<(), Error>),
}

#[expect(
    clippy::too_many_lines,
    reason = "Keep receipt projection, prefix-budgeted delivery, ACK observation and prefix retirement together in this non-awaiting accounting pass."
)]
fn flush_js_bridge_replies(
    slots: &mut std::collections::VecDeque<JsBridgeReplySlot>,
    judgments: &judgment::Invocation<'_>,
    retained_result_bytes: &mut usize,
    retained_input_bytes: &mut usize,
) -> bool {
    let mut overflowed = false;
    for index in 0..slots.len() {
        if slots[index].accounted {
            continue;
        }
        let Some(outcome) = slots[index].outcome.take() else {
            continue;
        };
        if slots[index].delivery_discarded {
            match outcome {
                JsBridgeOutcome::Native(completion) => {
                    let _ = judgments.complete_host_call(completion);
                }
                JsBridgeOutcome::Failed {
                    receipt_index,
                    reason,
                } => {
                    judgments.fail_host_call(receipt_index, &reason);
                }
                JsBridgeOutcome::Plain(_) | JsBridgeOutcome::LimitExceeded => {}
            }
            slots[index].accounted = true;
            slots[index].receipt_applied = true;
            continue;
        }
        if matches!(&outcome, JsBridgeOutcome::LimitExceeded) {
            slots[index].outcome = Some(JsBridgeOutcome::LimitExceeded);
            continue;
        }
        let reserved_before = slots
            .iter()
            .map(|slot| slot.error_reserve_bytes)
            .sum::<usize>();
        let newly_reserved = if slots[index].result_budgeted {
            let mut bytes = 0_usize;
            for earlier in slots.iter_mut().take(index) {
                if !earlier.sent && !earlier.accounted && earlier.error_reserve_bytes == 0 {
                    earlier.error_reserve_bytes = JS_LIMIT_REPLY.len();
                    bytes = bytes.saturating_add(JS_LIMIT_REPLY.len());
                }
            }
            bytes
        } else {
            0
        };
        let slot = &mut slots[index];
        let mut defer_limit_error = false;
        let result = match outcome {
            JsBridgeOutcome::Native(completion) => {
                slot.receipt_applied = true;
                judgments.complete_host_call(completion)
            }
            JsBridgeOutcome::Failed {
                receipt_index,
                reason,
            } => {
                judgments.fail_host_call(receipt_index, &reason);
                Err(reason)
            }
            JsBridgeOutcome::Plain(result) => result,
            JsBridgeOutcome::LimitExceeded => {
                unreachable!("limit marker handled before projection") // ubs:ignore[rust.ownership.unreachable-macro] -- The earlier LimitExceeded guard stores the marker and continues before this projection match.
            }
        };
        let mut result = result;
        if slot.result_budgeted
            && let Err(error) = &mut result
            && error.len() > JS_MAX_BRIDGE_ERROR_BYTES
        {
            let mut end = JS_MAX_BRIDGE_ERROR_BYTES;
            while !error.is_char_boundary(end) {
                end -= 1;
            }
            error.truncate(end);
        }
        if slot.result_budgeted {
            let bytes = result.as_ref().map_or_else(String::len, String::len);
            let own_reserve = slot.error_reserve_bytes;
            let reserve = reserved_before
                .saturating_sub(own_reserve)
                .saturating_add(newly_reserved);
            defer_limit_error = retained_result_bytes
                .saturating_add(reserve)
                .saturating_add(bytes)
                > JS_MAX_RETAINED_BRIDGE_RESULTS;
            overflowed |= defer_limit_error;
        }
        if defer_limit_error {
            drop(result);
            slot.error_reserve_bytes = 0;
            slot.outcome = Some(JsBridgeOutcome::LimitExceeded);
            slot.accounted = true;
            slot.receipt_applied = true;
            continue;
        }
        let bytes = result.as_ref().map_or_else(String::len, String::len);
        slot.error_reserve_bytes = 0;
        *retained_result_bytes = retained_result_bytes.saturating_add(bytes);
        slot.retained_bytes = bytes;
        slot.accounted = true;
        slot.receipt_applied = true;
        slot.outcome = Some(JsBridgeOutcome::Plain(result));
    }
    for index in 0..slots.len() {
        let reserved = slots
            .iter()
            .map(|item| item.error_reserve_bytes)
            .sum::<usize>();
        let slot = &mut slots[index];
        if slot.sent {
            continue;
        }
        if matches!(&slot.outcome, Some(JsBridgeOutcome::LimitExceeded)) {
            let message = JS_LIMIT_REPLY;
            if slot.result_budgeted
                && retained_result_bytes
                    .saturating_add(reserved)
                    .saturating_add(message.len())
                    > JS_MAX_RETAINED_BRIDGE_RESULTS
            {
                break;
            }
            if slot.error_reserve_bytes > 0 {
                slot.error_reserve_bytes = 0;
            }
            slot.retained_bytes = message.len();
            *retained_result_bytes = retained_result_bytes.saturating_add(message.len());
            slot.outcome = Some(JsBridgeOutcome::Plain(Err(message.to_owned())));
        }
        if slot.outcome.is_none() {
            break;
        }
        {
            let outcome = slot.outcome.take().expect("ready slot outcome was checked");
            let result = match outcome {
                JsBridgeOutcome::Plain(result) => result,
                JsBridgeOutcome::Native(_)
                | JsBridgeOutcome::Failed { .. }
                | JsBridgeOutcome::LimitExceeded => {
                    unreachable!("native receipt outcomes are projected before send") // ubs:ignore[rust.ownership.unreachable-macro] -- The earlier projection or deferred-limit pass leaves only Plain outcomes eligible for this send.
                }
            };
            match slot.reply.send(result) {
                Ok(()) => slot.sent = true,
                Err(error) => {
                    slot.delivery_done = true;
                    slot.delivery_discarded = true;
                    slot.sent = true;
                    overflowed = true;
                    *retained_result_bytes =
                        retained_result_bytes.saturating_sub(slot.retained_bytes);
                    slot.retained_bytes = 0;
                    drop(error.0);
                }
            }
        }
        if slot.sent && slot.delivery_ack.is_none() {
            // A synchronous JS producer cannot issue its next bridge call
            // until this response is consumed from its private receiver.
            slot.delivery_done = true;
        }
    }
    for slot in slots.iter_mut() {
        if !slot.delivery_done
            && let Some(ack) = &slot.delivery_ack
        {
            match ack.try_recv() {
                Ok(()) => {
                    slot.delivery_done = true;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    slot.delivery_done = true;
                    slot.delivery_discarded = true;
                    overflowed = true;
                    *retained_result_bytes =
                        retained_result_bytes.saturating_sub(slot.retained_bytes);
                    slot.retained_bytes = 0;
                    if !slot.sent {
                        slot.sent = true;
                        slot.outcome = None;
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
    }
    while slots
        .front()
        .is_some_and(|slot| slot.sent && slot.delivery_done && slot.native_settled)
    {
        let slot = slots.pop_front().expect("front delivery slot exists");
        *retained_result_bytes = retained_result_bytes.saturating_sub(slot.retained_bytes);
        *retained_input_bytes = retained_input_bytes.saturating_sub(slot.input_bytes);
    }
    overflowed
}

fn revoke_queued_bridge_operations(
    slots: &mut std::collections::VecDeque<JsBridgeReplySlot>,
    judgments: &judgment::Invocation<'_>,
) {
    for slot in slots {
        if slot.pending_call.is_none() {
            continue;
        }
        match slot.pending_call.take().expect("queued call exists") {
            judgment::JsHostReservation::Native(reserved) => {
                let index = reserved.receipt_index();
                let reason = "EVAL_BRIDGE_LIMIT: queued native work was revoked";
                judgments.fail_host_call(index, reason);
                if !slot.delivery_discarded && !slot.sent {
                    slot.outcome = Some(JsBridgeOutcome::Failed {
                        receipt_index: index,
                        reason: reason.into(),
                    });
                }
                slot.receipt_applied = true;
            }
            judgment::JsHostReservation::Dispatch { .. } => {
                if !slot.delivery_discarded && !slot.sent {
                    slot.outcome = Some(JsBridgeOutcome::Plain(Err(
                        "EVAL_BRIDGE_LIMIT: queued bridge work was revoked".into(),
                    )));
                }
            }
        }
        slot.native_settled = true;
    }
}

fn refuse_mixed_mode_call(
    bridge: js_kernel::JsBridgeRequest,
    ledger: &judgment::NativeReceiptLedger,
    session: Option<&str>,
) {
    if !bridge.input_valid {
        let _ = bridge.reply.send(Err(
            "EVAL_BRIDGE_INPUT: expected JSON object arguments".into()
        ));
        return;
    }
    let native_attempt = match judgment::validate_js_host_call(&bridge.tool, &bridge.input, true) {
        Ok(native_attempt) => native_attempt,
        Err(error) => {
            let _ = bridge.reply.send(Err(error));
            return;
        }
    };
    if !native_attempt {
        let _ = bridge.reply.send(Err(JS_MIXED_MODE_REFUSAL.to_owned()));
        return;
    }
    if bridge.input_bytes > MAX_JS_BRIDGE_INPUT_BYTES {
        let _ = bridge.reply.send(Err(
            "EVAL_BRIDGE_LIMIT: bridge input exceeds its byte budget".into(),
        ));
        return;
    }
    let reserved =
        match judgment::reserve_js_host_call(ledger, session, true, bridge.tool, bridge.input) {
            Ok(judgment::JsHostReservation::Native(reserved)) => reserved,
            Ok(judgment::JsHostReservation::Dispatch { .. }) => {
                let _ = bridge.reply.send(Err(JS_MIXED_MODE_REFUSAL.to_owned()));
                return;
            }
            Err(error) => {
                let _ = bridge.reply.send(Err(error));
                return;
            }
        };
    let completion = judgment::HostCallCompletion::refusal(
        reserved.receipt_index(),
        JS_MIXED_MODE_REFUSAL.to_owned(),
    );
    let _ = ledger.complete(completion);
    let _ = bridge.reply.send(Err(JS_MIXED_MODE_REFUSAL.to_owned()));
}

struct PyKernel {
    child: ProcessGuard,
    stdin: Option<ChildStdin>,
    // One response may arrive before the input writer receipt is scheduled.
    pending_line: Option<String>,
    /// Lines from the kernel's stdout, streamed by a dedicated reader thread
    /// (a cell may emit several bridge-request lines before its final
    /// response). Disconnection is EOF; protocol read failures are explicit.
    lines: std::sync::Mutex<std::sync::mpsc::Receiver<std::result::Result<String, String>>>,
    // Revoke both idle reads and a full response queue before process cleanup.
    reader_stop: transport::ReaderStop,
    next_id: u64,
    cells_run: u64,
    runtime: python_runtime::Resolved,
    // Retired after the process tree, including on reset/eviction/failure.
    // Also holds the bootstrap script so Windows command-line limits cannot
    // be exceeded as the embedded kernel grows.
    _packages: tempfile::TempDir,
}

impl PyKernel {
    fn spawn(runtime: python_runtime::Resolved, cwd: &Path) -> Result<Self> {
        let packages = tempfile::Builder::new()
            .prefix("pi-eval-python-")
            .tempdir()
            .map_err(|err| Error::tool("eval", format!("EVAL_PACKAGE_STORAGE: {err}")))?;
        let script = packages.path().join("kernel.py");
        std::fs::write(&script, PY_KERNEL_SERVER)
            .map_err(|err| Error::tool("eval", format!("EVAL_PACKAGE_STORAGE: {err}")))?;
        let mut command = runtime.command();
        command
            // Keep -c's workspace import semantics; only the large bootstrap
            // moves to owned storage, not the kernel's default sys.path.
            .args([
                "-c",
                "import sys\nwith open(sys.argv[1], encoding='utf-8') as source:\n code = source.read()\nexec(compile(code, sys.argv[1], 'exec'))",
            ])
            .arg(&script)
            .env("_PI_EVAL_PACKAGE_ROOT", packages.path())
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        // Own process group so shutdown kills kernel-spawned children too
        // (session-end tree discipline, bd-cv653.1.4 acceptance #5).
        crate::tools::isolate_command_process_group(&mut command);
        let child =
            crate::tools::spawn_command_with_job_discipline(&mut command).map_err(|err| {
                if err.kind() == std::io::ErrorKind::NotFound {
                    Error::tool(
                        "eval",
                        format!(
                            "EVAL_PY_MISSING: selected interpreter {:?} disappeared. \
                             No fallback after selection; retry explicitly or set PI_EVAL_PYTHON.",
                            runtime.executable
                        ),
                    )
                } else {
                    Error::tool("eval", format!("EVAL_SPAWN: {err}"))
                }
            })?;
        let mut child = ProcessGuard::new(child, ProcessCleanupMode::ProcessGroupTree);
        let (Some(stdin), Some(stdout)) = (child.take_stdin(), child.take_stdout()) else {
            let _ = child.terminate_and_wait();
            return Err(Error::tool("eval", "EVAL_SPAWN: kernel pipes unavailable"));
        };
        // Keep the child guarded through all fallible pipe/worker setup. Only
        // parent endpoints become nonblocking; input delivery already owns a
        // revocable write lease and now retries backpressure under that lease.
        #[cfg(unix)]
        transport::prepare_pipe(&stdin).map_err(|err| {
            let _ = child.terminate_and_wait();
            Error::tool("eval", format!("EVAL_SPAWN: prepare kernel stdin: {err}"))
        })?;
        let (lines, reader_stop) = transport::spawn_reader(stdout).map_err(|err| {
            let _ = child.terminate_and_wait();
            Error::tool("eval", format!("EVAL_SPAWN: {err}"))
        })?;
        Ok(Self {
            child,
            stdin: Some(stdin),
            pending_line: None,
            lines: std::sync::Mutex::new(lines),
            reader_stop,
            next_id: 1,
            cells_run: 0,
            runtime,
            _packages: packages,
        })
    }

    /// Await the next stdout line under a budget. Ok(None) = EOF.
    ///
    /// Takes `&mut self` deliberately: `mpsc::Receiver` is `!Sync`, so a
    /// shared borrow held across the await would make the future `!Send`.
    #[allow(clippy::needless_pass_by_ref_mut)]
    async fn next_line(
        &mut self,
        deadline: Instant,
        capture: &mut output::Capture,
        session_guard: &session::CellSession,
    ) -> Result<Option<String>> {
        loop {
            session_guard.check_tool().await?;
            capture.publish(false);
            if let Some(line) = self.pending_line.take() {
                return Ok(Some(line));
            }
            let received = self
                .lines
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .try_recv();
            match received {
                Ok(Ok(line)) => return Ok(Some(line)),
                Ok(Err(message)) => return Err(Error::tool("eval", message)),
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    if Instant::now() > deadline {
                        return Err(Error::tool("eval", "EVAL_TIMEOUT: cell budget exhausted"));
                    }
                    asupersync::time::sleep(
                        asupersync::time::wall_now(),
                        Duration::from_millis(25),
                    )
                    .await;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => return Ok(None),
            }
        }
    }

    fn kill(&mut self) {
        // An escaped descendant may retain a pipe endpoint, and the response
        // queue may be full. Revoke reads and disconnect the owned receiver
        // before waiting for any process. Exclusive kernel ownership makes
        // get_mut nonblocking; no live-cell receiver lock is needed here.
        self.reader_stop.stop_receiving(
            self.lines
                .get_mut()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        // The guard releases its child after reaping, so repeated cleanup
        // cannot signal a recycled PID or replace the kernel's Windows Job.
        let _ = self.child.terminate_and_wait();
    }
}

impl Drop for PyKernel {
    fn drop(&mut self) {
        // Session-end process discipline: no orphan kernels.
        self.kill();
    }
}

pub struct EvalTool {
    cwd: PathBuf,
    python_path: std::ffi::OsString,
    python_environment: python_runtime::Environment,
    js_memory_limit: usize,
    kernel: Mutex<Option<PyKernel>>,
    js: Mutex<Option<js_kernel::JsKernel>>,
    // Registry snapshots share this resolver. The active slots above belong
    // only to the selected session; other retained namespaces are bounded.
    session_scope: crate::jobs::JobSessionScope,
    retained_sessions: Mutex<session::RetainedSessions>,
    // Slot mutexes protect storage, not execution: each runner takes its
    // kernel out across awaits. Keep this lease until it returns or drops.
    execution: Arc<futures::lock::Mutex<()>>,
    // Fixed host binding only; invocation privacy is always borrowed per cell.
    judge: Option<crate::judgment::Judge>,
    // Capture host storage policy with the tool, not from a later eval cell.
    completion_artifacts: PathBuf,
}

impl EvalTool {
    pub fn new(cwd: &Path) -> Self {
        let (python_path, python_environment) = python_runtime::Environment::capture();
        Self {
            cwd: cwd.to_path_buf(),
            python_path,
            python_environment,
            js_memory_limit: crate::config::EVAL_JS_MEMORY_LIMIT_DEFAULT_BYTES,
            kernel: Mutex::new(None),
            js: Mutex::new(None),
            session_scope: crate::jobs::JobSessionScope::default(),
            retained_sessions: Mutex::new(session::RetainedSessions::default()),
            execution: Arc::new(futures::lock::Mutex::new(())),
            judge: None,
            completion_artifacts: crate::config::Config::global_dir().join("tool-output-artifacts"),
        }
    }

    /// Apply the already loaded and trust-filtered host configuration.
    /// Standalone SDK construction keeps the finite default unless the caller
    /// explicitly supplies its Config.
    pub(crate) fn with_eval_config(mut self, config: Option<&crate::config::Config>) -> Self {
        if let Some(config) = config {
            self.js_memory_limit = config.eval_memory_limit_bytes();
        }
        self
    }

    /// Bind eval judgments and completions to a host-owned provider and options.
    /// Cells cannot override this binding or access its credentials. Ordinary
    /// eval instances require an explicit judge_model on each requesting cell.
    #[must_use]
    pub fn with_judge(mut self, judge: crate::judgment::Judge) -> Self {
        self.judge = Some(judge);
        self
    }

    /// Run one JavaScript cell on the persistent QuickJS kernel. Both native
    /// console output and bridge requests are serviced by the owning host.
    #[allow(clippy::too_many_lines, clippy::too_many_arguments)]
    async fn run_js_cell(
        &self,
        code: &str,
        filename: Option<&str>,
        timeout: Duration,
        capture: &mut output::Capture,
        session_guard: &session::CellSession,
        judgments: &mut judgment::Invocation<'_>,
    ) -> Result<ToolOutput> {
        let kernel = {
            let mut slot = self
                .js
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            slot.take()
        };
        let mut restarted = false;
        let mut kernel = if let Some(kernel) = kernel {
            kernel
        } else {
            restarted = true;
            js_kernel::JsKernel::spawn_in_with_memory_limit(&self.cwd, self.js_memory_limit)
                .map_err(|err| Error::tool("eval", format!("EVAL_SPAWN: {err}")))?
        };
        let deadline = Instant::now() + timeout;
        let owner = crate::agent_cx::AgentCx::for_current_or_request();
        let native_ledger = judgments.native_receipt_ledger();
        let native_session = judgments.native_session();
        let (output_tx, output_rx) = std::sync::mpsc::sync_channel(JS_OUTPUT_QUEUE);
        let reply_rx = kernel
            .submit_source_with_output(
                code.to_string(),
                filename.map(str::to_owned),
                deadline,
                Some(output_tx),
            )
            .map_err(|err| Error::tool("eval", format!("EVAL_IO: {err}")))?;

        let mut reply_slots: std::collections::VecDeque<JsBridgeReplySlot> =
            std::collections::VecDeque::new();
        let mut next_bridge_id = 0_u64;
        let mut work = futures::stream::FuturesUnordered::<
            std::pin::Pin<Box<dyn std::future::Future<Output = JsSchedulerEvent> + Send + '_>>,
        >::new();
        work.push(Box::pin(async {
            asupersync::time::sleep(asupersync::time::wall_now(), Duration::from_millis(15)).await;
            JsSchedulerEvent::SessionCheck(session_guard.check_tool().await)
        }));
        let mut session_watch_active = true;
        let mut session_error: Option<Error> = None;
        let mut cancellation_error: Option<Error> = None;
        let mut deferred_event: Option<JsSchedulerEvent> = None;
        let mut ready_burst = 0_usize;
        let mut admission_pending = false;
        let mut barrier_pending = false;
        let mut barrier_session_check_pending = false;
        let mut barrier_session_checked = false;
        let mut barrier_host: Option<(u64, judgment::ReservedHostCall)> = None;
        let mut barrier_bridge: Option<(u64, String, Value)> = None;
        let mut stop_read_admission = false;
        let mut retained_result_bytes = 0_usize;
        let mut retained_input_bytes = 0_usize;
        let mut pending_response: Option<js_kernel::JsCellResponse> = None;
        let mut response = loop {
            if owner.checkpoint().is_err() {
                cancellation_error.get_or_insert_with(|| {
                    Error::tool(
                        "eval",
                        "EVAL_CANCELLED; EVAL_STATE_RESET: JavaScript kernel discarded",
                    )
                });
                stop_read_admission = true;
            }
            stop_read_admission |= flush_js_bridge_replies(
                &mut reply_slots,
                judgments,
                &mut retained_result_bytes,
                &mut retained_input_bytes,
            );
            if stop_read_admission {
                revoke_queued_bridge_operations(&mut reply_slots, judgments);
            }
            let received = drain_js_console(&output_rx, capture)?;
            capture.publish(false);

            // Always observe transport before checking read capacity or a
            // barrier. A synchronous Agent call can otherwise sit behind the
            // very acknowledgments it blocks the JS thread from pumping.
            while reply_slots.len() < MAX_JS_BRIDGE_SLOTS {
                let Ok(bridge) = kernel.bridge.try_recv() else {
                    break;
                };
                stop_read_admission |= flush_js_bridge_replies(
                    &mut reply_slots,
                    judgments,
                    &mut retained_result_bytes,
                    &mut retained_input_bytes,
                );
                next_bridge_id = next_bridge_id.wrapping_add(1);
                let id = next_bridge_id;
                let input_bytes = bridge.input_bytes;
                let agent_host = judgments.host().is_some();
                if agent_host && !bridge.input_valid {
                    let _ = bridge.reply.send(Err(
                        "EVAL_BRIDGE_INPUT: expected JSON object arguments".into(),
                    ));
                    continue;
                }
                if agent_host
                    && (input_bytes > MAX_JS_BRIDGE_INPUT_BYTES
                        || retained_input_bytes.saturating_add(input_bytes)
                            > MAX_JS_RETAINED_BRIDGE_INPUT_BYTES)
                {
                    let _ = bridge.reply.send(Err(
                        "EVAL_BRIDGE_LIMIT: bridge input exceeds its byte budget".into(),
                    ));
                    continue;
                }
                let async_work_outstanding = reply_slots
                    .iter()
                    .any(|slot| slot.delivery_ack.is_some() && !slot.delivery_done);
                if bridge.delivery_ack.is_none()
                    && judgments.host().is_some()
                    && async_work_outstanding
                {
                    refuse_mixed_mode_call(bridge, &native_ledger, native_session.as_deref());
                    continue;
                }
                if stop_read_admission {
                    let _ = bridge.reply.send(Err(
                        "EVAL_BRIDGE_LIMIT: queued bridge operations were revoked".into(),
                    ));
                    continue;
                }
                let input_charge = if agent_host { input_bytes } else { 0 };
                retained_input_bytes = retained_input_bytes.saturating_add(input_charge);
                let reservation = judgment::reserve_js_host_call(
                    &native_ledger,
                    native_session.as_deref(),
                    agent_host,
                    bridge.tool,
                    bridge.input,
                );
                let (pending_call, outcome, native_settled) = match reservation {
                    Ok(call) => (Some(call), None, false),
                    Err(error) => (None, Some(JsBridgeOutcome::Plain(Err(error))), true),
                };
                reply_slots.push_back(JsBridgeReplySlot {
                    id,
                    reply: bridge.reply,
                    delivery_ack: bridge.delivery_ack,
                    input_bytes: input_charge,
                    result_budgeted: agent_host,
                    pending_call,
                    outcome,
                    native_read: false,
                    native_settled,
                    sent: false,
                    delivery_done: false,
                    delivery_discarded: false,
                    retained_bytes: 0,
                    error_reserve_bytes: 0,
                    accounted: false,
                    receipt_applied: false,
                });
            }

            let event = if let Some(event) = deferred_event.take() {
                Some(event)
            } else if work.is_empty() {
                None
            } else {
                match futures::poll!(work.next()) {
                    std::task::Poll::Ready(event) => event,
                    std::task::Poll::Pending => None,
                }
            };
            if let Some(event) = event {
                ready_burst = ready_burst.saturating_add(1);
                match event {
                    JsSchedulerEvent::SessionCheck(Ok(())) => {
                        if cancellation_error.is_none() && session_error.is_none() {
                            work.push(Box::pin(async {
                                asupersync::time::sleep(
                                    asupersync::time::wall_now(),
                                    Duration::from_millis(15),
                                )
                                .await;
                                JsSchedulerEvent::SessionCheck(session_guard.check_tool().await)
                            }));
                        } else {
                            session_watch_active = false;
                        }
                    }
                    JsSchedulerEvent::SessionCheck(Err(error)) => {
                        session_watch_active = false;
                        session_error = Some(error);
                        stop_read_admission = true;
                    }
                    JsSchedulerEvent::DispatchSessionCheck(Ok(())) => {
                        barrier_session_check_pending = false;
                        barrier_session_checked = true;
                    }
                    JsSchedulerEvent::DispatchSessionCheck(Err(error)) => {
                        barrier_session_check_pending = false;
                        session_error = Some(error);
                        stop_read_admission = true;
                        if let Some((id, _, _)) = barrier_bridge.take()
                            && let Some(slot) = reply_slots.iter_mut().find(|slot| slot.id == id)
                        {
                            slot.outcome = Some(JsBridgeOutcome::Plain(Err(
                                "EVAL_SESSION_CHANGED: original eval session is no longer active"
                                    .into(),
                            )));
                            slot.native_settled = true;
                        }
                        barrier_pending = false;
                    }
                    JsSchedulerEvent::Admission { id, result } => {
                        admission_pending = false;
                        match result {
                            judgment::HostCallAdmissionResult::Ready(ready) => match *ready {
                                judgment::HostCallAdmission::Read {
                                    reserved,
                                    admission,
                                } => {
                                    if pending_response.is_some() || stop_read_admission {
                                        if let Some(slot) =
                                            reply_slots.iter_mut().find(|slot| slot.id == id)
                                        {
                                            slot.native_read = false;
                                            slot.outcome = Some(JsBridgeOutcome::Failed {
                                                receipt_index: reserved.receipt_index(),
                                                reason: "EVAL_BRIDGE_CANCELLED: native read was not started after admission closed".into(),
                                            });
                                            slot.native_settled = true;
                                        }
                                    } else {
                                        let host = judgments
                                            .host()
                                            .expect("reserved native call has its captured host");
                                        let runner = async move {
                                            JsSchedulerEvent::ReadComplete {
                                                id,
                                                completion:
                                                    judgment::Invocation::run_admitted_host_call(
                                                        reserved, admission, host,
                                                    )
                                                    .await,
                                            }
                                        };
                                        work.push(Box::pin(owner.with_current(runner)));
                                    }
                                }
                                judgment::HostCallAdmission::Barrier(reserved) => {
                                    if let Some(slot) =
                                        reply_slots.iter_mut().find(|slot| slot.id == id)
                                    {
                                        slot.native_read = false;
                                        if pending_response.is_some() || stop_read_admission {
                                            slot.outcome = Some(JsBridgeOutcome::Failed {
                                                receipt_index: reserved.receipt_index(),
                                                reason: "EVAL_BRIDGE_CANCELLED: barrier was not started after admission closed".into(),
                                            });
                                            slot.native_settled = true;
                                        }
                                    }
                                    if pending_response.is_some() || stop_read_admission {
                                        // A released admission token is never allowed to
                                        // become a delayed serial call after cell return.
                                    } else {
                                        barrier_pending = true;
                                        barrier_host = Some((id, reserved));
                                    }
                                }
                            },
                            judgment::HostCallAdmissionResult::Failed(completion) => {
                                if let Some(slot) =
                                    reply_slots.iter_mut().find(|slot| slot.id == id)
                                {
                                    slot.native_read = false;
                                    slot.outcome = Some(JsBridgeOutcome::Native(completion));
                                    slot.native_settled = true;
                                }
                            }
                        }
                    }
                    JsSchedulerEvent::ReadComplete { id, completion } => {
                        if let Some(slot) = reply_slots.iter_mut().find(|slot| slot.id == id) {
                            slot.outcome = Some(JsBridgeOutcome::Native(completion));
                            slot.native_settled = true;
                        }
                    }
                    JsSchedulerEvent::BarrierHostComplete { id, completion } => {
                        if let Some(slot) = reply_slots.iter_mut().find(|slot| slot.id == id) {
                            slot.outcome = Some(JsBridgeOutcome::Native(completion));
                            slot.native_settled = true;
                        }
                        barrier_pending = false;
                    }
                }
            }
            stop_read_admission |= flush_js_bridge_replies(
                &mut reply_slots,
                judgments,
                &mut retained_result_bytes,
                &mut retained_input_bytes,
            );
            if stop_read_admission {
                revoke_queued_bridge_operations(&mut reply_slots, judgments);
            }

            if pending_response.is_some() {
                stop_read_admission = true;
                if let Some((id, reserved)) = barrier_host.take() {
                    if let Some(slot) = reply_slots.iter_mut().find(|slot| slot.id == id) {
                        slot.outcome = Some(JsBridgeOutcome::Failed {
                            receipt_index: reserved.receipt_index(),
                            reason:
                                "EVAL_BRIDGE_CANCELLED: cell completed before queued call admission"
                                    .into(),
                        });
                        slot.native_settled = true;
                    }
                    barrier_pending = false;
                }
                if let Some((id, _, _)) = barrier_bridge.take() {
                    if let Some(slot) = reply_slots.iter_mut().find(|slot| slot.id == id) {
                        slot.outcome = Some(JsBridgeOutcome::Plain(Err(
                            "EVAL_BRIDGE_CANCELLED: cell completed before queued bridge dispatch"
                                .into(),
                        )));
                        slot.native_settled = true;
                    }
                    barrier_pending = false;
                }
                for slot in &mut reply_slots {
                    if let Some(pending_call) = slot.pending_call.take() {
                        match pending_call {
                            judgment::JsHostReservation::Native(reserved) => {
                                slot.outcome = Some(JsBridgeOutcome::Failed {
                                    receipt_index: reserved.receipt_index(),
                                    reason: "EVAL_BRIDGE_CANCELLED: cell completed before queued host call admission".into(),
                                });
                            }
                            judgment::JsHostReservation::Dispatch { .. } => {
                                slot.outcome = Some(JsBridgeOutcome::Plain(Err(
                                    "EVAL_BRIDGE_CANCELLED: cell completed before queued bridge dispatch".into(),
                                )));
                            }
                        }
                        slot.native_settled = true;
                    }
                }
                stop_read_admission |= flush_js_bridge_replies(
                    &mut reply_slots,
                    judgments,
                    &mut retained_result_bytes,
                    &mut retained_input_bytes,
                );
            }

            let active_read_slots = reply_slots.iter().filter(|slot| slot.native_read).count();
            if active_read_slots == 0
                && stop_read_admission
                && let Some((id, _, _)) = barrier_bridge.take()
            {
                if let Some(slot) = reply_slots.iter_mut().find(|slot| slot.id == id) {
                    slot.outcome = Some(JsBridgeOutcome::Plain(Err(
                        "EVAL_BRIDGE_LIMIT: queued bridge operations were revoked".into(),
                    )));
                    slot.native_settled = true;
                }
                barrier_pending = false;
            }
            if active_read_slots == 0
                && let Some((id, reserved)) = barrier_host.take()
            {
                if stop_read_admission || pending_response.is_some() {
                    if let Some(slot) = reply_slots.iter_mut().find(|slot| slot.id == id) {
                        slot.outcome = Some(JsBridgeOutcome::Failed {
                            receipt_index: reserved.receipt_index(),
                            reason: "EVAL_BRIDGE_CANCELLED: queued barrier was revoked".into(),
                        });
                        slot.native_settled = true;
                    }
                    barrier_pending = false;
                } else {
                    let host = judgments
                        .host()
                        .expect("reserved barrier has its captured host");
                    let runner = async move {
                        JsSchedulerEvent::BarrierHostComplete {
                            id,
                            completion: judgment::Invocation::run_barrier_host_call(reserved, host)
                                .await,
                        }
                    };
                    work.push(Box::pin(owner.with_current(runner)));
                }
            }

            if !barrier_pending
                && barrier_host.is_none()
                && !admission_pending
                && active_read_slots < MAX_JS_NATIVE_READS_IN_FLIGHT
                && !stop_read_admission
                && let Some(index) = reply_slots
                    .iter()
                    .position(|slot| slot.pending_call.is_some())
            {
                let id = reply_slots[index].id;
                let pending_call = reply_slots[index]
                    .pending_call
                    .take()
                    .expect("selected bridge call was reserved at intake");
                // Publish output before a barrier can enter a slow native tool.
                drain_js_console(&output_rx, capture)?;
                capture.publish(true);
                if owner.checkpoint().is_err() {
                    cancellation_error.get_or_insert_with(|| {
                        Error::tool(
                            "eval",
                            "EVAL_CANCELLED; EVAL_STATE_RESET: JavaScript kernel discarded",
                        )
                    });
                    stop_read_admission = true;
                }
                match pending_call {
                    judgment::JsHostReservation::Native(reserved) => {
                        let receipt_index = reserved.receipt_index();
                        if stop_read_admission || pending_response.is_some() {
                            reply_slots[index].outcome = Some(JsBridgeOutcome::Failed {
                                receipt_index,
                                reason: "EVAL_BRIDGE_LIMIT: queued native reads were cancelled after result budget exhaustion".into(),
                            });
                            reply_slots[index].native_settled = true;
                        } else if let Some(host) = judgments.host() {
                            reply_slots[index].native_read = true;
                            admission_pending = true;
                            let runner = async move {
                                JsSchedulerEvent::Admission {
                                    id,
                                    result: judgment::Invocation::admit_host_call(reserved, host)
                                        .await,
                                }
                            };
                            work.push(Box::pin(owner.with_current(runner)));
                        } else {
                            reply_slots[index].outcome = Some(JsBridgeOutcome::Failed {
                                receipt_index,
                                reason: "EVAL_BRIDGE_UNAVAILABLE: native host disappeared".into(),
                            });
                            reply_slots[index].native_settled = true;
                        }
                    }
                    judgment::JsHostReservation::Dispatch { tool, input } => {
                        if stop_read_admission || pending_response.is_some() {
                            reply_slots[index].outcome = Some(JsBridgeOutcome::Plain(Err(
                                "EVAL_BRIDGE_LIMIT: queued bridge operations were revoked".into(),
                            )));
                            reply_slots[index].native_settled = true;
                        } else {
                            barrier_pending = true;
                            barrier_bridge = Some((id, tool, input));
                        }
                    }
                }
            }

            let active_read_slots = reply_slots.iter().filter(|slot| slot.native_read).count();
            if active_read_slots == 0
                && barrier_bridge.is_some()
                && !barrier_session_check_pending
                && !barrier_session_checked
                && !stop_read_admission
            {
                drain_js_console(&output_rx, capture)?;
                capture.publish(true);
                if owner.checkpoint().is_err() {
                    cancellation_error.get_or_insert_with(|| {
                        Error::tool(
                            "eval",
                            "EVAL_CANCELLED; EVAL_STATE_RESET: JavaScript kernel discarded",
                        )
                    });
                    stop_read_admission = true;
                }
                if !stop_read_admission {
                    barrier_session_check_pending = true;
                    let runner = async {
                        JsSchedulerEvent::DispatchSessionCheck(session_guard.check_tool().await)
                    };
                    work.push(Box::pin(owner.with_current(runner)));
                }
            }
            if active_read_slots == 0
                && barrier_session_checked
                && let Some((id, tool, input)) = barrier_bridge.take()
            {
                barrier_session_checked = false;
                if stop_read_admission {
                    if let Some(slot) = reply_slots.iter_mut().find(|slot| slot.id == id) {
                        slot.outcome = Some(JsBridgeOutcome::Plain(Err(
                            "EVAL_BRIDGE_LIMIT: queued bridge operations were revoked".into(),
                        )));
                        slot.native_settled = true;
                    }
                    barrier_pending = false;
                    continue;
                }
                let agent_host = judgments.host().is_some();
                let dispatch = judgments.dispatch(self, &tool, input);
                let mut pending = Box::pin(lifecycle::wait_in_session(
                    &owner,
                    deadline,
                    session_guard,
                    dispatch,
                ));
                let reply = loop {
                    drain_js_console(&output_rx, capture)?;
                    capture.publish(false);
                    if owner.checkpoint().is_err() {
                        cancellation_error.get_or_insert_with(|| {
                            Error::tool(
                                "eval",
                                "EVAL_CANCELLED; EVAL_STATE_RESET: JavaScript kernel discarded",
                            )
                        });
                        stop_read_admission = true;
                    }
                    let sleeper = Box::pin(asupersync::time::sleep(
                        asupersync::time::wall_now(),
                        Duration::from_millis(1),
                    ));
                    match futures::future::select(pending, sleeper).await {
                        futures::future::Either::Left((reply, _)) => {
                            break match reply {
                                Ok(reply) => reply,
                                Err(stop) => Err(format!(
                                    "{}: original eval session is no longer active",
                                    stop.code()
                                )),
                            };
                        }
                        futures::future::Either::Right(((), operation)) => {
                            pending = operation;
                            if let std::task::Poll::Ready(Some(event)) = futures::poll!(work.next())
                            {
                                match event {
                                    JsSchedulerEvent::SessionCheck(Ok(())) => {
                                        work.push(Box::pin(async {
                                            asupersync::time::sleep(
                                                asupersync::time::wall_now(),
                                                Duration::from_millis(15),
                                            )
                                            .await;
                                            JsSchedulerEvent::SessionCheck(
                                                session_guard.check_tool().await,
                                            )
                                        }));
                                    }
                                    JsSchedulerEvent::SessionCheck(Err(error)) => {
                                        session_watch_active = false;
                                        session_error = Some(error);
                                        stop_read_admission = true;
                                    }
                                    other => deferred_event = Some(other),
                                }
                            }
                            while let Ok(bridge) = kernel.bridge.try_recv() {
                                if bridge.delivery_ack.is_none() && agent_host {
                                    refuse_mixed_mode_call(
                                        bridge,
                                        &native_ledger,
                                        native_session.as_deref(),
                                    );
                                } else if stop_read_admission {
                                    let _ = bridge.reply.send(Err(
                                        "EVAL_BRIDGE_LIMIT: queued bridge operations were revoked"
                                            .into(),
                                    ));
                                } else {
                                    next_bridge_id = next_bridge_id.wrapping_add(1);
                                    let input_bytes =
                                        if agent_host { bridge.input_bytes } else { 0 };
                                    if agent_host && !bridge.input_valid {
                                        let _ = bridge.reply.send(Err(
                                            "EVAL_BRIDGE_INPUT: expected JSON object arguments"
                                                .into(),
                                        ));
                                        continue;
                                    }
                                    if agent_host
                                        && (bridge.input_bytes > MAX_JS_BRIDGE_INPUT_BYTES
                                            || retained_input_bytes.saturating_add(input_bytes)
                                                > MAX_JS_RETAINED_BRIDGE_INPUT_BYTES)
                                    {
                                        let _ = bridge.reply.send(Err(
                                            "EVAL_BRIDGE_LIMIT: bridge input exceeds its byte budget".into(),
                                        ));
                                        continue;
                                    }
                                    retained_input_bytes =
                                        retained_input_bytes.saturating_add(input_bytes);
                                    let reservation = judgment::reserve_js_host_call(
                                        &native_ledger,
                                        native_session.as_deref(),
                                        agent_host,
                                        bridge.tool,
                                        bridge.input,
                                    );
                                    let (pending_call, outcome, native_settled) = match reservation
                                    {
                                        Ok(call) => (Some(call), None, false),
                                        Err(error) => {
                                            (None, Some(JsBridgeOutcome::Plain(Err(error))), true)
                                        }
                                    };
                                    reply_slots.push_back(JsBridgeReplySlot {
                                        id: next_bridge_id,
                                        reply: bridge.reply,
                                        delivery_ack: bridge.delivery_ack,
                                        input_bytes,
                                        result_budgeted: agent_host,
                                        pending_call,
                                        outcome,
                                        native_read: false,
                                        native_settled,
                                        sent: false,
                                        delivery_done: false,
                                        delivery_discarded: false,
                                        retained_bytes: 0,
                                        error_reserve_bytes: 0,
                                        accounted: false,
                                        receipt_applied: false,
                                    });
                                }
                            }
                        }
                    }
                };
                if let Some(slot) = reply_slots.iter_mut().find(|slot| slot.id == id) {
                    slot.outcome = Some(JsBridgeOutcome::Plain(reply));
                    slot.native_settled = true;
                }
                barrier_pending = false;
            }
            stop_read_admission |= flush_js_bridge_replies(
                &mut reply_slots,
                judgments,
                &mut retained_result_bytes,
                &mut retained_input_bytes,
            );

            if pending_response.is_none() {
                match reply_rx.try_recv() {
                    Ok(value) => pending_response = Some(value),
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        pending_response = Some(js_kernel::JsCellResponse {
                            ok: false,
                            console: String::new(),
                            result: None,
                            error: Some("EVAL_KERNEL_CRASH: the js kernel exited mid-cell — state was lost, next cell starts fresh".into()),
                            allocation_failure: false,
                            displays: Vec::new(),
                        });
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => {}
                }
            }
            if pending_response.is_some()
                && work.len() == usize::from(session_watch_active)
                && reply_slots.is_empty()
                && barrier_bridge.is_none()
                && barrier_host.is_none()
            {
                if let Some(error) = session_error.take() {
                    return Err(error);
                }
                break pending_response
                    .take()
                    .expect("completed JS response exists");
            }
            if (session_error.is_some() || cancellation_error.is_some())
                && work.len() == usize::from(session_watch_active)
                && reply_slots.is_empty()
                && barrier_bridge.is_none()
                && barrier_host.is_none()
                && let Some(error) = session_error.take().or_else(|| cancellation_error.take())
            {
                return Err(error);
            }
            if Instant::now() > deadline + Duration::from_secs(5) {
                return Err(Error::tool(
                    "eval",
                    "EVAL_TIMEOUT: js kernel wedged past its budget; kernel discarded — state was lost, next cell starts fresh",
                ));
            }
            // Poll all borrowed host futures regularly while timers and console
            // output remain live. No host task is detached from this cell.
            if ready_burst >= 8 {
                asupersync::time::sleep(asupersync::time::wall_now(), Duration::from_millis(1))
                    .await;
                ready_burst = 0;
            } else if !work.is_empty() {
                let next = Box::pin(work.next());
                let tick = Box::pin(asupersync::time::sleep(
                    asupersync::time::wall_now(),
                    Duration::from_millis(15),
                ));
                if let futures::future::Either::Left((event, _)) =
                    futures::future::select(next, tick).await
                {
                    deferred_event = event;
                }
            } else if received == 0 {
                asupersync::time::sleep(asupersync::time::wall_now(), Duration::from_millis(15))
                    .await;
            }
        };
        // The native sink closes before this reply. Drain all remaining frames
        // (bounded by queue capacity), then assemble console output only once.
        drain_js_console(&output_rx, capture)?;
        capture.finish_javascript(&mut response)?;
        kernel.cells_run += 1;
        let cells_run = kernel.cells_run;
        // Reject the entire rich result before making this realm reusable.
        // On malformed output, dropping the owned kernel revokes its worker.
        let mut output = display::javascript_response(response, restarted, cells_run)?;
        capture.annotate(&mut output);
        session_guard.check_tool().await?;
        capture.publish(true);
        {
            let mut slot = self
                .js
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *slot = Some(kernel);
        }
        Ok(output)
    }

    /// Bridge dispatch shared by both kernels.
    async fn run_bridge_call_parts(
        &self,
        tool_name: &str,
        input: Value,
    ) -> std::result::Result<String, String> {
        // Result projection is an operation on the existing bridge, not a
        // second dispatch path or authority to call additional tools.
        let request = bridge_result::Request::parse(tool_name, input)?;
        let tool: Box<dyn Tool> = match request.name.as_str() {
            "read" => Box::new(crate::tools::ReadTool::new(&self.cwd)),
            "grep" => Box::new(crate::tools::GrepTool::new(&self.cwd)),
            "find" => Box::new(crate::tools::FindTool::new(&self.cwd)),
            "ls" => Box::new(crate::tools::LsTool::new(&self.cwd)),
            other => {
                return Err(format!(
                    "EVAL_BRIDGE_DENIED: tool `{other}` is not on the bridge whitelist (read|grep|find|ls)"
                ));
            }
        };
        match tool.execute("eval-bridge", request.args, None).await {
            Ok(output) if request.structured => bridge_result::structured(&output),
            Ok(output) => bridge_result::text(&output),
            Err(err) => Err(err.to_string()),
        }
    }

    /// Run one cell: writes the request line, then reads the response on a
    /// blocking thread while this async fn polls with the cell budget. On
    /// timeout the kernel is killed (state loss) and the next cell restarts.
    #[allow(clippy::too_many_lines, clippy::too_many_arguments)]
    async fn run_py_cell(
        &self,
        code: &str,
        timeout: Duration,
        soft_timeout_secs: Option<u64>,
        capture: &mut output::Capture,
        session_guard: &session::CellSession,
        judgments: &mut judgment::Invocation<'_>,
    ) -> Result<ToolOutput> {
        let deadline = Instant::now() + timeout;
        // Take the kernel out (or spawn) so the mutex is not held across await.
        let taken = self
            .kernel
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        let mut restarted = taken.is_none();
        let mut kernel = match taken {
            Some(kernel) => kernel,
            None => self.spawn_python(deadline, session_guard).await?,
        };

        // An observed idle exit can be replaced before request delivery. A
        // write failure is ambiguous and must never replay application code.
        if kernel
            .child
            .try_wait_child()
            .map_err(|error| Error::tool("eval", format!("EVAL_IO: {error}")))?
            .is_some()
        {
            kernel.kill();
            kernel = self.spawn_python(deadline, session_guard).await?;
            restarted = true;
        }

        let id = kernel.next_id;
        kernel.next_id += 1;
        let request = json!({"id": id, "code": code, "softTimeoutSecs": soft_timeout_secs});
        bridge_io::delivery::send_python(
            &mut kernel,
            id,
            deadline,
            capture,
            session_guard,
            &request,
        )
        .await?;

        // Read lines until the final cell response; bridge requests re-enter
        // pi tools mid-cell and their results resume the kernel.
        let (final_line, soft_timed_out) = loop {
            // A continuously readable stream may not yield Pending to the
            // enclosing watchdog. Observe its captured owner here too.
            crate::agent_cx::AgentCx::for_current_or_request()
                .checkpoint()
                .map_err(|_| {
                    Error::tool(
                        "eval",
                        "EVAL_CANCELLED; EVAL_STATE_RESET: Python kernel discarded",
                    )
                })?;
            session_guard.check_tool().await?;
            // Deadline check up front: a cell looping on bridge calls
            // keeps lines flowing, so the Empty-branch check inside
            // next_line alone would never fire and the cell could run
            // forever.
            if Instant::now() > deadline {
                kernel.kill();
                return Err(Error::tool(
                    "eval",
                    format!(
                        "EVAL_TIMEOUT: cell exceeded {}s; kernel discarded —                          state was lost, next cell starts fresh",
                        timeout.as_secs()
                    ),
                ));
            }
            let line = match kernel.next_line(deadline, capture, session_guard).await {
                Ok(Some(line)) => line,
                Ok(None) => {
                    // EOF: crashed mid-cell (e.g. os._exit). State lost.
                    kernel.kill();
                    return Err(Error::tool(
                        "eval",
                        "EVAL_KERNEL_CRASH: the Python kernel exited mid-cell — state was \
                         lost, next cell starts fresh",
                    ));
                }
                Err(error) => {
                    // Transport failures are not deadlines. Keep their named
                    // diagnostic and retire this connection in either case.
                    kernel.kill();
                    return Err(Error::tool(
                        "eval",
                        format!(
                            "{error}; EVAL_STATE_RESET: Python kernel discarded — \
                             state was lost, next cell starts fresh"
                        ),
                    ));
                }
            };
            session_guard.check_tool().await?;
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let mut parsed: Value = match serde_json::from_str(trimmed) {
                Ok(parsed) => parsed,
                Err(err) => {
                    kernel.kill();
                    return Err(Error::tool(
                        "eval",
                        format!(
                            "EVAL_PROTOCOL: non-protocol output on the kernel channel                              ({err}); kernel discarded — state was lost, next cell                              starts fresh"
                        ),
                    ));
                }
            };
            if parsed.get("stream").is_some() {
                capture.accept(&parsed, id)?;
                capture.publish(false);
                continue;
            }
            if let Some(bridge) = parsed.get("bridge") {
                transport::validate_bridge_owner(&parsed, id, line.len())?;
                capture.publish(true);
                session_guard.check_tool().await?;
                let reply = bridge_io::wait_python(
                    &kernel.lines,
                    id,
                    deadline,
                    capture,
                    session_guard,
                    self.run_bridge_call(bridge, judgments),
                )
                .await?;
                session_guard.check_tool().await?;
                bridge_io::delivery::send_python(
                    &mut kernel,
                    id,
                    deadline,
                    capture,
                    session_guard,
                    &json!({"bridge_result": reply}),
                )
                .await?;
                continue;
            }
            transport::validate_response(&parsed, id)?;
            let soft_timed_out = parsed
                .get("softTimeout")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if soft_timed_out && soft_timeout_secs.is_none() {
                return Err(Error::tool(
                    "eval",
                    "EVAL_PROTOCOL: unsolicited soft timeout; EVAL_STATE_RESET: Python kernel discarded",
                ));
            }
            capture.finish_response(&mut parsed)?;
            break (serde_json::to_string(&parsed)?, soft_timed_out);
        };
        kernel.cells_run += 1;
        let cells_run = kernel.cells_run;

        // Validate all rich output before making the kernel reusable. A
        // malformed protocol result discards this connection, not just its
        // bad frame, and cannot partially publish a successful tool result.
        let mut output = format_cell_response(&final_line, restarted, cells_run)?;
        kernel.runtime.annotate(&mut output);
        if soft_timed_out && let Some(Value::Object(details)) = output.details.as_mut() {
            details.insert("errorKind".into(), json!("soft_timeout"));
            details.insert("softTimeout".into(), json!(true));
            details.insert("stateReset".into(), json!(false));
        }
        capture.annotate(&mut output);
        session_guard.check_tool().await?;
        capture.publish(true);

        // Return the kernel to the slot for the next cell.
        {
            let mut slot = self
                .kernel
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *slot = Some(kernel);
        }

        Ok(output)
    }

    async fn spawn_python(
        &self,
        deadline: Instant,
        session: &session::CellSession,
    ) -> Result<PyKernel> {
        let runtime = self
            .python_environment
            .resolve(&self.python_path, &self.cwd, deadline, session)
            .await?;
        PyKernel::spawn(runtime, &self.cwd)
    }

    /// Execute one whitelisted bridge call through the SAME tool
    /// implementations a direct call uses — identical path policy.
    async fn run_bridge_call(
        &self,
        bridge: &Value,
        judgments: &mut judgment::Invocation<'_>,
    ) -> Value {
        let call = bridge.get("call").cloned().unwrap_or(Value::Null);
        let tool_name = bridge.get("tool").and_then(Value::as_str).unwrap_or("");
        let input = bridge.get("input").cloned().unwrap_or_else(|| json!({}));
        match judgments.dispatch(self, tool_name, input).await {
            Ok(content) => json!({"call": call, "ok": true, "content": content}),
            Err(error) => json!({"call": call, "ok": false, "error": error}),
        }
    }
}

/// Consume no more than one bounded queue in a poll. Callback delivery stays
/// outside this loop and outside every native mutex/QuickJS RefCell borrow.
fn drain_js_console(
    receiver: &std::sync::mpsc::Receiver<Value>,
    capture: &mut output::Capture,
) -> Result<usize> {
    let mut received = 0;
    for _ in 0..JS_OUTPUT_QUEUE {
        match receiver.try_recv() {
            Ok(frame) => {
                capture.accept(&frame, 1)?;
                received += 1;
            }
            Err(
                std::sync::mpsc::TryRecvError::Empty | std::sync::mpsc::TryRecvError::Disconnected,
            ) => break,
        }
    }
    Ok(received)
}

/// Turn a kernel protocol response line into the tool output contract.
fn format_cell_response(line: &str, restarted: bool, cells_run: u64) -> Result<ToolOutput> {
    display::python_response(line, restarted, cells_run)
}

#[async_trait::async_trait]
#[allow(clippy::unnecessary_literal_bound)]
impl Tool for EvalTool {
    fn name(&self) -> &str {
        "eval"
    }

    fn label(&self) -> &str {
        "Eval"
    }

    fn description(&self) -> &str {
        "Run Python or JavaScript in a retained session or fresh per-call kernel. \
         Call Agent tools with await tool.call(name,args), or await tool.result(name,args) \
         for structured output; Agent-hosted calls keep current execution authority. \
         Discover metadata with await tool.discover({query:'read',limit:16}) and \
         await tool.describe('read'); discovery grants no permission and does not alter \
         provider schema exposure. One-shot model work uses __pi_complete, __pi_judge or \
         __pi_judge_batch through tool.call. Cells also support rich output, Python \
         package installs and native jobs/workpools. Standalone kernels have no Agent \
         catalogue. See docs/eval.md for APIs, bounds and detailed guides."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "code": {
                    "type": "string",
                    "description": "Source for the selected language; empty code is allowed for reset-only calls"
                },
                "kernel": {
                    "type": "string",
                    "enum": ["python", "js"],
                    "description": "Kernel to use (default python)"
                },
                "kernel_mode": {
                    "type": "string",
                    "enum": ["session", "per_call"],
                    "default": "session",
                    "description": "session retains interpreter state; per_call starts fresh and retires it after the call. Neither mode isolates filesystem/process effects."
                },
                "timeout_secs": {
                    "type": "integer",
                    "description": "Active cell budget in seconds (default 30, clamped to 1–600); excludes waiting for another cell"
                },
                "soft_timeout_secs": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 599,
                    "description": "Optional POSIX Python soft deadline, strictly below timeout_secs. Attempts to retain state after interruption; does not extend the hard deadline. Reserves SIGALRM; interrupted tool exchanges still discard the kernel."
                },
                "reset": {
                    "type": "boolean",
                    "default": false,
                    "description": "Discard only the selected language's retained state before executing code"
                },
                "judge_model": {
                    "type": "object",
                    "description": "Explicit model for this cell's judgment/completion calls, including __pi_judge_start, __pi_judge_batch_start, __pi_model_complete_start and __pi_complete_start; host registry credentials only, no fallback. When a schema is supplied, successful __pi_complete calls return schema-validated data with schemaValid=true. Omit when the host already binds a Judge. Foreground and background requests share 16 reserved attempts in this launching cell. Foreground calls keep the cell deadline; explicitly started jobs freeze this binding under their own bounded timeout. Later cells must select a model again for new requests.",
                    "properties": {
                        "provider": {"type":"string", "minLength":1, "maxLength":256},
                        "model": {"type":"string", "minLength":1, "maxLength":256}
                    },
                    "required": ["provider", "model"],
                    "additionalProperties": false
                },
                "output_path": {
                    "type": "string",
                    "description": "Optional new workspace-relative .jsonl console archive; create-only, up to 64 MiB encoded. Validated before reset/execution. No file is published for an incomplete run."
                }
            },
            "required": ["code"]
        })
    }

    async fn execute(
        &self,
        _tool_call_id: &str,
        input: Value,
        on_update: Option<Box<dyn Fn(ToolUpdate) + Send + Sync>>,
    ) -> Result<ToolOutput> {
        self.execute_with_mode(input, on_update, None, None, None)
            .await
    }

    async fn execute_with_auxiliary_privacy(
        &self,
        _tool_call_id: &str,
        input: Value,
        on_update: Option<Box<dyn Fn(ToolUpdate) + Send + Sync>>,
        protect: &(dyn for<'a, 'b> Fn(&'a [&'b str]) -> Result<Vec<String>> + Send + Sync),
    ) -> Result<ToolOutput> {
        self.execute_with_mode(input, on_update, Some(protect), None, None)
            .await
    }

    async fn execute_with_host(
        &self,
        _tool_call_id: &str,
        input: Value,
        on_update: Option<Box<dyn Fn(ToolUpdate) + Send + Sync>>,
        protect: &(dyn for<'a, 'b> Fn(&'a [&'b str]) -> Result<Vec<String>> + Send + Sync),
        host: &dyn crate::tools::ToolInvocationHost,
    ) -> Result<ToolOutput> {
        self.execute_with_mode(input, on_update, Some(protect), Some(host), None)
            .await
    }

    async fn execute_with_invocation(
        &self,
        _tool_call_id: &str,
        input: Value,
        on_update: Option<Box<dyn Fn(ToolUpdate) + Send + Sync>>,
        context: crate::tools::ToolInvocationContext<'_>,
    ) -> Result<ToolOutput> {
        self.execute_with_mode(
            input,
            on_update,
            Some(context.protect),
            context.host,
            Some(context.snapshot_privacy),
        )
        .await
    }

    fn effects(&self) -> ToolEffects {
        // Arbitrary code: process-level effects, serialized fail-closed.
        ToolEffects::process()
    }

    fn effects_for_input(&self, input: &Value) -> ToolEffects {
        if self.judge.is_some() || input.get("judge_model").is_some() {
            ToolEffects::process().union(ToolEffects::network())
        } else {
            self.effects()
        }
    }

    fn bind_job_session_scope(&mut self, scope: crate::jobs::JobSessionScope) {
        self.bind_eval_session_scope(scope);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reply_slot(
        id: u64,
        outcome: JsBridgeOutcome,
        delivery_ack: Option<std::sync::mpsc::Receiver<()>>,
    ) -> (
        JsBridgeReplySlot,
        std::sync::mpsc::Receiver<std::result::Result<String, String>>,
    ) {
        let (reply, receiver) = std::sync::mpsc::channel();
        (
            JsBridgeReplySlot {
                id,
                reply,
                delivery_ack,
                input_bytes: 0,
                result_budgeted: false,
                pending_call: None,
                outcome: Some(outcome),
                native_read: false,
                native_settled: true,
                sent: false,
                delivery_done: false,
                delivery_discarded: false,
                retained_bytes: 0,
                error_reserve_bytes: 0,
                accounted: false,
                receipt_applied: false,
            },
            receiver,
        )
    }

    #[test]
    fn reply_flush_preserves_plain_failed_and_native_outcomes_until_delivery() {
        let invocation = judgment::Invocation::new(None, &json!({}), None).unwrap();
        let (ack_tx, ack_rx) = std::sync::mpsc::channel();
        let (first, first_rx) =
            reply_slot(1, JsBridgeOutcome::Plain(Ok("plain".into())), Some(ack_rx));
        let (second, second_rx) =
            reply_slot(2, JsBridgeOutcome::Plain(Err("barrier error".into())), None);
        let (third, third_rx) = reply_slot(
            3,
            JsBridgeOutcome::Failed {
                receipt_index: 0,
                reason: "admission failed".into(),
            },
            None,
        );
        let (fourth, fourth_rx) = reply_slot(
            4,
            JsBridgeOutcome::Native(judgment::HostCallCompletion::refusal(
                0,
                "native refusal".into(),
            )),
            None,
        );
        let mut slots = std::collections::VecDeque::from([first, second, third, fourth]);
        let mut result_bytes = 0;
        let mut input_bytes = 0;
        assert!(!flush_js_bridge_replies(
            &mut slots,
            &invocation,
            &mut result_bytes,
            &mut input_bytes,
        ));
        assert_eq!(
            slots.len(),
            4,
            "the first async body waits for consumer ack"
        );
        assert_eq!(first_rx.try_recv().unwrap(), Ok("plain".into()));
        assert_eq!(second_rx.try_recv().unwrap(), Err("barrier error".into()));
        assert_eq!(third_rx.try_recv().unwrap(), Err("admission failed".into()));
        assert_eq!(
            fourth_rx.try_recv().unwrap(),
            Err("EVAL_TOOL_RECEIPT: native call receipt was unavailable".into())
        );
        ack_tx.send(()).unwrap();
        flush_js_bridge_replies(&mut slots, &invocation, &mut result_bytes, &mut input_bytes);
        assert!(slots.is_empty());
    }

    #[test]
    fn result_budget_accepts_exact_ceiling_and_defers_overflow_error_until_credit_returns() {
        let invocation = judgment::Invocation::new(None, &json!({}), None).unwrap();
        let (ack_tx, ack_rx) = std::sync::mpsc::channel();
        let (first, first_rx) = reply_slot(
            1,
            JsBridgeOutcome::Plain(Ok("x".repeat(JS_MAX_RETAINED_BRIDGE_RESULTS))),
            Some(ack_rx),
        );
        let (second_ack_tx, second_ack_rx) = std::sync::mpsc::channel();
        let (second, second_rx) = reply_slot(
            2,
            JsBridgeOutcome::Plain(Ok("next".into())),
            Some(second_ack_rx),
        );
        let mut slots = std::collections::VecDeque::from([first, second]);
        slots[0].result_budgeted = true;
        slots[1].result_budgeted = true;
        let mut result_bytes = 0;
        let mut input_bytes = 0;
        assert!(flush_js_bridge_replies(
            &mut slots,
            &invocation,
            &mut result_bytes,
            &mut input_bytes,
        ));
        assert_eq!(result_bytes, JS_MAX_RETAINED_BRIDGE_RESULTS);
        assert_eq!(
            first_rx.try_recv().unwrap().unwrap().len(),
            JS_MAX_RETAINED_BRIDGE_RESULTS
        );
        assert!(
            second_rx.try_recv().is_err(),
            "overflow response waits for available result credit"
        );
        ack_tx.send(()).unwrap();
        // The ACK sweep and the subsequent limit-reply delivery are separate
        // flush passes, so the first pass after the ack releases the first body
        // and the second pass delivers the deferred limit reply.
        flush_js_bridge_replies(&mut slots, &invocation, &mut result_bytes, &mut input_bytes);
        assert_eq!(result_bytes, 0, "first body credit is released once acked");
        flush_js_bridge_replies(&mut slots, &invocation, &mut result_bytes, &mut input_bytes);
        assert_eq!(
            result_bytes,
            "EVAL_BRIDGE_LIMIT: concurrent result byte budget exceeded".len(),
            "limit-reply charge is retained while the deferred recipient has not acked"
        );
        // The deferred recipient consumes the limit reply while its charge is
        // still retained, before acknowledging it.
        assert_eq!(
            second_rx.try_recv().unwrap(),
            Err("EVAL_BRIDGE_LIMIT: concurrent result byte budget exceeded".into())
        );
        assert_eq!(
            result_bytes,
            "EVAL_BRIDGE_LIMIT: concurrent result byte budget exceeded".len(),
            "charge stays retained until the recipient acknowledges the reply"
        );
        assert_eq!(
            slots.len(),
            1,
            "unacknowledged slot still owns the queue before its ack"
        );
        // Explicit no-new-overflow check while waiting on the second ack:
        // a flush with no new completions must not report overflow again.
        assert!(
            !flush_js_bridge_replies(&mut slots, &invocation, &mut result_bytes, &mut input_bytes),
            "no new overflow signal while the deferred slot awaits its ack"
        );
        second_ack_tx.send(()).unwrap();
        flush_js_bridge_replies(&mut slots, &invocation, &mut result_bytes, &mut input_bytes);
        assert_eq!(
            result_bytes, 0,
            "prefix retirement releases every credit after ack"
        );
        assert!(
            slots.is_empty(),
            "prefix retirement empties the settled queue"
        );
    }

    #[test]
    fn mixed_success_and_error_results_fill_budget_without_retaining_overflow_body() {
        let invocation = judgment::Invocation::new(None, &json!({}), None).unwrap();
        let (first_ack_tx, first_ack_rx) = std::sync::mpsc::channel();
        let (second_ack_tx, second_ack_rx) = std::sync::mpsc::channel();
        let (first, first_rx) = reply_slot(
            1,
            JsBridgeOutcome::Plain(Ok("s".repeat(3 * 1024 * 1024))),
            Some(first_ack_rx),
        );
        let (second, second_rx) = reply_slot(
            2,
            JsBridgeOutcome::Plain(Err("e".repeat(1024 * 1024))),
            Some(second_ack_rx),
        );
        let (third_ack_tx, third_ack_rx) = std::sync::mpsc::channel();
        let (third, third_rx) = reply_slot(
            3,
            JsBridgeOutcome::Plain(Ok("overflow body".into())),
            Some(third_ack_rx),
        );
        let mut slots = std::collections::VecDeque::from([first, second, third]);
        for slot in &mut slots {
            slot.result_budgeted = true;
        }
        let mut result_bytes = 0;
        let mut input_bytes = 0;
        assert!(flush_js_bridge_replies(
            &mut slots,
            &invocation,
            &mut result_bytes,
            &mut input_bytes,
        ));
        assert_eq!(result_bytes, JS_MAX_RETAINED_BRIDGE_RESULTS);
        assert_eq!(first_rx.try_recv().unwrap().unwrap().len(), 3 * 1024 * 1024);
        assert_eq!(
            second_rx.try_recv().unwrap().unwrap_err().len(),
            1024 * 1024
        );
        assert!(third_rx.try_recv().is_err());
        first_ack_tx.send(()).unwrap();
        second_ack_tx.send(()).unwrap();
        flush_js_bridge_replies(&mut slots, &invocation, &mut result_bytes, &mut input_bytes);
        assert_eq!(
            result_bytes, 0,
            "first two bodies release their credits after ack"
        );
        // The ACK sweep and the subsequent limit-reply delivery are separate
        // flush passes, so the deferred charge is still unacknowledged here.
        flush_js_bridge_replies(&mut slots, &invocation, &mut result_bytes, &mut input_bytes);
        assert_eq!(
            result_bytes,
            "EVAL_BRIDGE_LIMIT: concurrent result byte budget exceeded".len(),
            "limit-reply charge is retained while the overflow recipient has not acked"
        );
        // The overflow recipient consumes the limit reply while its charge
        // is still retained, before acknowledging it.
        assert_eq!(
            third_rx.try_recv().unwrap(),
            Err("EVAL_BRIDGE_LIMIT: concurrent result byte budget exceeded".into())
        );
        assert_eq!(
            result_bytes,
            "EVAL_BRIDGE_LIMIT: concurrent result byte budget exceeded".len(),
            "charge stays retained until the overflow recipient acknowledges"
        );
        third_ack_tx.send(()).unwrap();
        flush_js_bridge_replies(&mut slots, &invocation, &mut result_bytes, &mut input_bytes);
        assert_eq!(
            result_bytes, 0,
            "prefix retirement releases every credit after ack"
        );
        assert!(
            slots.is_empty(),
            "prefix retirement empties the settled queue"
        );
    }

    #[test]
    fn reverse_completion_reserves_head_error_credit_at_full_budget() {
        let invocation = judgment::Invocation::new(None, &json!({}), None).unwrap();
        let (head_ack_tx, head_ack_rx) = std::sync::mpsc::channel();
        let (head, head_rx) = reply_slot(
            1,
            JsBridgeOutcome::Plain(Ok("head".into())),
            Some(head_ack_rx),
        );
        let mut head = head;
        head.outcome = None;
        let (later, later_rx) = reply_slot(
            2,
            JsBridgeOutcome::Plain(Ok("x".repeat(JS_MAX_RETAINED_BRIDGE_RESULTS))),
            None,
        );
        let mut slots = std::collections::VecDeque::from([head, later]);
        for slot in &mut slots {
            slot.result_budgeted = true;
        }
        let mut result_bytes = 0;
        let mut input_bytes = 0;
        assert!(flush_js_bridge_replies(
            &mut slots,
            &invocation,
            &mut result_bytes,
            &mut input_bytes
        ));
        assert!(
            head_rx.try_recv().is_err(),
            "unresolved head preserves input ordering"
        );
        assert!(
            later_rx.try_recv().is_err(),
            "full out-of-order body is dropped before retention"
        );
        assert_eq!(result_bytes, 0);
        assert_eq!(slots[0].error_reserve_bytes, JS_LIMIT_REPLY.len());
        slots[0].outcome = Some(JsBridgeOutcome::Plain(Ok("head".into())));
        assert!(!flush_js_bridge_replies(
            &mut slots,
            &invocation,
            &mut result_bytes,
            &mut input_bytes
        ));
        assert_eq!(head_rx.try_recv().unwrap(), Ok("head".into()));
        assert_eq!(later_rx.try_recv().unwrap(), Err(JS_LIMIT_REPLY.into()));
        assert_eq!(result_bytes, "head".len() + JS_LIMIT_REPLY.len());
        head_ack_tx.send(()).unwrap();
        flush_js_bridge_replies(&mut slots, &invocation, &mut result_bytes, &mut input_bytes);
        assert!(slots.is_empty());
        assert_eq!(result_bytes, 0);
    }

    #[test]
    fn oversized_head_uses_reserved_error_credit_after_reverse_completion() {
        let invocation = judgment::Invocation::new(None, &json!({}), None).unwrap();
        let (head, head_rx) = reply_slot(1, JsBridgeOutcome::Plain(Ok("pending".into())), None);
        let mut head = head;
        head.outcome = None;
        let (later, later_rx) = reply_slot(
            2,
            JsBridgeOutcome::Plain(Ok("x".repeat(JS_MAX_RETAINED_BRIDGE_RESULTS))),
            None,
        );
        let mut slots = std::collections::VecDeque::from([head, later]);
        for slot in &mut slots {
            slot.result_budgeted = true;
        }
        let mut result_bytes = 0;
        let mut input_bytes = 0;
        flush_js_bridge_replies(&mut slots, &invocation, &mut result_bytes, &mut input_bytes);
        assert_eq!(slots[0].error_reserve_bytes, JS_LIMIT_REPLY.len());
        // Recreate the actual reverse completion order: the later result is
        // already marked over budget while the earlier operation is pending.
        // Fixture transport modeling only: the completed head body is strictly
        // over the retained ceiling (ceiling + 1), so its projection cannot fit
        // and must be dropped in favor of the reserved limit-reply credit. The
        // exact-ceiling acceptance boundary is covered by the unchanged
        // single_exact_four_mib_result_keeps_credit_until_ack and
        // result_budget_accepts_exact_ceiling_and_defers_overflow_error_until_credit_returns
        // tests.
        slots[0].outcome = Some(JsBridgeOutcome::Plain(Ok(
            "x".repeat(JS_MAX_RETAINED_BRIDGE_RESULTS + 1)
        )));
        assert!(flush_js_bridge_replies(
            &mut slots,
            &invocation,
            &mut result_bytes,
            &mut input_bytes
        ));
        assert_eq!(head_rx.try_recv().unwrap(), Err(JS_LIMIT_REPLY.into()));
        assert_eq!(later_rx.try_recv().unwrap(), Err(JS_LIMIT_REPLY.into()));
    }

    #[test]
    fn disconnected_consumer_discards_unsent_credit_but_keeps_active_slot() {
        let invocation = judgment::Invocation::new(None, &json!({}), None).unwrap();
        let (_head_ack_tx, head_ack_rx) = std::sync::mpsc::channel();
        let (mut head, _head_rx) = reply_slot(
            1,
            JsBridgeOutcome::Plain(Ok("pending".into())),
            Some(head_ack_rx),
        );
        head.outcome = None;
        let (later_ack_tx, later_ack_rx) = std::sync::mpsc::channel();
        drop(later_ack_tx);
        let (mut later, _later_rx) = reply_slot(
            2,
            JsBridgeOutcome::Plain(Ok("x".repeat(JS_MAX_RETAINED_BRIDGE_RESULTS))),
            Some(later_ack_rx),
        );
        later.native_read = true;
        later.native_settled = false;
        let mut slots = std::collections::VecDeque::from([head, later]);
        for slot in &mut slots {
            slot.result_budgeted = true;
        }
        let mut result_bytes = 0;
        let mut input_bytes = 0;
        assert!(flush_js_bridge_replies(
            &mut slots,
            &invocation,
            &mut result_bytes,
            &mut input_bytes
        ));
        assert_eq!(
            result_bytes, 0,
            "discarded unsent body and its credit are released"
        );
        assert!(slots[1].delivery_discarded);
        assert!(
            slots[1].native_read,
            "disconnect does not retire active native work"
        );
        assert!(
            slots.iter().any(|slot| slot.id == 2),
            "active slot remains owned until settled"
        );
    }

    #[test]
    fn single_exact_four_mib_result_keeps_credit_until_ack() {
        let invocation = judgment::Invocation::new(None, &json!({}), None).unwrap();
        let (ack_tx, ack_rx) = std::sync::mpsc::channel();
        let (mut slot, receiver) = reply_slot(
            1,
            JsBridgeOutcome::Plain(Ok("x".repeat(JS_MAX_RETAINED_BRIDGE_RESULTS))),
            Some(ack_rx),
        );
        slot.result_budgeted = true;
        let mut slots = std::collections::VecDeque::from([slot]);
        let mut result_bytes = 0;
        let mut input_bytes = 0;
        assert!(!flush_js_bridge_replies(
            &mut slots,
            &invocation,
            &mut result_bytes,
            &mut input_bytes
        ));
        assert_eq!(
            receiver.try_recv().unwrap().unwrap().len(),
            JS_MAX_RETAINED_BRIDGE_RESULTS
        );
        assert_eq!(result_bytes, JS_MAX_RETAINED_BRIDGE_RESULTS);
        ack_tx.send(()).unwrap();
        flush_js_bridge_replies(&mut slots, &invocation, &mut result_bytes, &mut input_bytes);
        assert_eq!(result_bytes, 0);
        assert!(slots.is_empty());
    }

    #[test]
    fn mixed_refusal_claims_the_native_attempt_ledger_at_sixty_three() {
        let input = json!({"name":"read","args":{"path":"fixture"}});
        let input_bytes = serde_json::to_vec(&input).unwrap().len();
        let ledger = judgment::NativeReceiptLedger::default();
        for index in 0..63 {
            ledger
                .reserve(
                    "read".into(),
                    json!({"path":index}),
                    false,
                    Some("owner".into()),
                )
                .unwrap();
        }
        assert_eq!(ledger.len(), 63);
        let (reply, received) = std::sync::mpsc::channel();
        refuse_mixed_mode_call(
            js_kernel::JsBridgeRequest {
                tool: "__pi_tool_result".into(),
                input: input.clone(),
                input_valid: true,
                input_bytes,
                reply,
                delivery_ack: None,
            },
            &ledger,
            Some("owner"),
        );
        assert_eq!(
            received.try_recv().unwrap(),
            Err(JS_MIXED_MODE_REFUSAL.into())
        );
        assert_eq!(ledger.len(), 64);
        let receipts = ledger.snapshot();
        assert_eq!(receipts[63]["status"], "failed");
        let (reply, received_next) = std::sync::mpsc::channel();
        refuse_mixed_mode_call(
            js_kernel::JsBridgeRequest {
                tool: "__pi_tool_result".into(),
                input,
                input_valid: true,
                input_bytes,
                reply,
                delivery_ack: None,
            },
            &ledger,
            Some("owner"),
        );
        // The channel stays connected: unwrap the transport receive FIRST,
        // then assert the INNER application error. A transport disconnection
        // cannot substitute for the ledger refusal. At 64 existing attempts
        // the native ledger refuses with its own per-cell host-call limit,
        // not the concurrent result byte budget message.
        assert_eq!(
            received_next.try_recv().unwrap(),
            Err("EVAL_BRIDGE_LIMIT: at most 64 host tool calls per cell".into())
        );
        assert_eq!(ledger.len(), 64);
    }

    #[test]
    fn retained_error_projection_is_bounded_and_discard_releases_credit() {
        let invocation = judgment::Invocation::new(None, &json!({}), None).unwrap();
        let (discard_tx, discard_rx) = std::sync::mpsc::channel();
        let (mut slot, receiver) = reply_slot(
            1,
            JsBridgeOutcome::Plain(Err("e".repeat(JS_MAX_BRIDGE_ERROR_BYTES + 32))),
            Some(discard_rx),
        );
        slot.result_budgeted = true;
        let mut slots = std::collections::VecDeque::from([slot]);
        let mut result_bytes = 0;
        let mut input_bytes = 0;
        assert!(!flush_js_bridge_replies(
            &mut slots,
            &invocation,
            &mut result_bytes,
            &mut input_bytes,
        ));
        assert_eq!(
            receiver.try_recv().unwrap().unwrap_err().len(),
            JS_MAX_BRIDGE_ERROR_BYTES
        );
        assert_eq!(result_bytes, JS_MAX_BRIDGE_ERROR_BYTES);
        drop(discard_tx);
        flush_js_bridge_replies(&mut slots, &invocation, &mut result_bytes, &mut input_bytes);
        assert!(slots.is_empty());
        assert_eq!(result_bytes, 0);
    }

    #[test]
    fn disconnected_consumer_does_not_retire_active_native_read_credit() {
        let invocation = judgment::Invocation::new(None, &json!({}), None).unwrap();
        let (ack_tx, ack_rx) = std::sync::mpsc::channel();
        let (mut slot, reply_rx) =
            reply_slot(1, JsBridgeOutcome::Plain(Ok("late".into())), Some(ack_rx));
        slot.native_read = true;
        slot.native_settled = false;
        slot.outcome = None;
        slot.input_bytes = 17;
        let mut slots = std::collections::VecDeque::from([slot]);
        let mut result_bytes = 0;
        let mut input_bytes = 17;
        drop(ack_tx);
        drop(reply_rx);
        flush_js_bridge_replies(&mut slots, &invocation, &mut result_bytes, &mut input_bytes);
        assert_eq!(slots.len(), 1);
        assert_eq!(slots.iter().filter(|slot| slot.native_read).count(), 1);
        assert_eq!(
            input_bytes, 17,
            "consumer discard cannot release an active read"
        );

        slots[0].native_settled = true;
        slots[0].outcome = Some(JsBridgeOutcome::Plain(Ok("late".into())));
        flush_js_bridge_replies(&mut slots, &invocation, &mut result_bytes, &mut input_bytes);
        assert!(slots.is_empty());
        assert_eq!(input_bytes, 0);
    }

    fn python_available() -> bool {
        std::process::Command::new("python3")
            .arg("--version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    }

    fn run_cell_sync(tool: &EvalTool, code: &str) -> Result<ToolOutput> {
        let runtime = asupersync::runtime::RuntimeBuilder::new()
            .build()
            .expect("runtime build");
        runtime.block_on(tool.execute("t", json!({"code": code}), None))
    }

    fn output_text(output: &ToolOutput) -> &str {
        match &output.content[0] {
            // ubs:ignore test index — single-block output is the assertion
            ContentBlock::Text(text) => &text.text,
            other => panic!("unexpected block: {other:?}"), // ubs:ignore test assertion panic
        }
    }

    #[test]
    fn state_persists_across_cells_and_last_expression_returns() {
        if !python_available() {
            eprintln!("Skipping: python3 not available");
            return;
        }
        let dir = tempfile::tempdir().expect("tempdir");
        let tool = EvalTool::new(dir.path());
        let out = run_cell_sync(&tool, "x = 40 + 1").expect("cell 1");
        assert!(!out.is_error, "cell 1: {}", output_text(&out));
        let out = run_cell_sync(&tool, "x += 1\nx").expect("cell 2");
        assert!(!out.is_error);
        assert!(
            output_text(&out).contains("42"),
            "got: {}",
            output_text(&out)
        );
        // Imports persist too.
        let out = run_cell_sync(&tool, "import math").expect("cell 3");
        assert!(!out.is_error);
        let out = run_cell_sync(&tool, "int(math.sqrt(x * 0 + 49))").expect("cell 4");
        assert!(
            output_text(&out).contains('7'),
            "got: {}",
            output_text(&out)
        );
    }

    #[test]
    fn stdout_and_exceptions_are_captured() {
        if !python_available() {
            eprintln!("Skipping: python3 not available");
            return;
        }
        let dir = tempfile::tempdir().expect("tempdir");
        let tool = EvalTool::new(dir.path());
        let out = run_cell_sync(&tool, "print('hello-eval')").expect("print cell");
        assert!(output_text(&out).contains("hello-eval"));
        let out = run_cell_sync(&tool, "1 / 0").expect("exception cell returns output");
        assert!(out.is_error);
        assert!(output_text(&out).contains("ZeroDivisionError"));
        // The kernel survives an exception: state still works.
        let out = run_cell_sync(&tool, "'alive'").expect("after exception");
        assert!(!out.is_error);
        assert!(output_text(&out).contains("alive"));
    }

    #[test]
    fn session_end_kills_kernel_tree_no_orphans() {
        if !python_available() {
            eprintln!("Skipping: python3 not available");
            return;
        }
        let dir = tempfile::tempdir().expect("tempdir");
        let pids: [u32; 2] = {
            let tool = EvalTool::new(dir.path());
            let out = run_cell_sync(
                &tool,
                "import os, sys, subprocess\nchild = subprocess.Popen([sys.executable, '-c', 'import time; time.sleep(30)'])",
            )
            .expect("spawn cell");
            assert!(!out.is_error, "cell: {}", output_text(&out));
            let out = run_cell_sync(&tool, "[os.getpid(), child.pid]").expect("pid cell");
            serde_json::from_str(output_text(&out).trim()).expect("kernel and descendant PIDs")
            // tool (and its kernel) drop here
        };
        // Probe the exact processes through the same portable API on Windows
        // and Unix. No external sleep/pgrep or Linux-only /proc oracle.
        for (index, pid) in pids.into_iter().enumerate() {
            let pid = sysinfo::Pid::from_u32(pid);
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                let mut system = sysinfo::System::new();
                system.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[pid]), true);
                if system.process(pid).is_none_or(|process| {
                    index != 0 && cfg!(unix) && process.status() == sysinfo::ProcessStatus::Zombie
                }) {
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "kernel-owned process {pid} survived session end"
                );
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }

    #[test]
    fn kernel_crash_reports_state_loss_and_restarts() {
        if !python_available() {
            eprintln!("Skipping: python3 not available");
            return;
        }
        let dir = tempfile::tempdir().expect("tempdir");
        let tool = EvalTool::new(dir.path());
        let out = run_cell_sync(&tool, "y = 7").expect("seed");
        assert!(!out.is_error);
        let err = run_cell_sync(&tool, "import os\nos._exit(3)").expect_err("crash");
        assert!(err.to_string().contains("EVAL_KERNEL_CRASH"), "err: {err}");
        // Next cell auto-restarts with fresh state: y is gone.
        let out = run_cell_sync(&tool, "'y' in dir()").expect("restarted");
        assert!(
            output_text(&out).contains("False"),
            "state leaked: {}",
            output_text(&out)
        );
    }

    #[test]
    fn bridge_read_returns_file_content_and_denies_unknown_tools() {
        if !python_available() {
            eprintln!("Skipping: python3 not available");
            return;
        }
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("data.txt"), "bridge-payload-77\n").expect("write fixture");
        let tool = EvalTool::new(dir.path());
        // tool.read from INSIDE Python returns the file content.
        let out = run_cell_sync(
            &tool,
            "content = tool.read('data.txt')\n'bridge-payload-77' in content",
        )
        .expect("bridge read");
        assert!(!out.is_error, "bridge read failed: {}", output_text(&out));
        assert!(
            output_text(&out).contains("True"),
            "got: {}",
            output_text(&out)
        );
        // Off-whitelist tools are denied host-side with the named taxonomy —
        // probed via the bridge internals (cells cannot spoof the bridge by
        // printing: cell stdout is captured, only the real stdout reaches
        // the host).
        let probe = concat!(
            "bridge = tool.read.__globals__['_bridge_call']\n",
            "try:\n",
            "    bridge('bash', {'command': 'true'})\n",
            "    verdict = 'allowed'\n",
            "except Exception as e:\n",
            "    verdict = str(e)\n",
            "verdict",
        );
        let out = run_cell_sync(&tool, probe).expect("denial probe");
        assert!(
            output_text(&out).contains("EVAL_BRIDGE_DENIED"),
            "bash escaped the whitelist: {}",
            output_text(&out)
        );
    }

    #[test]
    fn bridge_denies_paths_outside_workspace_like_direct_reads() {
        if !python_available() {
            eprintln!("Skipping: python3 not available");
            return;
        }
        let dir = tempfile::tempdir().expect("tempdir");
        let tool = EvalTool::new(dir.path());
        // A path-escape read through the bridge must fail the same way a
        // direct ReadTool call would (same implementation = same policy).
        let out = run_cell_sync(
            &tool,
            "try:\n    tool.read('../../../../etc/hosts')\n    verdict = 'allowed'\nexcept Exception as e:\n    verdict = 'denied: ' + str(e)[:60]\nverdict",
        )
        .expect("escape probe");
        let text = output_text(&out);
        // ReadTool resolves relative paths against cwd; traversal outside is
        // permitted only if the direct tool permits it — assert parity by
        // running the direct tool and comparing verdicts.
        let runtime = asupersync::runtime::RuntimeBuilder::new()
            .build()
            .expect("runtime build");
        let direct = runtime.block_on(crate::tools::ReadTool::new(dir.path()).execute(
            "t",
            json!({"path": "../../../../etc/hosts"}),
            None,
        ));
        let direct_allowed = direct.is_ok_and(|o| !o.is_error);
        let bridge_allowed = text.contains("allowed");
        assert_eq!(
            bridge_allowed, direct_allowed,
            "bridge/direct policy divergence: bridge={text}"
        );
    }

    fn run_js_cell_sync(tool: &EvalTool, code: &str) -> Result<ToolOutput> {
        let runtime = asupersync::runtime::RuntimeBuilder::new()
            .build()
            .expect("runtime build");
        runtime.block_on(tool.execute("t", json!({"code": code, "kernel": "js"}), None))
    }

    #[test]
    fn js_state_persists_and_top_level_await_works() {
        let dir = tempfile::tempdir().expect("tempdir");
        let tool = EvalTool::new(dir.path());
        let out = run_js_cell_sync(&tool, "const base = 40; let acc = base;").expect("cell 1");
        assert!(!out.is_error, "cell 1: {}", output_text(&out));
        let out = run_js_cell_sync(&tool, "acc += 2; acc").expect("cell 2");
        assert!(
            output_text(&out).contains("42"),
            "got: {}",
            output_text(&out)
        );
        // Top-level await settles via the job pump.
        let out = run_js_cell_sync(&tool, "await Promise.resolve(base + acc)").expect("await cell");
        assert!(!out.is_error, "await: {}", output_text(&out));
        assert!(
            output_text(&out).contains("82"),
            "got: {}",
            output_text(&out)
        );
    }

    #[test]
    fn js_console_capture_and_exception_survival() {
        let dir = tempfile::tempdir().expect("tempdir");
        let tool = EvalTool::new(dir.path());
        let out = run_js_cell_sync(&tool, "console.log('js-hello', 1 + 1); 'done'")
            .expect("console cell");
        assert!(
            output_text(&out).contains("js-hello 2"),
            "got: {}",
            output_text(&out)
        );
        let out = run_js_cell_sync(&tool, "throw new Error('boom-js')").expect("throw cell");
        assert!(out.is_error);
        assert!(output_text(&out).contains("boom-js"));
        // Kernel (and state) survive the exception.
        let out = run_js_cell_sync(&tool, "globalThis.z = 9; z").expect("after throw");
        assert!(!out.is_error);
        assert!(output_text(&out).contains('9'));
    }

    #[test]
    fn js_bridge_read_and_whitelist_denial() {
        let dir = tempfile::tempdir().expect("tempdir");
        let tool = EvalTool::new(dir.path());
        std::fs::write(dir.path().join("data.txt"), "js-bridge-payload-88\n")
            .expect("write fixture");
        let out = run_js_cell_sync(
            &tool,
            "const c = tool.read('data.txt'); c.includes('js-bridge-payload-88')",
        )
        .expect("bridge read");
        assert!(!out.is_error, "bridge: {}", output_text(&out));
        assert!(
            output_text(&out).contains("true"),
            "got: {}",
            output_text(&out)
        );
        let out = run_js_cell_sync(
            &tool,
            "try { __pi_bridge('bash', '{}'); 'allowed' } catch (e) { String(e) }",
        )
        .expect("denial probe");
        assert!(
            output_text(&out).contains("EVAL_BRIDGE_DENIED"),
            "bash escaped: {}",
            output_text(&out)
        );
    }

    #[test]
    fn js_infinite_loop_times_out_and_discards_kernel_state() {
        let dir = tempfile::tempdir().expect("tempdir");
        let tool = EvalTool::new(dir.path());
        let out = run_js_cell_sync(&tool, "globalThis.keep = 5").expect("seed");
        assert!(!out.is_error);
        let runtime = asupersync::runtime::RuntimeBuilder::new()
            .build()
            .expect("runtime build");
        let out = runtime
            .block_on(tool.execute(
                "t",
                json!({"code": "for(;;){}", "kernel": "js", "timeout_secs": 2}),
                None,
            ))
            .expect("interrupted cell returns");
        assert!(out.is_error, "loop should abort: {}", output_text(&out));
        // Timed-out realms are retired so old async continuations cannot
        // execute under another cell's deadline (the async-host contract).
        assert!(output_text(&out).contains("EVAL_STATE_RESET"));
        let out = run_js_cell_sync(&tool, "typeof keep").expect("post-timeout");
        assert!(!out.is_error, "kernel died: {}", output_text(&out));
        assert!(
            output_text(&out).contains("undefined"),
            "timed-out state leaked: {}",
            output_text(&out)
        );
    }

    #[test]
    fn missing_python_is_named_error() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut tool = EvalTool::new(dir.path());
        tool.python_path = "/nonexistent/python-binary".into();
        let err = run_cell_sync(&tool, "1").expect_err("should fail");
        assert!(err.to_string().contains("EVAL_PY_MISSING"), "err: {err}");
    }

    #[test]
    fn cell_timeout_is_named_and_bounded() {
        if !python_available() {
            eprintln!("Skipping: python3 not available");
            return;
        }
        let dir = tempfile::tempdir().expect("tempdir");
        let tool = EvalTool::new(dir.path());
        let runtime = asupersync::runtime::RuntimeBuilder::new()
            .build()
            .expect("runtime build");
        let started = Instant::now();
        let err = runtime
            .block_on(tool.execute(
                "t",
                json!({"code": "import time\ntime.sleep(60)", "timeout_secs": 2}),
                None,
            ))
            .expect_err("timeout");
        assert!(err.to_string().contains("EVAL_TIMEOUT"), "err: {err}");
        assert!(started.elapsed() < Duration::from_secs(20), "took too long");
    }
}
