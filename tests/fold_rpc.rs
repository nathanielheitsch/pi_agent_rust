#![allow(clippy::similar_names)]
// Integration tests are separate crates, so src/lib.rs's `recursion_limit`
// does not reach here; asupersync nests its runtime future types deeply
// enough that proving `Send` exceeds the default 128.
#![recursion_limit = "256"]
#![allow(clippy::too_many_lines)]
#![allow(clippy::large_stack_frames)]

//! End-to-end RPC coverage for lossless context folding (bd-wbg2d).
//!
//! Every assertion reads an *observable*: an RPC response or event frame, the
//! message array a provider request actually received, `get_session_stats`
//! counts projected from the live session, or bytes of the durable session
//! file. Nothing asserts a private helper's return value.
//!
//! Fixtures are authored through the public session API, persisted with
//! `Session::save`, then re-opened through `Session::new` — the production
//! CLI/config entry point — so the session format version comes from
//! `compaction.policy` rather than a hand-written header. A provider stub that
//! replays one fixed assistant turn answers every request, so no credential or
//! network access is involved.
//!
//! No environment scrubbing happens here, because every env-sensitive input is
//! passed explicitly: `--session`, `--session-dir`, and `--session-durability`
//! are CLI arguments (which take precedence over their `PI_*` env bindings in
//! `resolve_autosave_durability_mode`), and the `Config` is constructed rather
//! than loaded, so `PI_CODING_AGENT_DIR`/`PI_SESSIONS_DIR` never participate.

mod common;

use clap::Parser;
use common::TestHarness;
use futures::StreamExt;
use pi::agent::{Agent, AgentConfig, AgentSession};
use pi::auth::AuthStorage;
use pi::cli::Cli;
use pi::compaction::{ReductionPolicy, ResolvedCompactionSettings};
use pi::config::{CompactionSettings, Config};
use pi::model::{
    AssistantMessage, ContentBlock, Cost, StopReason, TextContent, ToolCall, ToolResultMessage,
    Usage, UserContent, UserMessage,
};
use pi::models::ModelEntry;
use pi::provider::{Context, InputType, Model, ModelCost, Provider, StreamEvent, StreamOptions};
use pi::resources::ResourceLoader;
use pi::rpc::{RpcOptions, RpcScopedModel, run};
use pi::session::{SESSION_VERSION, Session};
use pi::tools::ToolRegistry;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Session format version that admits `context_fold` entries.
const FOLD_VERSION: u8 = 4;
/// Text `context_fold::placeholder` puts in the projected prefix.
const FOLD_MARKER: &str = "Context folded losslessly";

const FOLD_WAIT: Duration = Duration::from_secs(180);
const IDLE_POLL_LIMIT: usize = 900;
/// Slow first turn, used only by the busy-guard case.
const BUSY_TURN_DELAY: Duration = Duration::from_secs(3);

/// Retention budget for the fold cases. Each seeded message estimates ~200
/// tokens, so a 120-token keep-recent budget always puts the boundary on the
/// second authored user turn and archives exactly the first turn.
const KEEP_RECENT_TOKENS: u32 = 120;

/// Ordinary compaction is threshold-gated on `window - reserve`, and the RPC
/// path builds its settings with `..Default::default()`, i.e. a 128_000-token
/// window. This reserve puts the threshold at 10 tokens so the gate opens
/// deterministically without depending on the estimator's precision.
const ORDINARY_RESERVE_TOKENS: u32 = 127_990;
/// Retention budget for the ordinary case. It lands the cut on the third
/// authored user turn, so the cut is a clean turn start and the summary needs
/// exactly one provider request.
const ORDINARY_KEEP_RECENT_TOKENS: u32 = 450;

/// Marker text the deterministic summarizer returns; no fold can produce it.
const ORDINARY_SUMMARY_MARKER: &str = "ORDINARY-COMPACT-PROVED";

// ---------------------------------------------------------------------------
// Providers
// ---------------------------------------------------------------------------

/// Answers every request with one fixed assistant turn and records the exact
/// message array each provider request carried — the only surface that shows
/// what the model would actually receive after a fold or an unfold.
///
/// `delay_first_turns` makes the first N turns slow, which is how the
/// busy-guard assertion catches the agent mid-turn without blocking the test.
struct ProjectionReplayProvider {
    model_id: &'static str,
    reply: &'static str,
    requests: Mutex<Vec<String>>,
    delay_first_turns: usize,
}

impl ProjectionReplayProvider {
    fn new(model_id: &'static str, reply: &'static str) -> Self {
        Self {
            model_id,
            reply,
            requests: Mutex::new(Vec::new()),
            delay_first_turns: 0,
        }
    }

    fn slow_first_turns(&mut self, turns: usize) -> &mut Self {
        self.delay_first_turns = turns;
        self
    }

    fn assistant(&self, text: &str) -> AssistantMessage {
        AssistantMessage {
            content: if text.is_empty() {
                Vec::new()
            } else {
                vec![ContentBlock::Text(TextContent::new(text))]
            },
            api: self.model_id.to_string(),
            provider: self.model_id.to_string(),
            model: self.model_id.to_string(),
            usage: Usage::default(),
            stop_reason: StopReason::Stop,
            stop_details: None,
            error_message: None,
            timestamp: 1_700_000_000_000,
        }
    }

    /// Serialized message arrays, in request order.
    fn captured(&self) -> Vec<String> {
        self.requests
            .lock()
            .expect("lock provider request capture")
            .clone()
    }

    /// The message array of the most recent provider request.
    fn last_capture(&self) -> Vec<Value> {
        let captured = self.captured();
        let line = captured
            .last()
            .unwrap_or_else(|| panic!("no provider request was captured"));
        serde_json::from_str(line).unwrap_or_else(|err| panic!("parse captured context: {err}"))
    }
}

#[async_trait::async_trait]
impl Provider for ProjectionReplayProvider {
    fn name(&self) -> &'static str {
        "fold-replay"
    }

    fn api(&self) -> &'static str {
        "fold-replay"
    }

    fn model_id(&self) -> &str {
        self.model_id
    }

    async fn stream(
        &self,
        context: &Context<'_>,
        _options: &StreamOptions,
    ) -> pi::error::Result<
        std::pin::Pin<Box<dyn futures::Stream<Item = pi::error::Result<StreamEvent>> + Send>>,
    > {
        let captured = serde_json::to_string(&context.messages)
            .unwrap_or_else(|err| panic!("serialize captured provider context: {err}"));
        let turn = {
            let mut requests = self.requests.lock().expect("lock provider request capture");
            requests.push(captured);
            requests.len()
        };
        let delay = if turn <= self.delay_first_turns {
            BUSY_TURN_DELAY
        } else {
            Duration::ZERO
        };

        let partial = self.assistant("");
        let done = self.assistant(self.reply);
        let start = futures::stream::once(async move { Ok(StreamEvent::Start { partial }) });
        let finish = futures::stream::once(async move {
            if !delay.is_zero() {
                asupersync::time::sleep(asupersync::time::wall_now(), delay).await;
            }
            Ok(StreamEvent::Done {
                reason: StopReason::Stop,
                message: done,
            })
        });
        Ok(Box::pin(start.chain(finish)))
    }
}

/// Deterministic summarizer for the ordinary (non-fold) compaction path, and a
/// plain replay reply for ordinary prompts. Counting requests is how the
/// ordinary-compaction case proves a summary request was made — and only one.
struct CannedSummaryProvider {
    model_id: &'static str,
    reply: &'static str,
    summary: &'static str,
    calls: Arc<AtomicUsize>,
}

impl CannedSummaryProvider {
    fn assistant(&self, text: &str) -> AssistantMessage {
        AssistantMessage {
            content: vec![ContentBlock::Text(TextContent::new(text))],
            api: self.model_id.to_string(),
            provider: self.model_id.to_string(),
            model: self.model_id.to_string(),
            usage: Usage::default(),
            stop_reason: StopReason::Stop,
            stop_details: None,
            error_message: None,
            timestamp: 1_700_000_000_000,
        }
    }
}

#[async_trait::async_trait]
impl Provider for CannedSummaryProvider {
    fn name(&self) -> &'static str {
        "fold-summary-replay"
    }

    fn api(&self) -> &'static str {
        "fold-summary-replay"
    }

    fn model_id(&self) -> &str {
        self.model_id
    }

    async fn stream(
        &self,
        context: &Context<'_>,
        _options: &StreamOptions,
    ) -> pi::error::Result<
        std::pin::Pin<Box<dyn futures::Stream<Item = pi::error::Result<StreamEvent>> + Send>>,
    > {
        let calls = self.calls.fetch_add(1, Ordering::SeqCst);
        // A summarization request carries exactly one user message built from
        // the `<conversation>` prompt; a turn request carries the transcript.
        let is_summary_request = context.messages.len() == 1;
        let reply = if is_summary_request {
            self.summary
        } else {
            self.reply
        };
        let partial = self.assistant("");
        let done = self.assistant(reply);
        let _ = calls;
        let start = futures::stream::once(async move { Ok(StreamEvent::Start { partial }) });
        let finish = futures::stream::once(async move {
            Ok(StreamEvent::Done {
                reason: StopReason::Stop,
                message: done,
            })
        });
        Ok(Box::pin(start.chain(finish)))
    }
}

// ---------------------------------------------------------------------------
// Construction helpers
// ---------------------------------------------------------------------------

fn fold_config(policy: Option<ReductionPolicy>) -> Config {
    Config {
        compaction: Some(CompactionSettings {
            enabled: Some(true),
            policy,
            reserve_tokens: None,
            keep_recent_tokens: None,
            mode: None,
            ..Default::default()
        }),
        ..Config::default()
    }
}

/// Catalog entry for the replay provider. `api` is an OpenAI-compatible wire
/// name so provider construction succeeds if a session transition ever
/// rebuilds a provider from the header; no request is ever sent to `base_url`.
/// `input` declares images so an image-bearing prompt is not silently filtered
/// out before it can reach the fold's media refusal.
fn replay_model_entry(id: &str) -> ModelEntry {
    ModelEntry {
        model: Model {
            id: id.to_string(),
            name: id.to_string(),
            api: "openai-completions".to_string(),
            provider: id.to_string(),
            base_url: "http://127.0.0.1:9/v1".to_string(),
            reasoning: false,
            input: vec![InputType::Text, InputType::Image],
            cost: ModelCost {
                input: 3.0,
                output: 15.0,
                cache_read: 0.3,
                cache_write: 3.75,
            },
            context_window: 200_000,
            max_tokens: 1_024,
            headers: HashMap::new(),
        },
        api_key: None,
        headers: HashMap::new(),
        auth_header: false,
        compat: None,
        oauth_config: None,
    }
}

fn build_agent_session(
    session: Session,
    provider: Arc<dyn Provider>,
    cwd: &Path,
    save_enabled: bool,
) -> AgentSession {
    let tools = ToolRegistry::new(&[], cwd, None);
    let agent = Agent::new(provider, tools, AgentConfig::default());
    let session = Arc::new(asupersync::sync::Mutex::new(session));
    // Auto-compaction is disabled here; every reduction under test is the one
    // the RPC client asks for explicitly.
    AgentSession::new(
        agent,
        session,
        save_enabled,
        ResolvedCompactionSettings {
            enabled: false,
            ..ResolvedCompactionSettings::default()
        },
    )
}

fn build_options(
    handle: &asupersync::runtime::RuntimeHandle,
    auth_path: PathBuf,
    config: Config,
    working_directory: PathBuf,
    available_models: Vec<ModelEntry>,
) -> RpcOptions {
    let auth = AuthStorage::load(auth_path).expect("load auth storage");
    RpcOptions {
        config,
        working_directory: Some(working_directory),
        resources: ResourceLoader::empty(false),
        available_models,
        scoped_models: Vec::<RpcScopedModel>::new(),
        // Session installs verify credentials exist for the session's model
        // before the RPC loop adopts it; the mock providers never read the key.
        cli_api_key: Some("fold-test-key".to_string()),
        auth,
        runtime_handle: handle.clone(),
        ask_tool: None,
    }
}

fn rpc_output_channel() -> (std::sync::mpsc::SyncSender<String>, Receiver<String>) {
    std::sync::mpsc::sync_channel::<String>(1024)
}

fn build_runtime() -> asupersync::runtime::Runtime {
    asupersync::runtime::RuntimeBuilder::multi_thread()
        .worker_threads(1)
        .blocking_threads(1, 4)
        .enable_parking(false)
        .thread_stack_size(common::WORKER_STACK_BYTES)
        .build()
        .expect("build fold rpc test runtime")
}

/// The CLI both fixture paths share: an explicit session file inside an
/// explicit session root, with strict durability so a refused fold cannot leave
/// a partially-written file behind.
fn session_cli(session_file: &Path, sessions_root: &Path) -> Cli {
    let session_arg = session_file.display().to_string();
    let root_arg = sessions_root.display().to_string();
    Cli::parse_from([
        "pi",
        "--session",
        session_arg.as_str(),
        "--session-dir",
        root_arg.as_str(),
        "--session-durability",
        "strict",
    ])
}

/// Author a session through the production creation entry point, fill it with
/// `turns` deterministic user/assistant-tool-call/tool-result turns, and write
/// it durably. Returns the session plus the entry IDs it created, in append
/// order (three per turn).
async fn seed_session(
    sessions_root: PathBuf,
    project_dir: PathBuf,
    session_name: String,
    config: Config,
    provider_id: String,
    turns: usize,
) -> (Session, Vec<String>) {
    let session_file = sessions_root.join(&session_name);
    let mut session = Session::new(&session_cli(&session_file, &sessions_root), &config)
        .await
        .expect("create session through Session::new");
    session.header.cwd = project_dir.display().to_string();
    // The header names the replay provider, so RPC's model selection resolves
    // the stub in `available_models` as already-active instead of switching to
    // a real provider it cannot reach.
    session.header.provider = Some(provider_id.clone());
    session.header.model_id = Some(provider_id);
    session.header.thinking_level = Some("off".to_string());

    let mut ids = Vec::with_capacity(turns * 3);
    for index in 0..turns {
        ids.extend(append_authored_turn(&mut session, index));
    }

    session
        .save()
        .await
        .unwrap_or_else(|err| panic!("persist the fixture session: {err}"));
    assert_eq!(
        session.path.as_deref(),
        Some(session_file.as_path()),
        "the fixture session must be bound to the requested file"
    );
    (session, ids)
}

/// Open an already-saved session through the same production entry point.
async fn open_session(sessions_root: PathBuf, session_name: String, config: Config) -> Session {
    let session_file = sessions_root.join(&session_name);
    Session::new(&session_cli(&session_file, &sessions_root), &config)
        .await
        .unwrap_or_else(|err| panic!("open saved session through Session::new: {err}"))
}

// ---------------------------------------------------------------------------
// Transcript fixture
// ---------------------------------------------------------------------------

fn filler_words(count: usize) -> String {
    "context filler token ".repeat(count)
}

fn turn_text(index: usize) -> String {
    format!("authored turn {index} {}", filler_words(40))
}

fn tool_call_arguments(index: usize) -> Value {
    json!({ "path": format!("src/turn_{index}.rs"), "note": filler_words(30) })
}

fn base_timestamp(index: usize) -> i64 {
    1_700_000_000_000 + i64::try_from(index).unwrap_or(0)
}

/// One authored user turn plus a completed tool-call/tool-result pair, appended
/// through the public session API. Non-zero assistant usage is deliberate: it
/// is what makes the ordinary compaction threshold deterministic.
fn append_authored_turn(session: &mut Session, index: usize) -> Vec<String> {
    let timestamp = base_timestamp(index * 10);
    let user_id = session.append_model_message(pi::model::Message::User(UserMessage {
        content: UserContent::Text(turn_text(index)),
        timestamp,
    }));

    let call_id = format!("foldcall{index}");
    let assistant_id =
        session.append_model_message(pi::model::Message::Assistant(Arc::new(AssistantMessage {
            content: vec![ContentBlock::ToolCall(ToolCall {
                id: call_id.clone(),
                name: "read".to_string(),
                arguments: tool_call_arguments(index),
                thought_signature: None,
            })],
            api: "fold-replay".to_string(),
            provider: "fold-replay".to_string(),
            model: "fold-replay".to_string(),
            usage: Usage {
                input: 1_000,
                output: 20,
                cache_read: 0,
                cache_write: 0,
                total_tokens: 1_020,
                cost: Cost::default(),
            },
            stop_reason: StopReason::ToolUse,
            stop_details: None,
            error_message: None,
            timestamp,
        })));

    let result_id = session.append_model_message(pi::model::Message::ToolResult(Arc::new(
        ToolResultMessage {
            tool_call_id: call_id,
            tool_name: "read".to_string(),
            content: vec![ContentBlock::Text(TextContent::new(format!(
                "tool payload {index} {}",
                filler_words(40)
            )))],
            details: Some(json!({ "lines": 12, "note": filler_words(20) })),
            is_error: false,
            timestamp: timestamp + 1,
        },
    )));

    vec![user_id, assistant_id, result_id]
}

// ---------------------------------------------------------------------------
// Durable-file inspection
// ---------------------------------------------------------------------------

fn read_file(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|err| panic!("read {}: {err}", path.display()))
}

fn jsonl_values(path: &Path) -> Vec<Value> {
    read_file(path)
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            serde_json::from_str::<Value>(line)
                .unwrap_or_else(|err| panic!("parse JSONL line {}: {err}", path.display()))
        })
        .collect()
}

fn header_version_of(path: &Path) -> Option<u64> {
    jsonl_values(path)
        .first()
        .and_then(|header| header.get("version").and_then(Value::as_u64))
}

fn rows_of_type(path: &Path, entry_type: &str) -> Vec<Value> {
    jsonl_values(path)
        .into_iter()
        .skip(1)
        .filter(|entry| entry.get("type").and_then(Value::as_str) == Some(entry_type))
        .collect()
}

fn message_rows(path: &Path) -> Vec<Value> {
    rows_of_type(path, "message")
}

fn fold_rows(path: &Path) -> Vec<Value> {
    rows_of_type(path, "context_fold")
}

fn compaction_rows(path: &Path) -> Vec<Value> {
    rows_of_type(path, "compaction")
}

// ---------------------------------------------------------------------------
// RPC driving
// ---------------------------------------------------------------------------

// Keep the blocking mutex guard inside synchronous code: only owned lines
// cross the caller's await points.
fn drain_rpc_output(out_rx: &Mutex<Receiver<String>>) -> Vec<String> {
    let Ok(rx) = out_rx.lock() else {
        panic!("RPC output receiver mutex poisoned");
    };
    rx.try_iter().collect()
}

async fn recv_raw_line(out_rx: &Arc<Mutex<Receiver<String>>>, label: &str) -> String {
    let start = Instant::now();
    let mut disconnected = false;
    while start.elapsed() <= FOLD_WAIT {
        let received = {
            let rx = out_rx.lock().expect("lock rpc output receiver");
            rx.try_recv()
        };
        match received {
            Ok(line) => return line,
            Err(TryRecvError::Disconnected) => {
                disconnected = true;
                break;
            }
            Err(TryRecvError::Empty) => {}
        }
        asupersync::time::sleep(asupersync::time::wall_now(), Duration::from_millis(5)).await;
    }
    let reason = if disconnected {
        "output channel disconnected"
    } else {
        "timed out waiting for output"
    };
    panic!("{label}: {reason}");
}

fn parse_frame(line: &str) -> Value {
    serde_json::from_str(line.trim()).unwrap_or_else(|err| panic!("parse RPC frame: {err}\n{line}"))
}

fn frame_command(value: &Value) -> Option<&str> {
    value.get("command").and_then(Value::as_str)
}

fn is_response(value: &Value) -> bool {
    value.get("type").and_then(Value::as_str) == Some("response")
}

fn data_field<'a>(resp: &'a Value, key: &str) -> Option<&'a Value> {
    resp.get("data")
        .and_then(Value::as_object)
        .and_then(|data| data.get(key))
}

fn require_data_str<'a>(resp: &'a Value, key: &str, label: &str) -> &'a str {
    data_field(resp, key)
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("{label}: missing string data field {key} in {resp}"))
}

fn require_data_u64(resp: &Value, key: &str, label: &str) -> u64 {
    data_field(resp, key)
        .and_then(Value::as_u64)
        .unwrap_or_else(|| panic!("{label}: missing u64 data field {key} in {resp}"))
}

fn assert_ok(resp: &Value, command: &str) {
    assert_eq!(resp["type"], "response", "response type for {command}");
    assert_eq!(resp["command"], command);
    assert_eq!(resp["success"], true, "success for {command}: {resp}");
}

fn assert_err(resp: &Value, command: &str) {
    assert_eq!(resp["type"], "response", "response type for {command}");
    assert_eq!(resp["command"], command);
    assert_eq!(
        resp["success"], false,
        "expected an error for {command}: {resp}"
    );
}

fn error_text(resp: &Value) -> String {
    resp.get("error")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

/// Send one command and return *its* response, retaining every raw frame the
/// server emitted meanwhile (events, and acknowledgements of previously issued
/// commands) in `emitted`. Commands are answered in order, but an in-flight
/// turn's acknowledgement can still be queued ahead of the next response, so
/// matching is on `command`, not "first response".
async fn request(
    in_tx: &asupersync::channel::mpsc::Sender<String>,
    out_rx: &Arc<Mutex<Receiver<String>>>,
    emitted: &mut Vec<String>,
    payload: Value,
    command: &str,
    label: &str,
) -> Value {
    let cx = asupersync::Cx::for_testing();
    in_tx
        .send(&cx, payload.to_string())
        .await
        .unwrap_or_else(|_| panic!("send {label}"));
    loop {
        let line = recv_raw_line(out_rx, label).await;
        let value = parse_frame(&line);
        emitted.push(line);
        if is_response(&value) && frame_command(&value) == Some(command) {
            return value;
        }
    }
}

/// Read frames until the turn reports non-streaming, keeping every frame.
async fn wait_until_idle(
    in_tx: &asupersync::channel::mpsc::Sender<String>,
    out_rx: &Arc<Mutex<Receiver<String>>>,
    emitted: &mut Vec<String>,
) {
    let mut settled = false;
    for attempt in 0..IDLE_POLL_LIMIT {
        let resp = request(
            in_tx,
            out_rx,
            emitted,
            json!({ "id": format!("idle-{attempt}"), "type": "get_state" }),
            "get_state",
            "get_state(idle)",
        )
        .await;
        assert_ok(&resp, "get_state");
        if data_field(&resp, "isStreaming").and_then(Value::as_bool) == Some(false) {
            settled = true;
            break;
        }
        asupersync::time::sleep(asupersync::time::wall_now(), Duration::from_millis(10)).await;
    }
    assert!(settled, "RPC session never returned to idle after a prompt");
}

/// Author a plain-text turn through RPC and wait for it to finish.
async fn prompt(
    in_tx: &asupersync::channel::mpsc::Sender<String>,
    out_rx: &Arc<Mutex<Receiver<String>>>,
    emitted: &mut Vec<String>,
    id: &str,
    message: &str,
) {
    let resp = request(
        in_tx,
        out_rx,
        emitted,
        json!({ "id": id, "type": "prompt", "message": message }),
        "prompt",
        "prompt(start)",
    )
    .await;
    assert_ok(&resp, "prompt");
    wait_until_idle(in_tx, out_rx, emitted).await;
}

/// Author a structured-content turn (text plus an attachment) through RPC.
async fn prompt_with_content(
    in_tx: &asupersync::channel::mpsc::Sender<String>,
    out_rx: &Arc<Mutex<Receiver<String>>>,
    emitted: &mut Vec<String>,
    id: &str,
    content: Vec<Value>,
) {
    let resp = request(
        in_tx,
        out_rx,
        emitted,
        json!({ "id": id, "type": "prompt", "content": content }),
        "prompt",
        "prompt(structured content)",
    )
    .await;
    assert_ok(&resp, "prompt");
    wait_until_idle(in_tx, out_rx, emitted).await;
}

/// Send one command without waiting for the turn it starts to finish.
async fn send_only(in_tx: &asupersync::channel::mpsc::Sender<String>, payload: Value, label: &str) {
    let cx = asupersync::Cx::for_testing();
    in_tx
        .send(&cx, payload.to_string())
        .await
        .unwrap_or_else(|_| panic!("send {label}"));
}

async fn get_state(
    in_tx: &asupersync::channel::mpsc::Sender<String>,
    out_rx: &Arc<Mutex<Receiver<String>>>,
    emitted: &mut Vec<String>,
) -> Value {
    let resp = request(
        in_tx,
        out_rx,
        emitted,
        json!({ "id": "state", "type": "get_state" }),
        "get_state",
        "get_state",
    )
    .await;
    assert_ok(&resp, "get_state");
    resp
}

async fn session_stats(
    in_tx: &asupersync::channel::mpsc::Sender<String>,
    out_rx: &Arc<Mutex<Receiver<String>>>,
    emitted: &mut Vec<String>,
) -> Value {
    let resp = request(
        in_tx,
        out_rx,
        emitted,
        json!({ "id": "stats", "type": "get_session_stats" }),
        "get_session_stats",
        "get_session_stats",
    )
    .await;
    assert_ok(&resp, "get_session_stats");
    resp
}

/// The durable current-path message set, as the server reports it.
async fn durable_messages(
    in_tx: &asupersync::channel::mpsc::Sender<String>,
    out_rx: &Arc<Mutex<Receiver<String>>>,
    emitted: &mut Vec<String>,
) -> Vec<Value> {
    let resp = request(
        in_tx,
        out_rx,
        emitted,
        json!({ "id": "messages", "type": "get_messages" }),
        "get_messages",
        "get_messages",
    )
    .await;
    assert_ok(&resp, "get_messages");
    resp["data"]["messages"]
        .as_array()
        .unwrap_or_else(|| panic!("messages array in {resp}"))
        .clone()
}

/// `(totalMessages, userMessages, toolCalls, toolResults)` from the live
/// projected context, i.e. what the next provider request would carry.
fn projection_stats(resp: &Value) -> (u64, u64, u64, u64) {
    (
        require_data_u64(resp, "totalMessages", "get_session_stats"),
        require_data_u64(resp, "userMessages", "get_session_stats"),
        require_data_u64(resp, "toolCalls", "get_session_stats"),
        require_data_u64(resp, "toolResults", "get_session_stats"),
    )
}

// ---------------------------------------------------------------------------
// Archive-leak checks
// ---------------------------------------------------------------------------

/// A whole string that is exactly one sha256 digest.
fn is_hex_sha256(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Any `[0-9a-f]{64}` run. A digest can hide inside a longer string, a
/// sentence, or a concatenated payload, so comparing whole values is not
/// enough; this scans for the run itself. Only lowercase hex matches, which is
/// the casing `hex_encode` produces for a sha256 digest.
fn contains_hex_sha256_run(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() >= 64
        && bytes.windows(64).any(|window| {
            window
                .iter()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        })
}

/// The archive's declared source size, read from the durable fold row. The
/// field is serialized camelCase by `FoldArchive`'s `rename_all`.
fn archive_source_bytes_on_disk(session_file: &Path) -> u64 {
    fold_rows(session_file)
        .into_iter()
        .find_map(|entry| entry.get("archive")?.get("sourceBytes")?.as_u64())
        .expect("fold row archive declares its source size")
}

/// Read the archive the fold persisted on disk and verify its digest matches
/// its own body, so the leak check hunts real values rather than a pattern only
/// the test knows about.
fn expected_archive(session_file: &Path) -> (String, String) {
    use base64::Engine as _;
    use sha2::{Digest as _, Sha256};

    let archive = fold_rows(session_file)
        .into_iter()
        .find_map(|entry| entry.get("archive").cloned())
        .expect("a context_fold row carrying an archive on disk");
    let stored_digest = archive["sha256"]
        .as_str()
        .expect("archive digest")
        .to_string();
    let encoded = archive["encoded"]
        .as_str()
        .expect("archive body")
        .to_string();
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(&encoded)
        .expect("decode archive body");
    let recomputed: String = Sha256::digest(&decoded)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    assert_eq!(
        recomputed, stored_digest,
        "fixture expectation: the persisted digest must match its own body"
    );
    (stored_digest, encoded)
}

/// Reject archive material anywhere inside one parsed frame, by three separate
/// rules rather than one substring sweep. `json_status`
/// (`src/session/context_fold.rs:138-165`) deliberately exposes two length-only
/// counters, `sourceBytes` and `encodedBytes`; a bare `"encoded"` substring
/// check would flag those legitimate counts as a leak.
///
/// 1. Neither the archive body VALUE nor the digest VALUE appears in the frame.
/// 2. No object key is named `sha256`, `encoded`, or `archive`, at any depth.
///    Exact names only, so `encodedBytes`/`sourceBytes` still pass.
/// 3. No 64-hex digest-shaped run appears anywhere in the frame, including
///    inside longer string values and inside keys.
fn assert_frame_free_of_archive(value: &Value, digest: &str, encoded: &str, raw: &str) {
    assert!(
        !raw.contains(encoded),
        "RPC frame carries the base64 archive body: {raw}"
    );
    assert!(
        !raw.contains(digest),
        "RPC frame carries the archive sha256 digest: {raw}"
    );
    assert!(
        !contains_hex_sha256_run(raw),
        "RPC frame carries a 64-hex digest-shaped run: {raw}"
    );
    match value {
        Value::Object(object) => {
            for (key, child) in object {
                assert!(
                    key != "sha256" && key != "encoded" && key != "archive",
                    "RPC frame carries an archive field named {key}: {raw}"
                );
                assert!(
                    !contains_hex_sha256_run(key),
                    "RPC frame key is a 64-hex digest: {key}"
                );
                assert_frame_free_of_archive(child, digest, encoded, raw);
            }
        }
        Value::Array(items) => {
            for child in items {
                assert_frame_free_of_archive(child, digest, encoded, raw);
            }
        }
        Value::String(text) => {
            assert!(
                !contains_hex_sha256_run(text),
                "RPC frame string carries a 64-hex digest-shaped run: {text}"
            );
        }
        _ => {}
    }
}

/// Assert no frame the server emitted carries archive material. Fails if the
/// frame list is empty, so a leak check can never pass by checking nothing.
fn assert_no_archive_leak(emitted: &[String], digest: &str, encoded: &str) {
    assert!(!emitted.is_empty(), "no RPC frames were captured to check");
    for line in emitted {
        assert_frame_free_of_archive(&parse_frame(line), digest, encoded, line);
    }
}

/// Positive control for the leak detector: the archive values must really exist
/// and really be digest-shaped, otherwise "nothing leaked" is a vacuous pass.
fn assert_archive_values_are_huntworthy(digest: &str, encoded: &str, session_file: &Path) {
    assert_eq!(digest.len(), 64, "the digest is a sha256 hex string");
    assert!(is_hex_sha256(digest), "the digest is hex: {digest}");
    assert!(
        encoded.len() > 32,
        "the archive body is a substantial base64 string, not an empty value"
    );
    let bytes = std::fs::read(session_file)
        .unwrap_or_else(|err| panic!("read {}: {err}", session_file.display()));
    let text = String::from_utf8(bytes)
        .unwrap_or_else(|err| panic!("{} is not UTF-8: {err}", session_file.display()));
    assert!(
        contains_hex_sha256_run(&text),
        "the file holds a 64-hex run, so the digest rule can actually fire"
    );
}

/// The fold row is the archive's only home. On disk the body and its digest
/// must exist, and exactly one JSONL row (the `context_fold` row) may carry
/// them; no sibling file in the session root may hold a copy.
fn assert_archive_only_in_fold_row(
    session_file: &Path,
    sessions_root: &Path,
    digest: &str,
    encoded: &str,
) {
    let on_disk = std::fs::read(session_file).unwrap_or_else(|err| {
        panic!("read {}: {err}", session_file.display());
    });
    assert!(
        contains_bytes(&on_disk, encoded.as_bytes()),
        "losslessness requires the archive body to stay durable on disk"
    );
    assert!(
        contains_bytes(&on_disk, digest.as_bytes()),
        "the digest stays on disk beside its own body"
    );

    let rows = jsonl_values(session_file);
    let carrying: Vec<&Value> = rows
        .iter()
        .filter(|row| {
            row.get("archive").is_some()
                || row.get("sha256").is_some()
                || row.get("encoded").is_some()
        })
        .collect();
    assert_eq!(
        carrying.len(),
        1,
        "exactly one JSONL row may carry archive material"
    );
    assert_eq!(
        carrying[0].get("type").and_then(Value::as_str),
        Some("context_fold"),
        "only the fold row may carry archive material: {}",
        carrying[0]
    );
    assert!(
        carrying[0].get("archive").is_some(),
        "the fold row must carry the archive that makes the fold reversible"
    );

    for path in walk_files(sessions_root) {
        if path == session_file {
            continue;
        }
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        assert!(
            !contains_bytes(&bytes, encoded.as_bytes()),
            "archive body must not be duplicated into {}: the fold row is its only home",
            path.display()
        );
        assert!(
            !contains_bytes(&bytes, digest.as_bytes()),
            "archive digest must not be duplicated into {}: {}",
            path.display(),
            digest
        );
    }
}

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty()
        && haystack
            .windows(needle.len())
            .any(|window| window == needle)
}

fn walk_files(root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.filter_map(std::result::Result::ok) {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.is_file() {
                found.push(path);
            }
        }
    }
    found
}

// ---------------------------------------------------------------------------
// Shared RPC session scaffolding
// ---------------------------------------------------------------------------

struct RpcSession {
    server: asupersync::runtime::JoinHandle<pi::error::Result<()>>,
    in_tx: asupersync::channel::mpsc::Sender<String>,
    out_rx: Arc<Mutex<Receiver<String>>>,
    emitted: Vec<String>,
}

impl RpcSession {
    /// Close stdin and await the server, asserting the RPC loop ended cleanly.
    async fn shutdown(self) {
        let Self { server, in_tx, .. } = self;
        drop(in_tx);
        let result = server.await;
        assert!(result.is_ok(), "rpc server error: {result:?}");
    }
}

fn spawn_rpc_session(
    handle: &asupersync::runtime::RuntimeHandle,
    agent_session: AgentSession,
    options: RpcOptions,
) -> RpcSession {
    let (in_tx, in_rx) = asupersync::channel::mpsc::channel::<String>(32);
    let (out_tx, out_rx) = rpc_output_channel();
    let server =
        handle.spawn(async move { Box::pin(run(agent_session, options, in_rx, out_tx)).await });
    RpcSession {
        server,
        in_tx,
        out_rx: Arc::new(Mutex::new(out_rx)),
        emitted: Vec::new(),
    }
}

struct FoldAuthorityRpc {
    rpc: RpcSession,
    replay: Arc<ProjectionReplayProvider>,
    store: Arc<asupersync::sync::Mutex<Session>>,
    file: PathBuf,
    fold_id: String,
}

async fn fold_authority_rpc(
    handle: &asupersync::runtime::RuntimeHandle,
    harness: &TestHarness,
) -> FoldAuthorityRpc {
    let project = harness.temp_path("authority-project");
    let sessions = harness.temp_path("authority-sessions");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::create_dir_all(&sessions).unwrap();
    let name = "authority.jsonl";
    let config = fold_config(Some(ReductionPolicy::LosslessFold));
    seed_session(
        sessions.clone(),
        project.clone(),
        name.to_string(),
        config.clone(),
        "fold-replay".to_string(),
        2,
    )
    .await;
    let session = open_session(sessions.clone(), name.to_string(), config.clone()).await;
    let replay = Arc::new(ProjectionReplayProvider::new(
        "fold-replay",
        "authority reply",
    ));
    let agent_session = build_agent_session(
        session,
        Arc::clone(&replay) as Arc<dyn Provider>,
        &project,
        true,
    );
    let store = Arc::clone(&agent_session.session);
    let options = build_options(
        handle,
        harness.temp_path("auth.json"),
        config,
        project,
        vec![replay_model_entry("fold-replay")],
    );
    let mut rpc = spawn_rpc_session(handle, agent_session, options);
    let folded = request(
        &rpc.in_tx,
        &rpc.out_rx,
        &mut rpc.emitted,
        json!({"id":"authority-fold", "type":"compact", "keepRecentTokens":KEEP_RECENT_TOKENS}),
        "compact",
        "authority fold",
    )
    .await;
    assert_ok(&folded, "compact");
    FoldAuthorityRpc {
        rpc,
        replay,
        store,
        file: sessions.join(name),
        fold_id: require_data_str(&folded, "foldId", "compact").to_string(),
    }
}

async fn authority_projection(store: &Arc<asupersync::sync::Mutex<Session>>) -> Value {
    let cx = asupersync::Cx::for_testing();
    let session = store.lock(&cx).await.unwrap();
    serde_json::to_value(session.to_messages_for_current_path()).unwrap()
}

async fn authority_snapshot(store: &Arc<asupersync::sync::Mutex<Session>>) -> Value {
    let cx = asupersync::Cx::for_testing();
    let session = store.lock(&cx).await.unwrap();
    serde_json::to_value((&session.header, &session.entries, session.leaf_id())).unwrap()
}

#[test]
fn rpc_retry_cannot_drop_an_active_fold_but_newer_turn_keeps_it() {
    let harness = TestHarness::new("rpc_retry_fold_authority");
    let runtime = build_runtime();
    let handle = runtime.handle();
    runtime.block_on(async {
        let mut fixture = fold_authority_rpc(&handle, &harness).await;
        let rpc = &mut fixture.rpc;
        let original = std::fs::read(&fixture.file).unwrap();
        let before = authority_snapshot(&fixture.store).await;
        let refused = request(
            &rpc.in_tx,
            &rpc.out_rx,
            &mut rpc.emitted,
            json!({"id":"retry-cross-fold", "type":"retry"}),
            "retry",
            "retry across fold",
        )
        .await;
        assert_err(&refused, "retry");
        assert!(error_text(&refused).contains("PI_FOLD_CONTEXT"));
        assert_eq!(fixture.replay.captured().len(), 0);
        assert!(
            authority_snapshot(&fixture.store).await == before,
            "refusal changed live session"
        );
        assert!(
            std::fs::read(&fixture.file).unwrap() == original,
            "refusal changed source"
        );

        prompt(
            &rpc.in_tx,
            &rpc.out_rx,
            &mut rpc.emitted,
            "newer",
            "genuinely newer post-fold input",
        )
        .await;
        let retried = request(
            &rpc.in_tx,
            &rpc.out_rx,
            &mut rpc.emitted,
            json!({"id":"retry-newer", "type":"retry"}),
            "retry",
            "retry newer turn",
        )
        .await;
        assert_ok(&retried, "retry");
        wait_until_idle(&rpc.in_tx, &rpc.out_rx, &mut rpc.emitted).await;
        let capture = serde_json::to_string(&fixture.replay.last_capture()).unwrap();
        assert!(capture.contains(FOLD_MARKER));
        assert!(!capture.contains("authored turn 0"));
        assert_eq!(
            capture.matches("genuinely newer post-fold input").count(),
            1
        );
        let live = authority_projection(&fixture.store).await;
        fixture.rpc.shutdown().await;
        let reopened = Session::open(fixture.file.to_str().unwrap()).await.unwrap();
        assert_eq!(
            reopened.newest_active_fold_id().as_deref(),
            Some(fixture.fold_id.as_str())
        );
        assert_eq!(
            serde_json::to_value(reopened.to_messages_for_current_path()).unwrap(),
            live
        );
    });
}

#[test]
fn rpc_rewind_refuses_checkpoint_invalidated_by_unfold_before_summarizing() {
    let harness = TestHarness::new("rpc_rewind_fold_checkpoint_authority");
    let runtime = build_runtime();
    let handle = runtime.handle();
    runtime.block_on(async {
        let mut fixture = fold_authority_rpc(&handle, &harness).await;
        let rpc = &mut fixture.rpc;
        let marked = request(
            &rpc.in_tx,
            &rpc.out_rx,
            &mut rpc.emitted,
            json!({"id":"mark", "type":"checkpoint", "name":"after-fold"}),
            "checkpoint",
            "mark checkpoint",
        )
        .await;
        assert_ok(&marked, "checkpoint");
        prompt(
            &rpc.in_tx,
            &rpc.out_rx,
            &mut rpc.emitted,
            "later",
            "more turns after the folded checkpoint",
        )
        .await;
        let unfolded = request(
            &rpc.in_tx,
            &rpc.out_rx,
            &mut rpc.emitted,
            json!({"id":"unfold", "type":"unfold", "foldId":fixture.fold_id}),
            "unfold",
            "unfold",
        )
        .await;
        assert_ok(&unfolded, "unfold");
        let original = std::fs::read(&fixture.file).unwrap();
        let before = authority_snapshot(&fixture.store).await;
        let projection = authority_projection(&fixture.store).await;
        let calls = fixture.replay.captured().len();
        let refused = request(
            &rpc.in_tx,
            &rpc.out_rx,
            &mut rpc.emitted,
            json!({"id":"rewind-invalid", "type":"rewind", "name":"after-fold"}),
            "rewind",
            "rewind invalid checkpoint",
        )
        .await;
        assert_err(&refused, "rewind");
        assert!(error_text(&refused).contains("no longer"));
        assert_eq!(
            fixture.replay.captured().len(),
            calls,
            "invalid identity reached summarizer"
        );
        assert!(
            authority_snapshot(&fixture.store).await == before,
            "refusal changed live session"
        );
        assert!(
            std::fs::read(&fixture.file).unwrap() == original,
            "refusal changed source"
        );
        prompt(
            &rpc.in_tx,
            &rpc.out_rx,
            &mut rpc.emitted,
            "probe",
            "probe after refused rewind",
        )
        .await;
        let capture = fixture.replay.last_capture();
        let expected = projection.as_array().unwrap();
        assert_eq!(&capture[..expected.len()], expected.as_slice());
        let live = authority_projection(&fixture.store).await;
        fixture.rpc.shutdown().await;
        let reopened = Session::open(fixture.file.to_str().unwrap()).await.unwrap();
        assert_eq!(
            serde_json::to_value(reopened.to_messages_for_current_path()).unwrap(),
            live
        );
    });
}

#[test]
fn rpc_valid_checkpoint_rewind_retains_fold_and_reopens_identically() {
    let harness = TestHarness::new("rpc_valid_rewind_fold_authority");
    let runtime = build_runtime();
    let handle = runtime.handle();
    runtime.block_on(async {
        let mut fixture = fold_authority_rpc(&handle, &harness).await;
        let rpc = &mut fixture.rpc;
        let marked = request(
            &rpc.in_tx,
            &rpc.out_rx,
            &mut rpc.emitted,
            json!({"id":"mark", "type":"checkpoint", "name":"current"}),
            "checkpoint",
            "mark checkpoint",
        )
        .await;
        assert_ok(&marked, "checkpoint");
        prompt(
            &rpc.in_tx,
            &rpc.out_rx,
            &mut rpc.emitted,
            "later",
            "summarize this newer span",
        )
        .await;
        let rewound = request(
            &rpc.in_tx,
            &rpc.out_rx,
            &mut rpc.emitted,
            json!({"id":"rewind-valid", "type":"rewind", "name":"current"}),
            "rewind",
            "rewind valid checkpoint",
        )
        .await;
        assert_ok(&rewound, "rewind");
        assert_eq!(
            fixture.replay.captured().len(),
            2,
            "one authored turn and one summary request"
        );
        let projection = authority_projection(&fixture.store).await;
        let text = projection.to_string();
        assert!(text.contains(FOLD_MARKER));
        assert!(text.contains("REWIND REPORT: current"));
        assert!(!text.contains("authored turn 0"));
        prompt(
            &rpc.in_tx,
            &rpc.out_rx,
            &mut rpc.emitted,
            "probe",
            "probe after valid rewind",
        )
        .await;
        let capture = fixture.replay.last_capture();
        let expected = projection.as_array().unwrap();
        assert_eq!(&capture[..expected.len()], expected.as_slice());
        let live = authority_projection(&fixture.store).await;
        fixture.rpc.shutdown().await;
        let reopened = Session::open(fixture.file.to_str().unwrap()).await.unwrap();
        assert_eq!(
            reopened.newest_active_fold_id().as_deref(),
            Some(fixture.fold_id.as_str())
        );
        assert_eq!(
            serde_json::to_value(reopened.to_messages_for_current_path()).unwrap(),
            live
        );
    });
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// Cases 1-5 plus the busy guard: a fresh `lossless-fold` session is v4, RPC
/// `compact` folds the oldest turn and shrinks the projection, no archive
/// material reaches the wire, `unfold` restores the pre-fold transcript
/// byte-for-byte, and bad fold identity is refused without side effects.
#[test]
fn rpc_lossless_fold_shrinks_projection_and_unfold_restores_it() {
    let harness = TestHarness::new("rpc_lossless_fold_shrinks_projection_and_unfold_restores_it");
    let project_dir = harness.temp_path("project");
    let sessions_root = harness.temp_path("sessions");
    std::fs::create_dir_all(&project_dir).expect("create project dir");
    std::fs::create_dir_all(&sessions_root).expect("create session root");
    let session_name = "fold-session.jsonl";
    let session_file = sessions_root.join(session_name);
    let policy = fold_config(Some(ReductionPolicy::LosslessFold));

    let (seed, ids) = common::run_async(seed_session(
        sessions_root.clone(),
        project_dir.clone(),
        session_name.to_string(),
        policy.clone(),
        "fold-replay".to_string(),
        2,
    ));
    // Case 1: the production creation path selects v4 for a new lossless-fold
    // session, and the durable header carries it.
    assert_eq!(
        seed.header.version,
        Some(FOLD_VERSION),
        "a new lossless-fold session must be created as session format v4"
    );
    assert!(seed.uses_lossless_folding());
    assert_eq!(
        header_version_of(&session_file),
        Some(u64::from(FOLD_VERSION)),
        "the durable header must carry version 4"
    );
    assert_eq!(
        message_rows(&session_file).len(),
        6,
        "two turns = 6 entries"
    );
    assert!(
        fold_rows(&session_file).is_empty(),
        "nothing folds before asked"
    );

    // ids: turn 0 = [user, assistant, result], turn 1 = [user, assistant, result]
    let turn0_user = ids[0].clone();
    let turn1_user = ids[3].clone();

    let runtime = build_runtime();
    let handle = runtime.handle();
    let replay = Arc::new(ProjectionReplayProvider::new(
        "fold-replay",
        "fold replay acknowledgement",
    ));

    runtime.block_on(async move {
        let reopened = open_session(
            sessions_root.clone(),
            session_name.to_string(),
            policy.clone(),
        )
        .await;
        assert_eq!(
            reopened.header.version,
            Some(FOLD_VERSION),
            "resuming a v4 fold session keeps format v4"
        );
        let agent_session = build_agent_session(
            reopened,
            Arc::clone(&replay) as Arc<dyn Provider>,
            &project_dir,
            true,
        );
        let options = build_options(
            &handle,
            harness.temp_path("auth.json"),
            policy.clone(),
            project_dir.clone(),
            vec![replay_model_entry("fold-replay")],
        );
        let mut rpc = spawn_rpc_session(&handle, agent_session, options);

        let state = get_state(&rpc.in_tx, &rpc.out_rx, &mut rpc.emitted).await;
        let wire_file = PathBuf::from(require_data_str(&state, "sessionFile", "get_state"));
        assert_eq!(
            wire_file, session_file,
            "the RPC session must be bound to the seeded durable file"
        );

        // Author one turn so the pre-fold provider request is observable.
        prompt(
            &rpc.in_tx,
            &rpc.out_rx,
            &mut rpc.emitted,
            "prompt-1",
            "turn before fold",
        )
        .await;
        let before_messages = replay.last_capture();
        assert_eq!(
            before_messages.len(),
            7,
            "6 seeded entries plus this request"
        );
        let before_text = serde_json::to_string(&before_messages).expect("serialize");
        assert!(
            before_text.contains("authored turn 0"),
            "oldest turn must be present"
        );
        assert!(before_text.contains("authored turn 1"));
        assert!(!before_text.contains(FOLD_MARKER));

        let stats_before = session_stats(&rpc.in_tx, &rpc.out_rx, &mut rpc.emitted).await;
        let (total_before, users_before, calls_before, results_before) =
            projection_stats(&stats_before);
        assert_eq!(total_before, 8, "6 seeded entries plus the prompt turn");
        assert_eq!(users_before, 3);
        assert_eq!(calls_before, 2);
        assert_eq!(results_before, 2);
        let durable_before = durable_messages(&rpc.in_tx, &rpc.out_rx, &mut rpc.emitted).await;
        assert_eq!(durable_before.len(), 8);

        // Case 2: RPC compact folds and reports identity + boundaries.
        let fold = request(
            &rpc.in_tx,
            &rpc.out_rx,
            &mut rpc.emitted,
            json!({ "id": "fold-1", "type": "compact", "keepRecentTokens": KEEP_RECENT_TOKENS }),
            "compact",
            "compact(lossless fold)",
        )
        .await;
        assert_ok(&fold, "compact");
        let fold_id = require_data_str(&fold, "foldId", "compact(fold)").to_string();
        assert!(!fold_id.is_empty(), "foldId must be non-empty");
        assert_eq!(
            data_field(&fold, "status").and_then(Value::as_str),
            Some("folded"),
            "fold status: {fold}"
        );
        assert_eq!(
            data_field(&fold, "operation").and_then(Value::as_str),
            Some("fold"),
            "fold operation: {fold}"
        );
        let first_entry_id = require_data_str(&fold, "firstEntryId", "compact(fold)").to_string();
        let first_kept_entry_id =
            require_data_str(&fold, "firstKeptEntryId", "compact(fold)").to_string();
        assert_eq!(
            first_entry_id, turn0_user,
            "the fold names the oldest entry"
        );
        assert_eq!(
            first_kept_entry_id, turn1_user,
            "the fold boundary is the second authored user turn"
        );
        let tokens_before_fold = require_data_u64(&fold, "tokensBefore", "compact(fold)");
        let tokens_after_fold = require_data_u64(&fold, "tokensAfter", "compact(fold)");
        assert!(
            tokens_after_fold < tokens_before_fold,
            "fold must shrink the projection: before={tokens_before_fold} after={tokens_after_fold}"
        );
        assert_eq!(
            data_field(&fold, "messageCount").and_then(Value::as_u64),
            Some(3),
            "the folded prefix is one complete turn including its tool pair"
        );
        assert_eq!(data_field(&fold, "depth").and_then(Value::as_u64), Some(1));
        assert!(
            require_data_u64(&fold, "sourceBytes", "compact(fold)") > 0,
            "the fold status reports the archive's source size"
        );
        assert!(
            require_data_u64(&fold, "encodedBytes", "compact(fold)") > 0,
            "the fold status reports the archive's encoded size"
        );
        assert!(
            data_field(&fold, "archive").is_none(),
            "the compact response must not carry the archive object: {fold}"
        );

        // The projection really shrank, measured by the server, not by status.
        let stats_folded = session_stats(&rpc.in_tx, &rpc.out_rx, &mut rpc.emitted).await;
        let (total_folded, users_folded, calls_folded, results_folded) =
            projection_stats(&stats_folded);
        assert!(
            total_folded < total_before,
            "projected message count must drop after a fold: {total_before} -> {total_folded}"
        );
        assert_eq!(total_folded, 6, "placeholder plus the retained suffix");
        assert_eq!(calls_folded, 1, "the folded tool call left the projection");
        assert_eq!(results_folded, 1);
        assert_eq!(users_folded, 3, "placeholder plus the retained user turns");

        // Case 3: no archive material on the wire, and the archive's only home
        // is the durable fold row. The two byte counts json_status exposes are
        // lengths, not content, so they stay on the wire and must agree with the
        // archive actually written to disk.
        let (digest, encoded) = expected_archive(&session_file);
        assert_archive_values_are_huntworthy(&digest, &encoded, &session_file);
        assert_no_archive_leak(&rpc.emitted, &digest, &encoded);
        // Anti-vacuity and anti-false-positive in one: the very frames the leak
        // check just scanned are the ones carrying the legitimate fold surface,
        // including the two length-only counters whose names contain `encoded`
        // and `source` as substrings.
        assert!(
            rpc.emitted.iter().any(|line| {
                line.contains("\"foldId\"")
                    && line.contains("\"encodedBytes\"")
                    && line.contains("\"sourceBytes\"")
            }),
            "the scanned frames must include the fold status with its byte counts"
        );
        assert!(
            rpc.emitted.iter().any(|line| {
                line.contains("\"firstKeptEntryId\"") && line.contains("\"tokensAfter\"")
            }),
            "the scanned frames must include the fold boundary and token counts"
        );
        assert_archive_only_in_fold_row(&session_file, &sessions_root, &digest, &encoded);
        assert_eq!(
            require_data_u64(&fold, "sourceBytes", "compact(fold)"),
            archive_source_bytes_on_disk(&session_file),
            "sourceBytes is the on-disk archive's byte length"
        );
        assert_eq!(
            require_data_u64(&fold, "encodedBytes", "compact(fold)"),
            encoded.len() as u64,
            "encodedBytes is the on-disk base64 body's length"
        );

        // Native entries stay immutable; the fold is an overlay, so the durable
        // path still holds every archived message.
        let durable_folded = durable_messages(&rpc.in_tx, &rpc.out_rx, &mut rpc.emitted).await;
        assert_eq!(
            durable_folded.len(),
            durable_before.len(),
            "a fold must not remove durable messages"
        );
        for (index, original) in durable_before.iter().enumerate() {
            assert_eq!(
                &durable_folded[index], original,
                "durable entry {index} changed"
            );
        }

        // The next provider request sees the placeholder, not the prefix.
        prompt(
            &rpc.in_tx,
            &rpc.out_rx,
            &mut rpc.emitted,
            "prompt-2",
            "turn after fold",
        )
        .await;
        let folded_messages = replay.last_capture();
        let folded_text = serde_json::to_string(&folded_messages).expect("serialize");
        assert!(
            folded_text.contains(FOLD_MARKER),
            "the folded projection must carry the fold marker: {folded_text}"
        );
        assert!(
            !folded_text.contains("authored turn 0"),
            "the folded prefix must not reach the provider"
        );
        assert!(folded_text.contains("authored turn 1"));
        assert!(folded_text.contains("turn after fold"));
        assert!(
            folded_text.contains(&fold_id),
            "the placeholder names the fold identity the client can unfold"
        );
        assert_eq!(
            folded_messages.len(),
            7,
            "placeholder replaces 3 archived messages"
        );

        // Case 5: fold identity is required, and a mismatch is refused without
        // touching the projection.
        let missing_id = request(
            &rpc.in_tx,
            &rpc.out_rx,
            &mut rpc.emitted,
            json!({ "id": "unfold-missing", "type": "unfold" }),
            "unfold",
            "unfold(missing foldId)",
        )
        .await;
        assert_err(&missing_id, "unfold");
        assert!(
            error_text(&missing_id).contains("foldId is required"),
            "unfold without a foldId must be refused: {missing_id}"
        );

        let empty_id = request(
            &rpc.in_tx,
            &rpc.out_rx,
            &mut rpc.emitted,
            json!({ "id": "unfold-empty", "type": "unfold", "foldId": "" }),
            "unfold",
            "unfold(empty foldId)",
        )
        .await;
        assert_err(&empty_id, "unfold");
        assert!(
            error_text(&empty_id).contains("foldId is required"),
            "an empty foldId is the same refusal: {empty_id}"
        );

        let wrong_id = request(
            &rpc.in_tx,
            &rpc.out_rx,
            &mut rpc.emitted,
            json!({
                "id": "unfold-wrong",
                "type": "unfold",
                "foldId": "not-a-real-fold-id",
            }),
            "unfold",
            "unfold(wrong foldId)",
        )
        .await;
        assert_err(&wrong_id, "unfold");
        assert!(
            error_text(&wrong_id).contains("PI_FOLD_ORDER"),
            "only the newest active fold may unfold: {wrong_id}"
        );
        let still_folded = session_stats(&rpc.in_tx, &rpc.out_rx, &mut rpc.emitted).await;
        assert_eq!(
            projection_stats(&still_folded).0,
            8,
            "a refused unfold must not change the projection"
        );

        // Case 4: unfolding with the returned foldId restores the prefix.
        let unfolded = request(
            &rpc.in_tx,
            &rpc.out_rx,
            &mut rpc.emitted,
            json!({ "id": "unfold-ok", "type": "unfold", "foldId": fold_id.clone() }),
            "unfold",
            "unfold(correct foldId)",
        )
        .await;
        assert_ok(&unfolded, "unfold");
        assert_eq!(
            data_field(&unfolded, "status").and_then(Value::as_str),
            Some("unfolded")
        );
        assert_eq!(
            data_field(&unfolded, "operation").and_then(Value::as_str),
            Some("unfold")
        );
        assert_eq!(
            data_field(&unfolded, "foldId").and_then(Value::as_str),
            Some(fold_id.as_str())
        );
        assert_eq!(
            data_field(&unfolded, "firstEntryId").and_then(Value::as_str),
            Some(first_entry_id.as_str()),
            "the unfold names the same restored boundary"
        );
        assert_eq!(
            data_field(&unfolded, "firstKeptEntryId").and_then(Value::as_str),
            Some(first_kept_entry_id.as_str())
        );
        assert_eq!(
            data_field(&unfolded, "depth").and_then(Value::as_u64),
            Some(1)
        );
        assert!(
            data_field(&unfolded, "archive").is_none(),
            "an unfold response carries no archive: {unfolded}"
        );

        let stats_restored = session_stats(&rpc.in_tx, &rpc.out_rx, &mut rpc.emitted).await;
        let (total_restored, users_restored, calls_restored, results_restored) =
            projection_stats(&stats_restored);
        assert_eq!(
            total_restored,
            total_before + 2,
            "the fold is lossless: restoring re-adds exactly the archived three messages"
        );
        assert_eq!(users_restored, users_before + 1);
        assert_eq!(calls_restored, 2, "both tool calls are restored");
        assert_eq!(results_restored, 2);

        // Byte-for-byte: the provider request after the unfold begins with the
        // exact pre-fold message array, in order, with pairing intact.
        prompt(
            &rpc.in_tx,
            &rpc.out_rx,
            &mut rpc.emitted,
            "prompt-3",
            "turn after unfold",
        )
        .await;
        let restored_messages = replay.last_capture();
        assert_eq!(restored_messages.len(), before_messages.len() + 4);
        for (index, original) in before_messages.iter().enumerate() {
            assert_eq!(
                &restored_messages[index], original,
                "unfolded message {index} must equal the original byte-for-byte"
            );
        }
        let restored_text = serde_json::to_string(&restored_messages).expect("serialize");
        assert!(
            !restored_text.contains(FOLD_MARKER),
            "unfolded context carries no placeholder"
        );

        for index in 0..2 {
            let call_id = format!("foldcall{index}");
            let call_index = restored_messages
                .iter()
                .enumerate()
                .find(|(_, message)| {
                    message
                        .get("content")
                        .and_then(Value::as_array)
                        .is_some_and(|blocks| {
                            blocks.iter().any(|block| {
                                block.get("id").and_then(Value::as_str) == Some(call_id.as_str())
                            })
                        })
                })
                .unwrap_or_else(|| panic!("assistant tool call {call_id} must be restored"))
                .0;
            let result_index = restored_messages
                .iter()
                .enumerate()
                .find(|(_, message)| {
                    message.get("toolCallId").and_then(Value::as_str) == Some(call_id.as_str())
                })
                .unwrap_or_else(|| panic!("tool result for restored call {call_id}"))
                .0;
            assert!(
                call_index < result_index,
                "tool call {call_id} must precede its result"
            );
        }

        // Durable entries are still exactly what they were, plus the turns
        // authored after the fold.
        let durable_restored = durable_messages(&rpc.in_tx, &rpc.out_rx, &mut rpc.emitted).await;
        // 6 seeded + prompt-1 pair + prompt-2 pair + prompt-3 pair.
        assert_eq!(durable_restored.len(), 12);
        for (index, original) in durable_before.iter().enumerate() {
            assert_eq!(
                &durable_restored[index], original,
                "durable entry {index} must survive fold+unfold unchanged"
            );
        }

        assert_no_archive_leak(&rpc.emitted, &digest, &encoded);
        rpc.shutdown().await;

        // One fold row and one unfold row are durable; nothing else was written.
        let rows = fold_rows(&session_file);
        assert_eq!(rows.len(), 2, "one fold row and one unfold row");
        assert_eq!(
            rows[0].get("operation").and_then(Value::as_str),
            Some("fold")
        );
        assert_eq!(
            rows[1].get("operation").and_then(Value::as_str),
            Some("unfold")
        );
        assert!(
            rows[1].get("archive").is_none(),
            "the unfold row carries no body"
        );
        assert_eq!(
            header_version_of(&session_file),
            Some(u64::from(FOLD_VERSION))
        );
        assert!(
            compaction_rows(&session_file).is_empty(),
            "a fold is not a compaction"
        );
    });
}

/// Durability across a reopen: the folded projection is rebuilt from disk
/// without unfolding, and unfolding in the reopened session restores the
/// original transcript.
#[test]
fn rpc_reopen_rebuilds_folded_projection_and_unfolds_from_disk() {
    let harness = TestHarness::new("rpc_reopen_rebuilds_folded_projection_and_unfolds_from_disk");
    let project_dir = harness.temp_path("project");
    let sessions_root = harness.temp_path("sessions");
    std::fs::create_dir_all(&project_dir).expect("create project dir");
    std::fs::create_dir_all(&sessions_root).expect("create session root");
    let session_name = "reopen-session.jsonl";
    let session_file = sessions_root.join(session_name);
    let policy = fold_config(Some(ReductionPolicy::LosslessFold));

    let (_, ids) = common::run_async(seed_session(
        sessions_root.clone(),
        project_dir.clone(),
        session_name.to_string(),
        policy.clone(),
        "fold-replay".to_string(),
        2,
    ));
    let turn1_user = ids[3].clone();

    let runtime = build_runtime();
    let handle = runtime.handle();
    let replay = Arc::new(ProjectionReplayProvider::new(
        "fold-replay",
        "first connection acknowledgement",
    ));

    runtime.block_on(async move {
        let session = open_session(
            sessions_root.clone(),
            session_name.to_string(),
            policy.clone(),
        )
        .await;
        let agent_session = build_agent_session(
            session,
            Arc::clone(&replay) as Arc<dyn Provider>,
            &project_dir,
            true,
        );
        let options = build_options(
            &handle,
            harness.temp_path("auth.json"),
            policy.clone(),
            project_dir.clone(),
            vec![replay_model_entry("fold-replay")],
        );
        let mut rpc = spawn_rpc_session(&handle, agent_session, options);

        prompt(
            &rpc.in_tx,
            &rpc.out_rx,
            &mut rpc.emitted,
            "prompt-1",
            "first authored turn",
        )
        .await;
        let fold = request(
            &rpc.in_tx,
            &rpc.out_rx,
            &mut rpc.emitted,
            json!({ "id": "fold-1", "type": "compact", "keepRecentTokens": KEEP_RECENT_TOKENS }),
            "compact",
            "compact(lossless fold)",
        )
        .await;
        assert_ok(&fold, "compact");
        let fold_id = require_data_str(&fold, "foldId", "compact(fold)").to_string();
        let total_folded =
            projection_stats(&session_stats(&rpc.in_tx, &rpc.out_rx, &mut rpc.emitted).await).0;
        assert_eq!(total_folded, 6);

        rpc.shutdown().await;

        let (digest, encoded) = expected_archive(&session_file);
        assert_archive_values_are_huntworthy(&digest, &encoded, &session_file);
        assert_eq!(
            header_version_of(&session_file),
            Some(u64::from(FOLD_VERSION))
        );

        // Reopen through the production entry point and run a fresh server.
        let reopened = open_session(
            sessions_root.clone(),
            session_name.to_string(),
            policy.clone(),
        )
        .await;
        assert_eq!(
            reopened.header.version,
            Some(FOLD_VERSION),
            "resuming a v4 fold session keeps format v4"
        );
        assert_eq!(
            reopened.newest_active_fold_id().as_deref(),
            Some(fold_id.as_str()),
            "the reopened session still reports the active fold identity"
        );

        let reopened_replay = Arc::new(ProjectionReplayProvider::new(
            "fold-replay",
            "reopened acknowledgement",
        ));
        let agent_session = build_agent_session(
            reopened,
            Arc::clone(&reopened_replay) as Arc<dyn Provider>,
            &project_dir,
            true,
        );
        let options = build_options(
            &handle,
            harness.temp_path("auth-2.json"),
            policy.clone(),
            project_dir.clone(),
            vec![replay_model_entry("fold-replay")],
        );
        let mut rpc = spawn_rpc_session(&handle, agent_session, options);

        let stats = session_stats(&rpc.in_tx, &rpc.out_rx, &mut rpc.emitted).await;
        assert_eq!(
            projection_stats(&stats).0,
            total_folded,
            "reopening must reproduce the folded projection, not the raw prefix"
        );

        prompt(
            &rpc.in_tx,
            &rpc.out_rx,
            &mut rpc.emitted,
            "prompt-2",
            "prompt after reopen",
        )
        .await;
        let context = serde_json::to_string(&reopened_replay.last_capture()).expect("serialize");
        assert!(
            context.contains(FOLD_MARKER),
            "the rebuilt projection stays folded across a reopen"
        );
        assert!(
            !context.contains("authored turn 0"),
            "the archived prefix must not be resurrected by reopening"
        );
        assert!(context.contains("authored turn 1"));
        assert_no_archive_leak(&rpc.emitted, &digest, &encoded);

        let projection_before_unfold =
            projection_stats(&session_stats(&rpc.in_tx, &rpc.out_rx, &mut rpc.emitted).await).0;
        let unfolded = request(
            &rpc.in_tx,
            &rpc.out_rx,
            &mut rpc.emitted,
            json!({ "id": "unfold-reopened", "type": "unfold", "foldId": fold_id.clone() }),
            "unfold",
            "unfold on reopened session",
        )
        .await;
        assert_ok(&unfolded, "unfold");
        assert_eq!(
            data_field(&unfolded, "firstKeptEntryId").and_then(Value::as_str),
            Some(turn1_user.as_str()),
            "the reopened unfold restores the same boundary"
        );
        let restored = session_stats(&rpc.in_tx, &rpc.out_rx, &mut rpc.emitted).await;
        let (total_restored, _, calls_restored, results_restored) = projection_stats(&restored);
        assert_eq!(
            total_restored,
            projection_before_unfold + 2,
            "the unfold replaces one placeholder with the three archived messages"
        );
        assert_eq!(calls_restored, 2, "both tool calls are back");
        assert_eq!(results_restored, 2);

        prompt(
            &rpc.in_tx,
            &rpc.out_rx,
            &mut rpc.emitted,
            "prompt-3",
            "prompt after reopen unfold",
        )
        .await;
        let context = serde_json::to_string(&reopened_replay.last_capture()).expect("serialize");
        assert!(!context.contains(FOLD_MARKER));
        assert!(context.contains("authored turn 0"));
        assert!(context.contains("authored turn 1"));
        assert_no_archive_leak(&rpc.emitted, &digest, &encoded);

        rpc.shutdown().await;
    });
}

/// Case 6: with no policy configured, RPC `compact` still performs ordinary
/// summary compaction and the session stays format v3.
#[test]
fn rpc_compact_without_fold_policy_compacts_normally_and_stays_v3() {
    let harness =
        TestHarness::new("rpc_compact_without_fold_policy_compacts_normally_and_stays_v3");
    let project_dir = harness.temp_path("project");
    let sessions_root = harness.temp_path("sessions");
    std::fs::create_dir_all(&project_dir).expect("create project dir");
    std::fs::create_dir_all(&sessions_root).expect("create session root");
    let session_name = "v3-session.jsonl";
    let session_file = sessions_root.join(session_name);

    let config = fold_config(None);
    let (seed, _) = common::run_async(seed_session(
        sessions_root.clone(),
        project_dir.clone(),
        session_name.to_string(),
        config.clone(),
        "fold-summary-replay".to_string(),
        3,
    ));
    assert_eq!(
        seed.header.version,
        Some(SESSION_VERSION),
        "an unset policy must leave new sessions at v3"
    );
    assert!(!seed.uses_lossless_folding());
    assert_eq!(
        header_version_of(&session_file),
        Some(u64::from(SESSION_VERSION))
    );

    let calls = Arc::new(AtomicUsize::new(0));
    let summarizer = Arc::new(CannedSummaryProvider {
        model_id: "fold-summary-replay",
        reply: "ordinary authored reply",
        summary: "ordinary summary marker ORDINARY-COMPACT-PROVED",
        calls: Arc::clone(&calls),
    });
    let runtime = build_runtime();
    let handle = runtime.handle();

    runtime.block_on(async move {
        let session = open_session(
            sessions_root.clone(),
            session_name.to_string(),
            config.clone(),
        )
        .await;
        assert_eq!(session.header.version, Some(SESSION_VERSION));
        let agent_session = build_agent_session(
            session,
            Arc::clone(&summarizer) as Arc<dyn Provider>,
            &project_dir,
            true,
        );
        let options = build_options(
            &handle,
            harness.temp_path("auth.json"),
            config.clone(),
            project_dir.clone(),
            vec![replay_model_entry("fold-summary-replay")],
        );
        let mut rpc = spawn_rpc_session(&handle, agent_session, options);

        prompt(
            &rpc.in_tx,
            &rpc.out_rx,
            &mut rpc.emitted,
            "prompt-1",
            "authored turn",
        )
        .await;
        assert_eq!(calls.load(Ordering::SeqCst), 1, "one turn request");
        let total_before =
            projection_stats(&session_stats(&rpc.in_tx, &rpc.out_rx, &mut rpc.emitted).await).0;
        assert_eq!(total_before, 11, "3 seeded turns plus the prompt turn");

        let compact = request(
            &rpc.in_tx,
            &rpc.out_rx,
            &mut rpc.emitted,
            json!({
                "id": "compact-1",
                "type": "compact",
                "reserveTokens": ORDINARY_RESERVE_TOKENS,
                "keepRecentTokens": ORDINARY_KEEP_RECENT_TOKENS,
            }),
            "compact",
            "compact(ordinary)",
        )
        .await;
        assert_ok(&compact, "compact");
        // One request per authored turn, plus at least one summarization
        // request. A cut that splits a turn adds a second summary request, so
        // the exact count is compaction-internal; what is load-bearing is that
        // ordinary compaction contacted the provider for a summary at all, and
        // that it stayed at the summarization stage rather than folding (which
        // would contact the provider zero times).
        assert!(
            calls.load(Ordering::SeqCst) >= 2,
            "ordinary compaction must ask the provider for a summary: calls={}",
            calls.load(Ordering::SeqCst)
        );
        let summary = require_data_str(&compact, "summary", "compact(ordinary)");
        assert!(
            summary.contains(ORDINARY_SUMMARY_MARKER),
            "ordinary compaction stores the provider summary: {summary}"
        );
        assert!(
            data_field(&compact, "foldId").is_none(),
            "the ordinary path must report no fold identity: {compact}"
        );
        assert!(
            data_field(&compact, "firstKeptEntryId")
                .and_then(Value::as_str)
                .is_some(),
            "ordinary compaction reports a kept boundary: {compact}"
        );
        assert!(
            data_field(&compact, "tokensAfter").is_some(),
            "ordinary compaction reports its own token fields: {compact}"
        );

        let total_after =
            projection_stats(&session_stats(&rpc.in_tx, &rpc.out_rx, &mut rpc.emitted).await).0;
        assert!(
            total_after < total_before,
            "ordinary compaction must shrink the projection: {total_before} -> {total_after}"
        );

        rpc.shutdown().await;

        assert_eq!(
            header_version_of(&session_file),
            Some(u64::from(SESSION_VERSION)),
            "default behavior keeps the session header at v3"
        );
        assert_eq!(compaction_rows(&session_file).len(), 1);
        assert!(
            fold_rows(&session_file).is_empty(),
            "no fold entry without the policy"
        );
        assert!(!read_file(&session_file).contains(FOLD_MARKER));
    });
}

/// Case 7: a session already written as v3 is not upgraded by the fold policy;
/// folding refuses with `PI_FOLD_VERSION` and the file bytes stay identical.
///
/// Honest limit recorded in the report: with the policy configured, RPC
/// `compact` routes to the fold branch unconditionally, so an existing v3
/// session cannot fall back to ordinary compaction on that connection. This
/// pins the refusal and the untouched bytes; the fallback gap is reported, not
/// asserted as desired behavior.
#[test]
fn rpc_fold_policy_on_existing_v3_session_stays_v3_and_refuses_folding() {
    let harness =
        TestHarness::new("rpc_fold_policy_on_existing_v3_session_stays_v3_and_refuses_folding");
    let project_dir = harness.temp_path("project");
    let sessions_root = harness.temp_path("sessions");
    std::fs::create_dir_all(&project_dir).expect("create project dir");
    std::fs::create_dir_all(&sessions_root).expect("create session root");
    let session_name = "legacy-v3.jsonl";
    let session_file = sessions_root.join(session_name);

    // Author a v3 session with the policy unset, then save it durably.
    let (seed, _) = common::run_async(seed_session(
        sessions_root.clone(),
        project_dir.clone(),
        session_name.to_string(),
        fold_config(None),
        "fold-replay".to_string(),
        2,
    ));
    assert_eq!(seed.header.version, Some(SESSION_VERSION));
    assert_eq!(
        header_version_of(&session_file),
        Some(u64::from(SESSION_VERSION))
    );
    let bytes_before = std::fs::read(&session_file).expect("read v3 file");

    let fold_policy = fold_config(Some(ReductionPolicy::LosslessFold));
    let runtime = build_runtime();
    let handle = runtime.handle();
    let replay = Arc::new(ProjectionReplayProvider::new(
        "fold-replay",
        "v3 replay acknowledgement",
    ));

    runtime.block_on(async move {
        let reopened = open_session(
            sessions_root.clone(),
            session_name.to_string(),
            fold_policy.clone(),
        )
        .await;
        assert_eq!(
            reopened.header.version,
            Some(SESSION_VERSION),
            "resuming a v3 file never upgrades it to v4, even with the fold policy"
        );
        assert!(
            reopened.uses_lossless_folding(),
            "the policy is configured; only fold eligibility is refused"
        );

        let agent_session = build_agent_session(
            reopened,
            Arc::clone(&replay) as Arc<dyn Provider>,
            &project_dir,
            true,
        );
        let options = build_options(
            &handle,
            harness.temp_path("auth.json"),
            fold_policy.clone(),
            project_dir.clone(),
            vec![replay_model_entry("fold-replay")],
        );
        let mut rpc = spawn_rpc_session(&handle, agent_session, options);

        let state = get_state(&rpc.in_tx, &rpc.out_rx, &mut rpc.emitted).await;
        assert_eq!(
            data_field(&state, "sessionFile").and_then(Value::as_str),
            Some(session_file.display().to_string().as_str()),
            "the resumed RPC session is bound to the original v3 file"
        );

        let fold = request(
            &rpc.in_tx,
            &rpc.out_rx,
            &mut rpc.emitted,
            json!({ "id": "fold-v3", "type": "compact", "keepRecentTokens": KEEP_RECENT_TOKENS }),
            "compact",
            "compact(v3 session must refuse folding)",
        )
        .await;
        assert_err(&fold, "compact");
        assert!(
            error_text(&fold).contains("PI_FOLD_VERSION"),
            "a v3 session must refuse folding with PI_FOLD_VERSION: {fold}"
        );

        let unfold = request(
            &rpc.in_tx,
            &rpc.out_rx,
            &mut rpc.emitted,
            json!({ "id": "unfold-v3", "type": "unfold", "foldId": "whatever" }),
            "unfold",
            "unfold(v3 session)",
        )
        .await;
        assert_err(&unfold, "unfold");
        assert!(
            error_text(&unfold).contains("PI_FOLD_VERSION"),
            "unfolding also requires v4: {unfold}"
        );

        rpc.shutdown().await;

        let bytes_after = std::fs::read(&session_file).expect("re-read v3 file");
        assert_eq!(
            bytes_after, bytes_before,
            "a refused fold must not rewrite or upgrade the v3 file"
        );
        assert_eq!(
            header_version_of(&session_file),
            Some(u64::from(SESSION_VERSION)),
            "header stays v3 after the refused fold"
        );
        assert!(
            fold_rows(&session_file).is_empty(),
            "no fold row on a v3 file"
        );
        assert!(!read_file(&session_file).contains(FOLD_MARKER));
    });
}

/// `PI_FOLD_MEDIA` through RPC: a prompt with an image attachment becomes the
/// oldest turn, and folding refuses that prefix instead of skipping to a newer
/// span.
#[test]
fn rpc_fold_refuses_a_media_bearing_oldest_prefix_with_pi_fold_media() {
    let harness =
        TestHarness::new("rpc_fold_refuses_a_media_bearing_oldest_prefix_with_pi_fold_media");
    let project_dir = harness.temp_path("project");
    let sessions_root = harness.temp_path("sessions");
    std::fs::create_dir_all(&project_dir).expect("create project dir");
    std::fs::create_dir_all(&sessions_root).expect("create session root");
    let session_name = "media-session.jsonl";
    let session_file = sessions_root.join(session_name);
    let policy = fold_config(Some(ReductionPolicy::LosslessFold));

    // A fold-capable session with no authored history yet.
    let (seed, _) = common::run_async(seed_session(
        sessions_root.clone(),
        project_dir.clone(),
        session_name.to_string(),
        policy.clone(),
        "fold-replay".to_string(),
        0,
    ));
    assert_eq!(seed.header.version, Some(FOLD_VERSION));
    assert!(fold_rows(&session_file).is_empty());

    let runtime = build_runtime();
    let handle = runtime.handle();
    let replay = Arc::new(ProjectionReplayProvider::new(
        "fold-replay",
        "media replay acknowledgement",
    ));

    runtime.block_on(async move {
        let session = open_session(
            sessions_root.clone(),
            session_name.to_string(),
            policy.clone(),
        )
        .await;
        let agent_session = build_agent_session(
            session,
            Arc::clone(&replay) as Arc<dyn Provider>,
            &project_dir,
            true,
        );
        let options = build_options(
            &handle,
            harness.temp_path("auth.json"),
            policy.clone(),
            project_dir.clone(),
            vec![replay_model_entry("fold-replay")],
        );
        let mut rpc = spawn_rpc_session(&handle, agent_session, options);

        // Oldest turn carries an inline image; a later clean turn follows it.
        prompt_with_content(
            &rpc.in_tx,
            &rpc.out_rx,
            &mut rpc.emitted,
            "prompt-image",
            vec![
                json!({ "type": "text", "text": "oldest turn with an image" }),
                json!({
                    "type": "image",
                    "data": "AAECAwQFBgc=",
                    "mimeType": "image/png",
                }),
            ],
        )
        .await;
        prompt(
            &rpc.in_tx,
            &rpc.out_rx,
            &mut rpc.emitted,
            "prompt-clean",
            "later clean turn",
        )
        .await;

        let fold = request(
            &rpc.in_tx,
            &rpc.out_rx,
            &mut rpc.emitted,
            json!({ "id": "fold-media", "type": "compact", "keepRecentTokens": 1u32 }),
            "compact",
            "compact(image-bearing oldest prefix)",
        )
        .await;
        assert_err(&fold, "compact");
        assert!(
            error_text(&fold).contains("PI_FOLD_MEDIA"),
            "an image-bearing oldest prefix must refuse folding: {fold}"
        );

        // The refusal must not skip to the newer span either: nothing folded.
        let stats = session_stats(&rpc.in_tx, &rpc.out_rx, &mut rpc.emitted).await;
        assert_eq!(
            projection_stats(&stats).0,
            4,
            "the projection is unchanged after a media refusal"
        );

        rpc.shutdown().await;

        assert!(
            fold_rows(&session_file).is_empty(),
            "a refused fold appends nothing"
        );
        assert!(!read_file(&session_file).contains(FOLD_MARKER));
        assert_eq!(
            header_version_of(&session_file),
            Some(u64::from(FOLD_VERSION))
        );
    });
}

/// `PI_FOLD_NO_PREFIX`: when the retention budget keeps every turn, no older
/// complete turn can be folded and the request refuses.
#[test]
fn rpc_fold_refuses_when_no_older_turn_can_be_folded() {
    let harness = TestHarness::new("rpc_fold_refuses_when_no_older_turn_can_be_folded");
    let project_dir = harness.temp_path("project");
    let sessions_root = harness.temp_path("sessions");
    std::fs::create_dir_all(&project_dir).expect("create project dir");
    std::fs::create_dir_all(&sessions_root).expect("create session root");
    let session_name = "no-prefix-session.jsonl";
    let session_file = sessions_root.join(session_name);
    let policy = fold_config(Some(ReductionPolicy::LosslessFold));

    let (_, ids) = common::run_async(seed_session(
        sessions_root.clone(),
        project_dir.clone(),
        session_name.to_string(),
        policy.clone(),
        "fold-replay".to_string(),
        2,
    ));
    assert_eq!(ids.len(), 6);

    let runtime = build_runtime();
    let handle = runtime.handle();
    let replay = Arc::new(ProjectionReplayProvider::new(
        "fold-replay",
        "no prefix acknowledgement",
    ));

    runtime.block_on(async move {
        let session = open_session(
            sessions_root.clone(),
            session_name.to_string(),
            policy.clone(),
        )
        .await;
        let agent_session = build_agent_session(
            session,
            Arc::clone(&replay) as Arc<dyn Provider>,
            &project_dir,
            true,
        );
        let options = build_options(
            &handle,
            harness.temp_path("auth.json"),
            policy.clone(),
            project_dir.clone(),
            vec![replay_model_entry("fold-replay")],
        );
        let mut rpc = spawn_rpc_session(&handle, agent_session, options);

        let total_before =
            projection_stats(&session_stats(&rpc.in_tx, &rpc.out_rx, &mut rpc.emitted).await).0;
        assert_eq!(total_before, 6);

        let fold = request(
            &rpc.in_tx,
            &rpc.out_rx,
            &mut rpc.emitted,
            json!({
                "id": "fold-noprefix",
                "type": "compact",
                // Larger than the whole transcript, so no boundary qualifies.
                "keepRecentTokens": u32::MAX,
            }),
            "compact",
            "compact(no foldable prefix)",
        )
        .await;
        assert_err(&fold, "compact");
        assert!(
            error_text(&fold).contains("PI_FOLD_NO_PREFIX"),
            "no older complete turn must refuse with PI_FOLD_NO_PREFIX: {fold}"
        );

        assert_eq!(
            projection_stats(&session_stats(&rpc.in_tx, &rpc.out_rx, &mut rpc.emitted).await).0,
            total_before,
            "a refused fold must not change the projection"
        );

        rpc.shutdown().await;
        assert!(fold_rows(&session_file).is_empty());
    });
}

/// `PI_FOLD_PRIVACY` through RPC: a secret-bearing oldest turn makes the
/// prefix unrecoverable-as-authored, so folding refuses it rather than
/// archiving redacted bytes. A fold must be byte-exact, so anything the
/// privacy screen would change is a refusal, not a degraded archive.
#[test]
fn rpc_fold_refuses_a_secret_bearing_prefix_with_pi_fold_privacy() {
    let harness = TestHarness::new("rpc_fold_refuses_a_secret_bearing_prefix_with_pi_fold_privacy");
    let project_dir = harness.temp_path("project");
    let sessions_root = harness.temp_path("sessions");
    std::fs::create_dir_all(&project_dir).expect("create project dir");
    std::fs::create_dir_all(&sessions_root).expect("create session root");
    let session_name = "privacy-session.jsonl";
    let session_file = sessions_root.join(session_name);
    let policy = fold_config(Some(ReductionPolicy::LosslessFold));

    let _ = common::run_async(seed_session(
        sessions_root.clone(),
        project_dir.clone(),
        session_name.to_string(),
        policy.clone(),
        "fold-replay".to_string(),
        0,
    ));

    let runtime = build_runtime();
    let handle = runtime.handle();
    let replay = Arc::new(ProjectionReplayProvider::new(
        "fold-replay",
        "privacy replay acknowledgement",
    ));

    runtime.block_on(async move {
        let session = open_session(
            sessions_root.clone(),
            session_name.to_string(),
            policy.clone(),
        )
        .await;
        let agent_session = build_agent_session(
            session,
            Arc::clone(&replay) as Arc<dyn Provider>,
            &project_dir,
            true,
        );
        let options = build_options(
            &handle,
            harness.temp_path("auth.json"),
            policy.clone(),
            project_dir.clone(),
            vec![replay_model_entry("fold-replay")],
        );
        let mut rpc = spawn_rpc_session(&handle, agent_session, options);

        // Oldest turn carries a credential-shaped value; a clean turn follows it.
        // The 52-character body keeps the whole token under 64 characters, so the
        // archive-leak detector's 64-hex rule cannot trip on the fixture itself.
        let secret = format!("sk-ant-{}", "a".repeat(52));
        prompt(
            &rpc.in_tx,
            &rpc.out_rx,
            &mut rpc.emitted,
            "prompt-secret",
            &format!("oldest turn holding {secret} {}", filler_words(40)),
        )
        .await;
        prompt(
            &rpc.in_tx,
            &rpc.out_rx,
            &mut rpc.emitted,
            "prompt-clean",
            "later clean turn",
        )
        .await;

        let fold = request(
            &rpc.in_tx,
            &rpc.out_rx,
            &mut rpc.emitted,
            json!({ "id": "fold-privacy", "type": "compact", "keepRecentTokens": 1u32 }),
            "compact",
            "compact(secret-bearing oldest prefix)",
        )
        .await;
        assert_err(&fold, "compact");
        assert!(
            error_text(&fold).contains("PI_FOLD_PRIVACY"),
            "a prefix the privacy screen would change must refuse folding: {fold}"
        );

        let stats = session_stats(&rpc.in_tx, &rpc.out_rx, &mut rpc.emitted).await;
        assert_eq!(
            projection_stats(&stats).0,
            4,
            "the projection is unchanged after a privacy refusal"
        );

        rpc.shutdown().await;

        assert!(
            fold_rows(&session_file).is_empty(),
            "a refused fold appends nothing"
        );
        assert!(
            read_file(&session_file).contains(&secret),
            "refusing to fold must not rewrite or redact the durable message"
        );
    });
}

/// Busy guard: `foldId` alone is not enough — `compact` and `unfold` refuse
/// while a turn is in flight, and the projection is untouched afterwards.
#[test]
fn rpc_fold_and_unfold_refuse_while_the_agent_is_busy() {
    let harness = TestHarness::new("rpc_fold_and_unfold_refuse_while_the_agent_is_busy");
    let project_dir = harness.temp_path("project");
    let sessions_root = harness.temp_path("sessions");
    std::fs::create_dir_all(&project_dir).expect("create project dir");
    std::fs::create_dir_all(&sessions_root).expect("create session root");
    let session_name = "busy-session.jsonl";
    let session_file = sessions_root.join(session_name);
    let policy = fold_config(Some(ReductionPolicy::LosslessFold));

    let _ = common::run_async(seed_session(
        sessions_root.clone(),
        project_dir.clone(),
        session_name.to_string(),
        policy.clone(),
        "fold-replay".to_string(),
        2,
    ));

    let runtime = build_runtime();
    let handle = runtime.handle();
    let mut provider = ProjectionReplayProvider::new("fold-replay", "slow turn acknowledgement");
    provider.slow_first_turns(1);
    let replay = Arc::new(provider);

    runtime.block_on(async move {
        let session = open_session(
            sessions_root.clone(),
            session_name.to_string(),
            policy.clone(),
        )
        .await;
        let agent_session = build_agent_session(
            session,
            Arc::clone(&replay) as Arc<dyn Provider>,
            &project_dir,
            true,
        );
        let options = build_options(
            &handle,
            harness.temp_path("auth.json"),
            policy.clone(),
            project_dir.clone(),
            vec![replay_model_entry("fold-replay")],
        );
        let mut rpc = spawn_rpc_session(&handle, agent_session, options);

        let total_before =
            projection_stats(&session_stats(&rpc.in_tx, &rpc.out_rx, &mut rpc.emitted).await).0;
        assert_eq!(total_before, 6);

        send_only(
            &rpc.in_tx,
            json!({ "id": "slow-prompt", "type": "prompt", "message": "slow turn" }),
            "slow prompt",
        )
        .await;

        // The prompt ACK arrives while the turn is still streaming, so these two
        // commands are handled with the agent busy.
        let busy_unfold = request(
            &rpc.in_tx,
            &rpc.out_rx,
            &mut rpc.emitted,
            json!({ "id": "unfold-busy", "type": "unfold", "foldId": "any-fold-id" }),
            "unfold",
            "unfold(while busy)",
        )
        .await;
        assert_err(&busy_unfold, "unfold");
        assert!(
            error_text(&busy_unfold).contains("wait before running unfold"),
            "unfold must refuse while a turn is in flight: {busy_unfold}"
        );

        let busy_compact = request(
            &rpc.in_tx,
            &rpc.out_rx,
            &mut rpc.emitted,
            json!({
                "id": "compact-busy",
                "type": "compact",
                "keepRecentTokens": KEEP_RECENT_TOKENS,
            }),
            "compact",
            "compact(while busy)",
        )
        .await;
        assert_err(&busy_compact, "compact");
        assert!(
            error_text(&busy_compact).contains("wait before running compact"),
            "compact must refuse while a turn is in flight: {busy_compact}"
        );

        wait_until_idle(&rpc.in_tx, &rpc.out_rx, &mut rpc.emitted).await;
        assert_eq!(
            projection_stats(&session_stats(&rpc.in_tx, &rpc.out_rx, &mut rpc.emitted).await).0,
            total_before + 2,
            "only the completed turn's messages were added"
        );
        assert!(
            fold_rows(&session_file).is_empty(),
            "the refused compact appended no fold row"
        );

        rpc.shutdown().await;
    });
}

/// `PI_FOLD_CONTEXT` through RPC: a checkpoint on the path makes the oldest
/// projection unsupported for folding, and the refusal must not fall through
/// to ordinary summary compaction (which would silently discard the prefix
/// the policy promised to keep recoverable).
#[test]
fn rpc_fold_refuses_a_path_containing_a_checkpoint_with_pi_fold_context() {
    let harness =
        TestHarness::new("rpc_fold_refuses_a_path_containing_a_checkpoint_with_pi_fold_context");
    let project_dir = harness.temp_path("project");
    let sessions_root = harness.temp_path("sessions");
    std::fs::create_dir_all(&project_dir).expect("create project dir");
    std::fs::create_dir_all(&sessions_root).expect("create session root");
    let session_name = "checkpoint-session.jsonl";
    let session_file = sessions_root.join(session_name);
    let policy = fold_config(Some(ReductionPolicy::LosslessFold));

    let _ = common::run_async(seed_session(
        sessions_root.clone(),
        project_dir.clone(),
        session_name.to_string(),
        policy.clone(),
        "fold-replay".to_string(),
        2,
    ));

    let runtime = build_runtime();
    let handle = runtime.handle();
    let replay = Arc::new(ProjectionReplayProvider::new(
        "fold-replay",
        "checkpoint replay acknowledgement",
    ));

    runtime.block_on(async move {
        let session = open_session(
            sessions_root.clone(),
            session_name.to_string(),
            policy.clone(),
        )
        .await;
        let agent_session = build_agent_session(
            session,
            Arc::clone(&replay) as Arc<dyn Provider>,
            &project_dir,
            true,
        );
        let options = build_options(
            &handle,
            harness.temp_path("auth.json"),
            policy.clone(),
            project_dir.clone(),
            vec![replay_model_entry("fold-replay")],
        );
        let mut rpc = spawn_rpc_session(&handle, agent_session, options);

        let checkpoint = request(
            &rpc.in_tx,
            &rpc.out_rx,
            &mut rpc.emitted,
            json!({ "id": "cp-1", "type": "checkpoint", "name": "before-fold" }),
            "checkpoint",
            "checkpoint",
        )
        .await;
        assert_ok(&checkpoint, "checkpoint");

        let fold = request(
            &rpc.in_tx,
            &rpc.out_rx,
            &mut rpc.emitted,
            json!({ "id": "fold-cp", "type": "compact", "keepRecentTokens": KEEP_RECENT_TOKENS }),
            "compact",
            "compact(path with a checkpoint)",
        )
        .await;
        assert_err(&fold, "compact");
        assert!(
            error_text(&fold).contains("PI_FOLD_CONTEXT"),
            "a checkpointed projection must refuse folding: {fold}"
        );
        assert!(
            data_field(&fold, "summary").is_none(),
            "the refusal must not silently run ordinary summarization: {fold}"
        );

        rpc.shutdown().await;

        assert!(
            fold_rows(&session_file).is_empty(),
            "a refused fold appends nothing"
        );
        assert!(
            compaction_rows(&session_file).is_empty(),
            "no compaction was appended"
        );
        assert_eq!(
            header_version_of(&session_file),
            Some(u64::from(FOLD_VERSION))
        );
    });
}

/// `PI_FOLD_CONTEXT` through RPC on a session that already carries an ordinary
/// compaction row: the fold policy refuses rather than folding over a lossy
/// transform, and the existing compaction keeps its own projection intact.
#[test]
fn rpc_fold_refuses_a_path_containing_an_existing_compaction_with_pi_fold_context() {
    let harness = TestHarness::new(
        "rpc_fold_refuses_a_path_containing_an_existing_compaction_with_pi_fold_context",
    );
    let project_dir = harness.temp_path("project");
    let sessions_root = harness.temp_path("sessions");
    std::fs::create_dir_all(&project_dir).expect("create project dir");
    std::fs::create_dir_all(&sessions_root).expect("create session root");
    let session_name = "compacted-v4-session.jsonl";
    let session_file = sessions_root.join(session_name);
    let fold_policy = fold_config(Some(ReductionPolicy::LosslessFold));
    let ordinary_policy = fold_config(None);

    // A fold-capable (v4) session, so the version guard cannot be the reason.
    let (seed, _) = common::run_async(seed_session(
        sessions_root.clone(),
        project_dir.clone(),
        session_name.to_string(),
        fold_policy.clone(),
        "fold-summary-replay".to_string(),
        3,
    ));
    assert_eq!(seed.header.version, Some(FOLD_VERSION));

    let calls = Arc::new(AtomicUsize::new(0));
    let summarizer = Arc::new(CannedSummaryProvider {
        model_id: "fold-summary-replay",
        reply: "ordinary authored reply",
        summary: "ordinary summary marker ORDINARY-COMPACT-PROVED",
        calls: Arc::clone(&calls),
    });
    let runtime = build_runtime();
    let handle = runtime.handle();

    runtime.block_on(async move {
        // First connection: no policy, so ordinary compaction appends a
        // compaction row onto the v4 file.
        let session = open_session(
            sessions_root.clone(),
            session_name.to_string(),
            ordinary_policy.clone(),
        )
        .await;
        let agent_session = build_agent_session(
            session,
            Arc::clone(&summarizer) as Arc<dyn Provider>,
            &project_dir,
            true,
        );
        let options = build_options(
            &handle,
            harness.temp_path("auth.json"),
            ordinary_policy.clone(),
            project_dir.clone(),
            vec![replay_model_entry("fold-summary-replay")],
        );
        let mut rpc = spawn_rpc_session(&handle, agent_session, options);

        prompt(
            &rpc.in_tx,
            &rpc.out_rx,
            &mut rpc.emitted,
            "prompt-1",
            "authored turn",
        )
        .await;
        let compact = request(
            &rpc.in_tx,
            &rpc.out_rx,
            &mut rpc.emitted,
            json!({
                "id": "compact-1",
                "type": "compact",
                "reserveTokens": ORDINARY_RESERVE_TOKENS,
                "keepRecentTokens": ORDINARY_KEEP_RECENT_TOKENS,
            }),
            "compact",
            "compact(ordinary, first)",
        )
        .await;
        assert_ok(&compact, "compact");
        rpc.shutdown().await;
        assert_eq!(compaction_rows(&session_file).len(), 1);

        // Second connection: the fold policy is on, and the path now carries a
        // lossy transform.
        let reopened = open_session(
            sessions_root.clone(),
            session_name.to_string(),
            fold_policy.clone(),
        )
        .await;
        assert_eq!(reopened.header.version, Some(FOLD_VERSION));

        let fold_replay = Arc::new(ProjectionReplayProvider::new("fold-replay", "fold replay"));
        let agent_session = build_agent_session(
            reopened,
            Arc::clone(&fold_replay) as Arc<dyn Provider>,
            &project_dir,
            true,
        );
        let options = build_options(
            &handle,
            harness.temp_path("auth-2.json"),
            fold_policy.clone(),
            project_dir.clone(),
            vec![replay_model_entry("fold-replay")],
        );
        let mut rpc = spawn_rpc_session(&handle, agent_session, options);

        let fold = request(
            &rpc.in_tx,
            &rpc.out_rx,
            &mut rpc.emitted,
            json!({ "id": "fold-v4-compacted", "type": "compact", "keepRecentTokens": 1u32 }),
            "compact",
            "compact(path with an existing compaction)",
        )
        .await;
        assert_err(&fold, "compact");
        assert!(
            error_text(&fold).contains("PI_FOLD_CONTEXT"),
            "an existing lossy transform must refuse folding: {fold}"
        );

        rpc.shutdown().await;
        assert!(
            fold_rows(&session_file).is_empty(),
            "a refused fold appends nothing"
        );
        assert_eq!(
            compaction_rows(&session_file).len(),
            1,
            "the compaction survives"
        );
    });
}

/// A tampered archive must fail closed as `PI_FOLD_INTEGRITY`, and refuse both
/// to fold further and to unfold, without ever surfacing archive material.
#[test]
fn rpc_tampered_archive_fails_closed_with_pi_fold_integrity() {
    let harness = TestHarness::new("rpc_tampered_archive_fails_closed_with_pi_fold_integrity");
    let project_dir = harness.temp_path("project");
    let sessions_root = harness.temp_path("sessions");
    std::fs::create_dir_all(&project_dir).expect("create project dir");
    std::fs::create_dir_all(&sessions_root).expect("create session root");
    let session_name = "tampered-session.jsonl";
    let session_file = sessions_root.join(session_name);
    let policy = fold_config(Some(ReductionPolicy::LosslessFold));

    let _ = common::run_async(seed_session(
        sessions_root.clone(),
        project_dir.clone(),
        session_name.to_string(),
        policy.clone(),
        "fold-replay".to_string(),
        2,
    ));

    let runtime = build_runtime();
    let handle = runtime.handle();
    let replay = Arc::new(ProjectionReplayProvider::new(
        "fold-replay",
        "tampered replay",
    ));

    runtime.block_on(async move {
        let session = open_session(
            sessions_root.clone(),
            session_name.to_string(),
            policy.clone(),
        )
        .await;
        let agent_session = build_agent_session(
            session,
            Arc::clone(&replay) as Arc<dyn Provider>,
            &project_dir,
            true,
        );
        let options = build_options(
            &handle,
            harness.temp_path("auth.json"),
            policy.clone(),
            project_dir.clone(),
            vec![replay_model_entry("fold-replay")],
        );
        let mut rpc = spawn_rpc_session(&handle, agent_session, options);

        let fold = request(
            &rpc.in_tx,
            &rpc.out_rx,
            &mut rpc.emitted,
            json!({ "id": "fold-1", "type": "compact", "keepRecentTokens": KEEP_RECENT_TOKENS }),
            "compact",
            "compact(lossless fold)",
        )
        .await;
        assert_ok(&fold, "compact");
        let fold_id = require_data_str(&fold, "foldId", "compact(fold)").to_string();
        assert!(
            !fold_id.is_empty(),
            "the fold must report an id to unfold later"
        );
        let (digest, encoded) = expected_archive(&session_file);
        assert_archive_values_are_huntworthy(&digest, &encoded, &session_file);
        // Even the successful fold round-trip leaks nothing on the wire.
        assert_no_archive_leak(&rpc.emitted, &digest, &encoded);
        rpc.shutdown().await;

        // The id the client was handed names the durable archive row: its
        // `base` is flattened, so the entry id sits at the row's top level.
        let rows = fold_rows(&session_file);
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0].get("foldId").and_then(Value::as_str),
            Some(fold_id.as_str()),
            "the reported foldId names the durable archive row"
        );
        assert_eq!(
            rows[0].get("id").and_then(Value::as_str),
            Some(fold_id.as_str()),
            "the archive row's entry id is the foldId a client can unfold"
        );

        // Corrupt one character of the stored body, leaving its length and the
        // recorded digest untouched.
        let bytes = std::fs::read(&session_file).expect("read fold session");
        let position = bytes
            .windows(encoded.len())
            .position(|window| window == encoded.as_bytes())
            .expect("archive body on disk");
        let mut tampered = bytes.clone();
        let target = position + encoded.len() / 2;
        tampered[target] = if tampered[target] == b'A' { b'B' } else { b'A' };
        std::fs::write(&session_file, &tampered).expect("write tampered archive");
        assert_ne!(tampered, bytes, "the fixture must actually change the file");

        // Reopening a path whose fold archive no longer matches its digest
        // fails closed: the loader refuses rather than silently dropping the
        // overlay and serving the raw prefix as if nothing had folded.
        let tampered_open =
            Session::new(&session_cli(&session_file, &sessions_root), &policy).await;
        let error = tampered_open
            .err()
            .expect("a tampered fold archive must refuse to load");
        let text = error.to_string();
        assert!(
            text.contains("PI_FOLD_INTEGRITY"),
            "tampered archive must fail closed as PI_FOLD_INTEGRITY: {text}"
        );
        assert!(
            !text.contains(&encoded) && !text.contains(&digest),
            "the refusal must not echo archive material"
        );

        // No sibling file was written and the tampered bytes stay as authored,
        // i.e. nothing was silently repaired or dropped on the failed load.
        let bytes_after = std::fs::read(&session_file).expect("re-read tampered file");
        assert_eq!(
            bytes_after, tampered,
            "a failed load must not rewrite the file"
        );
        // The store maintains a `<session>.jsonl.lock` and an index in the
        // same directory. What must not appear is a second transcript-shaped
        // file, i.e. the loader must not repair, truncate, or back up the file.
        let transcripts: Vec<PathBuf> = walk_files(&sessions_root)
            .into_iter()
            .filter(|path| {
                path.file_name()
                    .and_then(std::ffi::OsStr::to_str)
                    .is_some_and(|name| {
                        name.starts_with("tampered-session") && !name.ends_with(".lock")
                    })
            })
            .collect();
        assert_eq!(
            transcripts,
            vec![session_file.clone()],
            "a failed fold load must not write a sidecar or backup transcript"
        );
    });
}

/// Prove the leak detector actually fires, and that it does not fire on the
/// legitimate fold surface. Without this, a case-3 pass could mean the detector
/// is inert; with it, the absence assertions carry weight.
#[test]
fn archive_leak_detector_fires_on_real_material_and_not_on_byte_counts() {
    let digest = "a".repeat(64);
    let encoded = leaky_base64_body();

    assert_frame_panics(
        &json!({"ok": true, "data": {"archive": {"sha256": digest, "encoded": encoded}}})
            .to_string(),
        &digest,
        &encoded,
        "an archive object",
    );
    assert_frame_panics(
        &json!({"ok": true, "data": {"summary": format!("prefix {digest} suffix")}}).to_string(),
        &digest,
        &encoded,
        "a digest embedded in prose",
    );
    assert_frame_panics(
        &json!({"ok": true, "data": {"note": &encoded}}).to_string(),
        &digest,
        &encoded,
        "the base64 body value",
    );
    assert_frame_panics(
        &json!({"ok": true, "data": {&digest: "x"}}).to_string(),
        &digest,
        &encoded,
        "a 64-hex object key",
    );

    // The intended public surface passes, including the two length-only counters
    // whose names contain `encoded` and `source` as substrings.
    let status = json!({
        "ok": true,
        "data": {
            "summary": "lossless fold abc12345: 3 messages folded, restorable via /unfold abc12345",
            "firstKeptEntryId": "9f2c1a7b",
            "foldId": "abc12345",
            "operation": "fold",
            "status": "folded",
            "firstEntryId": "1a2b3c4d",
            "messageCount": 3,
            "sourceBytes": 1234,
            "encodedBytes": 1648,
            "tokensBefore": 900,
            "tokensAfter": 410,
            "depth": 1
        }
    });
    assert_frame_free_of_archive(&status, &digest, &encoded, &status.to_string());
}

fn leaky_base64_body() -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(b"{\"messages\":[],\"native_entries\":[]}")
}

/// The detector must reject a frame that leaks `label`.
fn assert_frame_panics(raw: &str, digest: &str, encoded: &str, label: &str) {
    let parsed = parse_frame(raw);
    let outcome =
        std::panic::catch_unwind(|| assert_frame_free_of_archive(&parsed, digest, encoded, raw));
    assert!(
        outcome.is_err(),
        "the detector must reject a frame leaking {label}"
    );
}

/// `bd-8pz88`: an enabled auto-compaction turn that cannot fold (retention
/// budget `u32::MAX` keeps every turn, so no older complete turn qualifies)
/// must emit `auto_compaction_end` with the `PI_FOLD_NO_PREFIX` refusal and
/// no reduction applied, persist nothing, and let a later turn succeed.
#[test]
fn rpc_auto_compaction_refuses_with_pi_fold_no_prefix_and_persists_nothing() {
    let harness =
        TestHarness::new("rpc_auto_compaction_refuses_with_pi_fold_no_prefix_and_persists_nothing");
    let project_dir = harness.temp_path("project");
    let sessions_root = harness.temp_path("sessions");
    std::fs::create_dir_all(&project_dir).expect("create project dir");
    std::fs::create_dir_all(&sessions_root).expect("create session root");
    let session_name = "auto-refusal-session.jsonl";
    let session_file = sessions_root.join(session_name);
    let policy = fold_config(Some(ReductionPolicy::LosslessFold));

    let (_, ids) = common::run_async(seed_session(
        sessions_root.clone(),
        project_dir.clone(),
        session_name.to_string(),
        policy.clone(),
        "fold-replay".to_string(),
        2,
    ));
    assert_eq!(ids.len(), 6);

    let runtime = build_runtime();
    let handle = runtime.handle();
    let replay = Arc::new(ProjectionReplayProvider::new(
        "fold-replay",
        "auto-refusal acknowledgement",
    ));

    runtime.block_on(async move {
        let session = open_session(
            sessions_root.clone(),
            session_name.to_string(),
            policy.clone(),
        )
        .await;
        let tools = ToolRegistry::new(&[], &project_dir, None);
        let agent = Agent::new(
            replay.clone() as Arc<dyn Provider>,
            tools,
            AgentConfig::default(),
        );
        let session = Arc::new(asupersync::sync::Mutex::new(session));
        // Test-specific settings: enabled, a tiny window with zero reserve so
        // the auto-compaction gate opens deterministically, and a retention
        // budget larger than the transcript so the fold planner cannot pick a
        // prefix.
        let agent_session = AgentSession::new(
            agent,
            session,
            true,
            ResolvedCompactionSettings {
                enabled: true,
                context_window_tokens: 1,
                reserve_tokens: 0,
                keep_recent_tokens: u32::MAX,
                ..ResolvedCompactionSettings::default()
            },
        );
        let options = build_options(
            &handle,
            harness.temp_path("auth.json"),
            policy.clone(),
            project_dir.clone(),
            vec![replay_model_entry("fold-replay")],
        );
        let mut rpc = spawn_rpc_session(&handle, agent_session, options);

        let resp = request(
            &rpc.in_tx,
            &rpc.out_rx,
            &mut rpc.emitted,
            json!({ "id": "turn-1", "type": "prompt", "message": "turn before auto-compaction" }),
            "prompt",
            "prompt(start)",
        )
        .await;
        assert_ok(&resp, "prompt");

        // Deterministically wait for the auto_compaction_start/end pair. The
        // isStreaming flag clears before the compaction phase runs, so
        // idle polling alone cannot order this against the end event.
        // Deterministic wait: poll the raw output channel until the
        // auto_compaction_end frame arrives.
        let mut start_seen = false;
        let mut end_seen: Option<Value> = None;
        let wait_start = Instant::now();
        while wait_start.elapsed() < FOLD_WAIT {
            let lines = drain_rpc_output(&rpc.out_rx);
            for line in lines {
                let value = parse_frame(&line);
                match value["type"].as_str() {
                    Some("auto_compaction_start") => start_seen = true,
                    Some("auto_compaction_end") => {
                        end_seen = Some(value);
                        break;
                    }
                    _ => {}
                }
                if end_seen.is_some() {
                    break;
                }
            }
            if end_seen.is_some() {
                break;
            }
            asupersync::time::sleep(asupersync::time::wall_now(), Duration::from_millis(10)).await;
        }
        let end = end_seen.unwrap_or_else(|| {
            panic!(
                "auto_compaction_end never arrived; emitted={:?}",
                rpc.emitted
            )
        });
        assert!(
            start_seen,
            "auto_compaction_start must precede the end event"
        );
        assert_eq!(end["aborted"].as_bool(), Some(false), "aborted: {end}");
        assert_eq!(end["willRetry"].as_bool(), Some(false), "willRetry: {end}");
        assert!(
            end.get("result").is_none_or(Value::is_null),
            "a refused fold must not report a result: {end}"
        );
        let error = end["errorMessage"].as_str().unwrap_or("");
        assert!(
            error.contains("PI_FOLD_NO_PREFIX") && error.contains("no reduction applied"),
            "auto_compaction_end must carry the refusal reason: {end}"
        );

        // AgentSession can emit the refusal before the provider turn starts;
        // wait for BOTH phases to settle rather than treating that first event
        // as proof the whole RPC turn has already finished.
        let settle_start = Instant::now();
        loop {
            let state = get_state(&rpc.in_tx, &rpc.out_rx, &mut rpc.emitted).await;
            let idle = data_field(&state, "isStreaming").and_then(Value::as_bool) == Some(false)
                && data_field(&state, "isCompacting").and_then(Value::as_bool) == Some(false);
            if idle {
                break;
            }
            assert!(
                settle_start.elapsed() < FOLD_WAIT,
                "refusal left RPC busy: {state}"
            );
            asupersync::time::sleep(asupersync::time::wall_now(), Duration::from_millis(10)).await;
        }
        // Exercise the original admission state, not a fresh AgentSession that
        // could hide a leaked quarantine/compacting flag after refusal.
        prompt(
            &rpc.in_tx,
            &rpc.out_rx,
            &mut rpc.emitted,
            "same-live-turn",
            "same live turn after PI_FOLD_NO_PREFIX",
        )
        .await;
        let captured = serde_json::to_string(&replay.last_capture()).expect("captured request");
        assert!(captured.contains("same live turn after PI_FOLD_NO_PREFIX"));
        rpc.shutdown().await;
        assert!(
            fold_rows(&session_file).is_empty(),
            "no fold row may persist on refusal"
        );
        assert!(
            compaction_rows(&session_file).is_empty(),
            "no compaction row may persist on refusal"
        );

        // Reopening remains a separate durability check after live continuation.
        let runtime2 = build_runtime();
        let handle2 = runtime2.handle();
        let session2 = open_session(
            sessions_root.clone(),
            session_name.to_string(),
            policy.clone(),
        )
        .await;
        let tools2 = ToolRegistry::new(&[], &project_dir, None);
        let agent2 = Agent::new(
            replay.clone() as Arc<dyn Provider>,
            tools2,
            AgentConfig::default(),
        );
        let session2 = Arc::new(asupersync::sync::Mutex::new(session2));
        let agent_session2 = AgentSession::new(
            agent2,
            session2,
            true,
            ResolvedCompactionSettings {
                enabled: true,
                context_window_tokens: 1,
                reserve_tokens: 0,
                keep_recent_tokens: u32::MAX,
                ..ResolvedCompactionSettings::default()
            },
        );
        let options2 = build_options(
            &handle2,
            harness.temp_path("auth2.json"),
            policy.clone(),
            project_dir.clone(),
            vec![replay_model_entry("fold-replay")],
        );
        let mut rpc2 = spawn_rpc_session(&handle2, agent_session2, options2);
        prompt(
            &rpc2.in_tx,
            &rpc2.out_rx,
            &mut rpc2.emitted,
            "later-turn",
            "a later turn",
        )
        .await;
        let state = get_state(&rpc2.in_tx, &rpc2.out_rx, &mut rpc2.emitted).await;
        assert_eq!(
            data_field(&state, "isStreaming").and_then(Value::as_bool),
            Some(false)
        );
        rpc2.shutdown().await;
    });
}

#[test]
fn rpc_automatic_fold_repeats_on_the_same_live_instance() -> anyhow::Result<()> {
    let harness = TestHarness::new("rpc_automatic_fold_repeats_on_the_same_live_instance");
    let project_dir = harness.temp_path("project");
    let sessions_root = harness.temp_path("sessions");
    std::fs::create_dir_all(&project_dir).expect("project dir");
    std::fs::create_dir_all(&sessions_root).expect("sessions dir");
    let session_name = "repeated-auto.jsonl";
    let session_file = sessions_root.join(session_name);
    let policy = fold_config(Some(ReductionPolicy::LosslessFold));
    common::run_async(seed_session(
        sessions_root.clone(),
        project_dir.clone(),
        session_name.to_string(),
        policy.clone(),
        "fold-replay".to_string(),
        1,
    ));
    let runtime = build_runtime();
    let handle = runtime.handle();
    runtime.block_on(async {
        let session = open_session(
            sessions_root.clone(),
            session_name.to_string(),
            policy.clone(),
        )
        .await;
        let replay = Arc::new(ProjectionReplayProvider::new("fold-replay", "acknowledged"));
        let agent = Agent::new(
            replay.clone() as Arc<dyn Provider>,
            ToolRegistry::new(&[], &project_dir, None),
            AgentConfig::default(),
        );
        let agent_session = AgentSession::new(
            agent,
            Arc::new(asupersync::sync::Mutex::new(session)),
            true,
            ResolvedCompactionSettings {
                enabled: true,
                context_window_tokens: 1,
                reserve_tokens: 0,
                keep_recent_tokens: 1,
                ..ResolvedCompactionSettings::default()
            },
        );
        let options = build_options(
            &handle,
            harness.temp_path("auth.json"),
            policy.clone(),
            project_dir.clone(),
            vec![replay_model_entry("fold-replay")],
        );
        let mut rpc = spawn_rpc_session(&handle, agent_session, options);
        for depth in 1..=2 {
            let response = request(
                &rpc.in_tx,
                &rpc.out_rx,
                &mut rpc.emitted,
                json!({"id": format!("turn-{depth}"), "type": "prompt",
                    "message": format!("new turn {depth} {}", filler_words(100))}),
                "prompt",
                "repeated automatic fold",
            )
            .await;
            assert_ok(&response, "prompt");
            let started = Instant::now();
            loop {
                let completed = rpc
                    .emitted
                    .iter()
                    .map(|line| parse_frame(line))
                    .any(|frame| {
                        frame["type"] == "auto_compaction_end"
                            && frame["result"]["operation"] == "fold"
                            && frame["result"]["depth"] == depth
                    });
                if completed {
                    break;
                }
                assert!(
                    started.elapsed() < FOLD_WAIT,
                    "no automatic fold at depth {depth}"
                );
                request(
                    &rpc.in_tx,
                    &rpc.out_rx,
                    &mut rpc.emitted,
                    json!({"id": "auto-state", "type": "get_state"}),
                    "get_state",
                    "wait for durable fold",
                )
                .await;
                asupersync::time::sleep(asupersync::time::wall_now(), Duration::from_millis(10))
                    .await;
            }
        }
        let frames = rpc.emitted.clone();
        rpc.shutdown().await;
        assert_eq!(fold_rows(&session_file).len(), 2);
        assert!(compaction_rows(&session_file).is_empty());
        for row in fold_rows(&session_file) {
            let digest = row["archive"]["sha256"].as_str().expect("digest");
            let encoded = row["archive"]["encoded"].as_str().expect("archive");
            assert_no_archive_leak(&frames, digest, encoded);
        }
        let reopened = open_session(sessions_root, session_name.to_string(), policy).await;
        assert_eq!(reopened.fold_replay_failure(), None);
        // Shadow receives only the already validated, visible path. A resume
        // has no trusted source sidecar, even for native-looking tool names.
        let before = std::fs::read(&session_file)?;
        let visible = reopened.to_messages_for_current_path();
        let mut shadow = pi::compaction::shadow::Shadow::new(
            &Context::default(),
            "fold-replay",
            100,
            0,
            0,
            true,
        )
        .ok_or_else(|| anyhow::anyhow!("invalid shadow fixture budget"))?;
        shadow.append(&visible, pi::compaction::shadow::Evidence::Protected);
        let record = shadow.evaluate();
        anyhow::ensure!(record.projected_tokens >= record.threshold);
        anyhow::ensure!(record.eligible_tokens == 0);
        anyhow::ensure!(!record.would_reduce);
        anyhow::ensure!(before == std::fs::read(&session_file)?);
        Ok(())
    })
}
