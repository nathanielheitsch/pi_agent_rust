//! E2E: native read-turn completion and extension inactivity across agent surfaces.
//!
//! Every driven surface receives the same trusted workspace `.pi/extensions` fixture,
//! but no explicit extension argument. A standalone SDK session loads the exact fixture
//! as a control. Each binary surface must complete the cassette-backed native `read`
//! turn, persist its read result, and emit no callback sentinel from the fixture.
//!
//! Runtime extension-event equality is intentionally retired for the binary. The
//! parser and synthetic evaluator tests below remain as legacy detector checks; the
//! live acceptance verdict now reports native completion/read evidence and callback
//! inactivity rather than comparing observation-event streams.

mod common;

use common::{TestHarness, run_async};
use pi::extensions::{
    ExtensionEventName, ExtensionManager, JsExtensionLoadSpec, JsExtensionRuntimeHandle,
    PolicyProfile,
};
use pi::extensions_js::PiJsRuntimeConfig;
use pi::tools::ToolRegistry;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

/// Model id the cassette is recorded against.
const VCR_MODEL: &str = "claude-sonnet-4-20250514";
/// Cassette name, shared by every surface: the same turn, five times.
const VCR_TEST_NAME: &str = "extension_event_parity";
/// The user turn. Content is irrelevant; the cassette decides what happens.
const PROMPT: &str = "Read the sample file and summarise it.";
/// File the scripted tool call reads.
const SAMPLE_FILE: &str = "parity-sample.txt";
const SAMPLE_CONTENT: &str = "parity sample content\n";
/// Tool call id used by the cassette.
const TOOL_CALL_ID: &str = "toolu_parity_0001";
/// Final assistant response expected after the scripted native read.
const FINAL_TEXT: &str = "Parity done.";

/// Observation events that are coalesced, so their counts are not comparable.
const COALESCABLE: &[&str] = &["message_update", "tool_execution_update"];
/// Observation events that share the batch buffer and so keep arrival order.
const ORDERED_OBSERVATION: &[&str] = &[
    "message_start",
    "message_end",
    "tool_execution_start",
    "tool_execution_end",
];
/// Dispatched in-loop by the agent, so every surface gets them for free. Their
/// presence is the control: a surface missing these has a different problem.
const LIFECYCLE: &[&str] = &["agent_start", "agent_end", "turn_start", "turn_end"];
/// Hooks that can CHANGE what the agent does, also dispatched in-loop.
///
/// Included because bd-82331 rests on the claim that these were never affected
/// — an extension that modifies behaviour works everywhere, one that observes
/// did not — and a claim load-bearing enough to scope a bug around is worth a
/// test. If one of these ever moves to the per-surface route, this is where it
/// shows up, rather than in a bug report about one stack behaving differently.
const BEHAVIOUR: &[&str] = &[
    "input",
    "before_agent_start",
    "context",
    "before_provider_request",
    "tool_call",
    "tool_result",
];

/// Shared marker fixture used to positively test initialization and callbacks in the SDK.
/// Each generated copy uses an absolute sink and cwd confined to its own disposable workspace.
fn fixture_extension_source(workspace: &Path) -> String {
    let cwd =
        serde_json::to_string(&workspace.display().to_string()).expect("serialize marker cwd");
    let marker = |event: &str| {
        serde_json::to_string(
            &workspace
                .join(format!(".parity-extension-markers-{event}"))
                .display()
                .to_string(),
        )
        .expect("serialize marker path")
    };
    let init_marker = marker("init");
    let session_start_marker = marker("session_start");
    let agent_start_marker = marker("agent_start");
    format!(
        r#"export default async function init(pi) {{
  const record = async (path) => {{
    const result = await pi.exec("touch", [path], {{ cwd: {cwd} }});
    if (result.code !== 0 || result.killed) {{
      throw new Error("marker exec failed: " + JSON.stringify(result));
    }}
  }};
  await record({init_marker});
  pi.on("session_start", async () => {{ await record({session_start_marker}); }});
  pi.on("agent_start", async () => {{ await record({agent_start_marker}); }});
}}"#
    )
}

/// One surface under test.
struct Surface {
    /// Name used in the artifact and in failure messages.
    name: &'static str,
    /// The file that owns this surface's event routing, for the failure text.
    owner: &'static str,
    /// Whether driving it needs tmux, which not every host has.
    needs_tmux: bool,
}

const SURFACES: &[Surface] = &[
    Surface {
        name: "print-text",
        owner: "src/main.rs",
        needs_tmux: false,
    },
    Surface {
        name: "print-json",
        owner: "src/main.rs",
        needs_tmux: false,
    },
    Surface {
        name: "rpc",
        owner: "src/rpc.rs",
        needs_tmux: false,
    },
    Surface {
        name: "classic-tui",
        owner: "src/interactive/agent.rs",
        needs_tmux: true,
    },
    Surface {
        name: "ftui",
        owner: "src/sdk.rs (driven by src/interactive_ftui.rs)",
        needs_tmux: true,
    },
];

/// What one surface delivered.
#[derive(Debug, Clone)]
struct SurfaceRun {
    name: String,
    owner: String,
    /// `None` when the surface could not be driven here (no tmux). Recorded
    /// explicitly so a skipped surface can never read as a passing one.
    outcome: Option<SurfaceEvents>,
    skip_reason: Option<String>,
    /// Raw dispatch records, kept for the artifact so a failure is diagnosable
    /// without re-running.
    raw: Vec<String>,
    /// The tail of everything the surface logged. A surface that routed no
    /// observation events cannot explain itself through `raw`, which is empty
    /// by definition in exactly that case — this is what says whether the
    /// extension loaded at all.
    log_tail: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SurfaceEvents {
    /// Every event name in dispatch order, including coalescable ones.
    all: Vec<String>,
    /// Non-coalescable observation events in order. The comparable sequence.
    ordered_observation: Vec<String>,
    /// Every observation kind seen at least once.
    kinds: BTreeSet<String>,
    /// Lifecycle kinds seen at least once.
    lifecycle: BTreeSet<String>,
    /// Behaviour-hook kinds seen at least once.
    behaviour: BTreeSet<String>,
}

impl SurfaceEvents {
    fn from_names(names: Vec<String>) -> Self {
        let ordered_observation = names
            .iter()
            .filter(|name| ORDERED_OBSERVATION.contains(&name.as_str()))
            .cloned()
            .collect();
        let kinds = names
            .iter()
            .filter(|name| {
                ORDERED_OBSERVATION.contains(&name.as_str()) || COALESCABLE.contains(&name.as_str())
            })
            .cloned()
            .collect();
        let lifecycle = names
            .iter()
            .filter(|name| LIFECYCLE.contains(&name.as_str()))
            .cloned()
            .collect();
        let behaviour = names
            .iter()
            .filter(|name| BEHAVIOUR.contains(&name.as_str()))
            .cloned()
            .collect();
        Self {
            all: names,
            ordered_observation,
            kinds,
            lifecycle,
            behaviour,
        }
    }

    fn count_of(&self, name: &str) -> usize {
        self.all.iter().filter(|seen| seen.as_str() == name).count()
    }
}

/// Strip ANSI SGR sequences from log output.
///
/// `tracing_subscriber`'s fmt layer colourises field names, so a record reaches
/// this test as `\x1b[3mevent_name\x1b[0m\x1b[2m=\x1b[0mmessage_start` — the
/// literal `event_name=` never appears, and a parser looking for it silently
/// finds nothing on every surface. That is exactly the failure this test is
/// built to report, arriving from the instrument rather than the subject, which
/// is the worst way for it to be wrong. Strip first, then parse.
fn strip_ansi(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars();
    while let Some(ch) = chars.next() {
        if ch != '\u{1b}' {
            out.push(ch);
            continue;
        }
        // CSI: ESC [ ... final byte in @-~. Anything else: drop the ESC and
        // the single byte after it, which covers the short escapes.
        if chars.next() == Some('[') {
            for next in chars.by_ref() {
                if ('\u{40}'..='\u{7e}').contains(&next) {
                    break;
                }
            }
        }
    }
    out
}

/// Pull `ext.event.start` records out of pi's log output.
///
/// The fmt layer is installed with `with_target(false)`, so a record reads
/// `2026-..Z  INFO Extension event dispatch start event="ext.event.start"
/// event_name=message_start timeout_ms=30000` once the colour is stripped.
/// Accept the value quoted or not: whether a field is quoted depends on how it
/// was recorded, which is not a thing this test should be pinned to.
fn parse_dispatched_events(log: &str) -> Vec<String> {
    log.lines()
        .map(strip_ansi)
        .filter(|line| line.contains("ext.event.start"))
        .filter_map(|line| {
            let rest = line.split("event_name=").nth(1)?;
            let value = rest
                .split_whitespace()
                .next()?
                .trim_matches('"')
                .trim_end_matches(',');
            (!value.is_empty()).then(|| value.to_string())
        })
        .collect()
}

/// The last `LOG_TAIL_LINES` lines of a surface's log output.
fn log_tail(log: &str) -> Vec<String> {
    const LOG_TAIL_LINES: usize = 60;
    let lines: Vec<&str> = log.lines().collect();
    lines[lines.len().saturating_sub(LOG_TAIL_LINES)..]
        .iter()
        .map(|line| strip_ansi(line))
        .collect()
}

fn assert_session_contains_read_result(sessions: &Path, surface: &str) {
    fn session_has_read_result(path: &Path, surface: &str) -> bool {
        let entries = std::fs::read_dir(path).unwrap_or_else(|err| {
            panic!(
                "cannot read {surface} session directory {}: {err}",
                path.display()
            )
        });
        for entry in entries {
            let path = entry.expect("read session directory entry").path();
            if path.is_dir() {
                if session_has_read_result(&path, surface) {
                    return true;
                }
                continue;
            }
            if path.extension().and_then(|ext| ext.to_str()) != Some("jsonl") {
                continue;
            }
            let contents = std::fs::read_to_string(&path).unwrap_or_else(|err| {
                panic!("cannot read persisted session {}: {err}", path.display())
            });
            for line in contents.lines() {
                let entry: Value = serde_json::from_str(line).unwrap_or_else(|err| {
                    panic!("invalid JSONL session entry in {}: {err}", path.display())
                });
                let is_native_read_result = entry.get("type").and_then(Value::as_str)
                    == Some("message")
                    && entry.pointer("/message/role").and_then(Value::as_str) == Some("toolResult")
                    && entry.pointer("/message/toolName").and_then(Value::as_str) == Some("read")
                    && entry.pointer("/message/isError").and_then(Value::as_bool) == Some(false)
                    && entry
                        .pointer("/message/content")
                        .and_then(Value::as_array)
                        .is_some_and(|blocks| {
                            blocks.iter().any(|block| {
                                block.get("type").and_then(Value::as_str) == Some("text")
                                    && block.get("text").and_then(Value::as_str).is_some_and(
                                        |text| text.contains(SAMPLE_CONTENT.trim_end()),
                                    )
                            })
                        });
                if is_native_read_result {
                    return true;
                }
            }
        }
        false
    }
    assert!(
        session_has_read_result(sessions, surface),
        "{surface} did not persist a structured successful read toolResult under {}",
        sessions.display()
    );
}

fn assert_no_extension_markers(workdir: &Path, surface: &str) {
    for event in ["init", "session_start", "agent_start"] {
        let marker = workdir.join(format!(".parity-extension-markers-{event}"));
        assert!(
            !marker.try_exists().unwrap_or_else(|err| {
                panic!(
                    "cannot check {surface} extension marker {}: {err}",
                    marker.display()
                )
            }),
            "{surface} initialized or invoked the ambient extension; marker exists at {}",
            marker.display()
        );
    }
}

fn pi_binary() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_pi"))
}

/// Write the two-interaction cassette every surface replays.
///
/// The recorded requests constrain method and URL only. VCR treats an absent
/// recorded body as "do not constrain the body", and playback walks
/// interactions with a monotonic cursor, so the two are handed out in order:
/// the tool call first, the final text second.
///
/// That is deliberate. Pinning the body pins the system prompt and the tool
/// schema list, and this test would then fail whenever an unrelated prompt line
/// changed — the kind of failure that gets a test deleted rather than fixed. A
/// first version constrained `model` and `stream` and still failed to match,
/// which is the argument: what this test needs to be deterministic is the shape
/// of the TURN, and the responses below fix that completely. Request-shape
/// fidelity is the provider suites' job, and they do it properly.
#[allow(clippy::too_many_lines)]
fn write_parity_cassette(dir: &Path, read_path: &str) -> PathBuf {
    std::fs::create_dir_all(dir).expect("create cassette dir");
    let cassette_path = dir.join(format!("{VCR_TEST_NAME}.json"));

    let sse = |event: &str, data: &Value| -> String {
        let payload = serde_json::to_string(data).expect("serialize sse payload");
        format!("event: {event}\ndata: {payload}\n\n")
    };
    let tool_args = serde_json::to_string(&json!({ "path": read_path })).expect("tool args");

    // Turn one: a streaming tool call. Produces message_start, message_update,
    // message_end, then tool_execution_start / tool_execution_end.
    let tool_call_response = json!({
        "status": 200,
        "headers": [["Content-Type", "text/event-stream"]],
        "body_chunks": [
            sse("message_start", &json!({
                "type": "message_start",
                "message": { "usage": { "input_tokens": 42 } }
            })),
            sse("content_block_start", &json!({
                "type": "content_block_start",
                "index": 0,
                "content_block": { "type": "tool_use", "id": TOOL_CALL_ID, "name": "read" }
            })),
            sse("content_block_delta", &json!({
                "type": "content_block_delta",
                "index": 0,
                "delta": { "type": "input_json_delta", "partial_json": tool_args }
            })),
            sse("content_block_stop", &json!({ "type": "content_block_stop", "index": 0 })),
            sse("message_delta", &json!({
                "type": "message_delta",
                "delta": { "stop_reason": "tool_use" },
                "usage": { "output_tokens": 12 }
            })),
            sse("message_stop", &json!({ "type": "message_stop" })),
        ]
    });

    // Turn two: streaming text, in more than one delta so `message_update`
    // has something to coalesce and a surface that drops updates is visible.
    let text_response = json!({
        "status": 200,
        "headers": [["Content-Type", "text/event-stream"]],
        "body_chunks": [
            sse("message_start", &json!({
                "type": "message_start",
                "message": { "usage": { "input_tokens": 64 } }
            })),
            sse("content_block_start", &json!({
                "type": "content_block_start",
                "index": 0,
                "content_block": { "type": "text" }
            })),
            sse("content_block_delta", &json!({
                "type": "content_block_delta",
                "index": 0,
                "delta": { "type": "text_delta", "text": "Parity " }
            })),
            sse("content_block_delta", &json!({
                "type": "content_block_delta",
                "index": 0,
                "delta": { "type": "text_delta", "text": "done." }
            })),
            sse("content_block_stop", &json!({ "type": "content_block_stop", "index": 0 })),
            sse("message_delta", &json!({
                "type": "message_delta",
                "delta": { "stop_reason": "end_turn" },
                "usage": { "output_tokens": 8 }
            })),
            sse("message_stop", &json!({ "type": "message_stop" })),
        ]
    });

    let cassette = json!({
        "version": "1.0",
        "test_name": VCR_TEST_NAME,
        "recorded_at": "1970-01-01T00:00:00Z",
        "interactions": [
            {
                "request": {
                    "method": "POST",
                    "url": "https://api.anthropic.com/v1/messages",
                    "headers": [],
                },
                "response": tool_call_response,
            },
            {
                "request": {
                    "method": "POST",
                    "url": "https://api.anthropic.com/v1/messages",
                    "headers": [],
                },
                "response": text_response,
            },
        ]
    });

    std::fs::write(
        &cassette_path,
        serde_json::to_vec_pretty(&cassette).expect("serialize cassette"),
    )
    .expect("write cassette");
    cassette_path
}

/// Arguments every surface shares. Only the surface selector differs.
///
/// Ambient trusted-workspace surfaces run permissively so the SDK marker sink would
/// be observable if initialization happened; sessions remain enabled (no --no-session).
fn common_args() -> Vec<String> {
    vec![
        "--provider".to_string(),
        "anthropic".to_string(),
        "--model".to_string(),
        VCR_MODEL.to_string(),
        "--tools".to_string(),
        "read".to_string(),
        "--trust".to_string(),
        "--no-skills".to_string(),
        "--no-prompt-templates".to_string(),
        "--no-themes".to_string(),
        "--no-migrations".to_string(),
        "--thinking".to_string(),
        "off".to_string(),
        "--system-prompt".to_string(),
        "pi extension event parity harness".to_string(),
    ]
}

/// Write the settings every surface runs under.
///
/// Two features that default to ON make their own provider calls around a turn,
/// and both had to be turned off for this measurement to mean anything:
/// automatic session titling, which summarises the first exchange into a
/// session name, and the advisor, which reviews each turn with a second model.
/// The symptom was the scripted turn completing and printing its text, then the
/// run dying on a request the cassette had no interaction left for.
///
/// Padding the cassette instead would have hidden it and then produced a worse
/// failure: those extra calls emit `message_*` events of their own, on whichever
/// surfaces run them, and this test would have reported a parity failure that
/// was really a difference in post-turn housekeeping. Turning them off keeps the
/// measurement about the turn.
fn write_hermetic_settings(path: &Path) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("create settings dir");
    }
    std::fs::write(
        path,
        serde_json::to_vec_pretty(&json!({
            "advisor": { "enabled": false },
            "titling": { "autoTitle": false },
        }))
        .expect("serialize settings"),
    )
    .expect("write hermetic settings");
}

/// Environment every surface shares: isolation, VCR playback, and a log filter
/// narrow enough that the surface's own output cannot drown the records.
fn apply_common_env(command: &mut Command, agent_dir: &Path, cassette_dir: &Path) {
    let settings_path = agent_dir.join("settings.json");
    write_hermetic_settings(&settings_path);
    command
        .env("PI_CODING_AGENT_DIR", agent_dir)
        .env("PI_CONFIG_PATH", &settings_path)
        // Sessions stay enabled; this explicit directory is parsed below for read toolResult.
        .env("PI_SESSIONS_DIR", agent_dir.join("sessions"))
        .env("PI_PACKAGE_DIR", agent_dir.join("packages"))
        .env("PI_TEST_MODE", "1")
        .env("ANTHROPIC_API_KEY", "pi-parity-fixture-key")
        .env(pi::vcr::VCR_ENV_MODE, "playback")
        .env(pi::vcr::VCR_ENV_DIR, cassette_dir)
        .env("PI_VCR_TEST_NAME", VCR_TEST_NAME)
        // Dumps every request body VCR was asked to match, next to the
        // interactions it compared them against. Without it an unmatched
        // request is a sha256 and nothing else, which costs a full build cycle
        // to identify.
        .env("VCR_DEBUG_BODY_FILE", agent_dir.join("vcr-bodies.txt"))
        .env("RUST_LOG", "pi=info,pijs.ext.log=info");
}

/// Drive `pi -p`, optionally in JSON output mode, and collect what it logged.
#[allow(clippy::too_many_arguments)]
fn run_print_surface(
    harness: &TestHarness,
    name: &str,
    owner: &str,
    workdir: &Path,
    agent_dir: &Path,
    cassette_dir: &Path,
    json_output: bool,
) -> SurfaceRun {
    // Flags first, prompt last. `Cli::args` is `trailing_var_arg`, so every
    // token after the first positional is captured verbatim as another message
    // — putting the prompt first made pi run the turn, then try to run
    // "--provider" as a second prompt, with none of the flags applied. The
    // symptom was a third provider request the cassette had no interaction for,
    // and a default model and thinking budget in a body that was supposed to be
    // pinned by --model and --thinking.
    let mut command = Command::new(pi_binary()); // ubs:ignore false positive: Cargo provides the compiled test binary path.
    command
        .arg("-p")
        .args(common_args())
        .arg("--session-dir")
        .arg(agent_dir.join("sessions"));
    if json_output {
        command.args(["--mode", "json"]);
    }
    command.arg(PROMPT);
    apply_common_env(&mut command, agent_dir, cassette_dir);
    command.current_dir(workdir);

    let output = command.output().expect("run pi print surface");
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    harness
        .log()
        .info_ctx("surface", "print surface finished", |ctx| {
            ctx.push(("surface".into(), name.to_string()));
            ctx.push(("status".into(), format!("{:?}", output.status.code())));
            ctx.push(("stdout_bytes".into(), stdout.len().to_string()));
        });
    assert!(
        output.status.success(),
        "{name} must complete the scripted turn.\nstdout:\n{stdout}\nstderr:\n{stderr}\n\
         VCR request bodies:\n{}",
        std::fs::read_to_string(agent_dir.join("vcr-bodies.txt"))
            .unwrap_or_else(|err| format!("(no VCR body dump: {err})"))
    );
    assert!(
        stdout.contains(FINAL_TEXT),
        "{name} completed without the scripted assistant response: {stdout}"
    );
    assert_session_contains_read_result(&agent_dir.join("sessions"), name);

    let names = parse_dispatched_events(&stderr);
    SurfaceRun {
        name: name.to_string(),
        owner: owner.to_string(),
        outcome: Some(SurfaceEvents::from_names(names)),
        skip_reason: None,
        raw: stderr.lines().map(strip_ansi).collect(),
        log_tail: log_tail(&stderr),
    }
}

/// Read a piped stream on a helper thread so neither RPC channel can block the other.
fn rpc_line_reader<R: std::io::Read + Send + 'static>(
    stream: R,
) -> std::sync::mpsc::Receiver<std::io::Result<String>> {
    use std::io::{BufRead as _, BufReader};
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stream).lines() {
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    rx
}

/// Await both the correlated prompt acknowledgment and the turn terminal event.
fn await_rpc_turn(
    lines: &std::sync::mpsc::Receiver<std::io::Result<String>>,
) -> Result<(String, Value, Value), String> {
    use std::sync::mpsc::RecvTimeoutError;
    use std::time::{Duration, Instant};
    const TURN_TIMEOUT: Duration = Duration::from_secs(60);
    let start = Instant::now();
    let mut transcript = String::new();
    let mut response = None;
    let mut agent_end = None;
    while response.is_none() || agent_end.is_none() {
        let remaining = TURN_TIMEOUT.saturating_sub(start.elapsed());
        if remaining.is_zero() {
            return Err("timed out awaiting prompt response and agent_end".into());
        }
        let line = match lines.recv_timeout(remaining) {
            Ok(Ok(line)) => line,
            Ok(Err(error)) => return Err(format!("reading RPC stdout: {error}")),
            Err(RecvTimeoutError::Timeout) => {
                return Err("timed out awaiting prompt response and agent_end".into());
            }
            Err(RecvTimeoutError::Disconnected) => {
                return Err("RPC stdout closed before turn completion".into());
            }
        };
        transcript.push_str(&line);
        transcript.push('\n');
        let value: Value = serde_json::from_str(&line)
            .map_err(|error| format!("invalid RPC JSON: {error}: {line}"))?;
        match value.get("type").and_then(Value::as_str) {
            Some("response") if value["id"] == "parity-prompt" => response = Some(value),
            Some("agent_end") => agent_end = Some(value),
            _ => {}
        }
    }
    Ok((
        transcript,
        response.expect("response observed"),
        agent_end.expect("agent_end observed"),
    ))
}

/// Extract text from the terminal assistant message included in `agent_end`.
fn rpc_final_assistant_text(agent_end: &Value) -> String {
    agent_end["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|message| message["role"] == "assistant")
        .flat_map(|message| message["content"].as_array().into_iter().flatten())
        .filter(|part| part["type"] == "text")
        .filter_map(|part| part["text"].as_str())
        .collect()
}

/// Drive pi RPC through one prompt request and collect what it logged.
fn run_rpc_surface(
    harness: &TestHarness,
    workdir: &Path,
    agent_dir: &Path,
    cassette_dir: &Path,
) -> SurfaceRun {
    use std::io::Write as _;
    use std::time::Duration;

    let mut command = Command::new(pi_binary()); // ubs:ignore false positive: Cargo provides the compiled test binary path.
    command.arg("--rpc").args(common_args());
    apply_common_env(&mut command, agent_dir, cassette_dir);
    command
        .current_dir(workdir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().expect("spawn pi RPC");
    let stdout_lines = rpc_line_reader(child.stdout.take().expect("rpc stdout"));
    let mut stderr_pipe = child.stderr.take().expect("rpc stderr");
    let stderr_reader = std::thread::spawn(move || {
        let mut stderr = Vec::new();
        std::io::Read::read_to_end(&mut stderr_pipe, &mut stderr).map(|_| stderr)
    });
    let request = json!({"id":"parity-prompt","type":"prompt","message":PROMPT});
    let write_result = child
        .stdin
        .as_mut()
        .expect("rpc stdin")
        .write_all(format!("{request}\n").as_bytes())
        .and_then(|()| child.stdin.as_mut().expect("rpc stdin").flush());
    let turn = write_result
        .map_err(|error| format!("writing RPC prompt: {error}"))
        .and_then(|()| await_rpc_turn(&stdout_lines));
    drop(child.stdin.take());
    if turn.is_err() {
        let _ = child.kill();
    }
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let mut exited = false;
    while std::time::Instant::now() < deadline {
        if child.try_wait().expect("poll pi RPC").is_some() {
            exited = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    if !exited {
        let _ = child.kill();
    }
    let status = child.wait().expect("reap pi RPC");
    let stderr = stderr_reader
        .join()
        .expect("join RPC stderr reader")
        .expect("read RPC stderr");
    let stderr = String::from_utf8_lossy(&stderr).into_owned();
    let (transcript, response, agent_end) =
        turn.unwrap_or_else(|error| panic!("{error}; stderr: {stderr}"));
    assert!(exited, "pi RPC did not exit after stdin EOF: {stderr}");
    assert!(
        status.success(),
        "pi RPC process failed after its prompt: {stderr}"
    );
    assert_eq!(response["success"], true, "RPC prompt failed: {response}");
    assert!(agent_end["error"].is_null(), "RPC turn failed: {agent_end}");
    let final_text = rpc_final_assistant_text(&agent_end);
    assert!(
        final_text.contains(FINAL_TEXT),
        "RPC native turn missed final assistant response: {final_text:?}; transcript: {transcript}"
    );
    harness
        .log()
        .info_ctx("surface", "rpc surface finished", |ctx| {
            ctx.push(("status".into(), format!("{:?}", status.code())));
            ctx.push((
                "transcript_lines".into(),
                transcript.lines().count().to_string(),
            ));
        });
    // The binary runner sets PI_SESSIONS_DIR to agent_dir/sessions; do not disable it.
    assert_session_contains_read_result(&agent_dir.join("sessions"), "rpc");
    let names = parse_dispatched_events(&stderr);
    SurfaceRun {
        name: "rpc".to_string(),
        owner: "src/rpc.rs".to_string(),
        outcome: Some(SurfaceEvents::from_names(names)),
        skip_reason: None,
        raw: stderr.lines().map(strip_ansi).collect(),
        log_tail: log_tail(&stderr),
    }
}

/// Drive one of the two interactive stacks under tmux.
///
/// These are the surfaces that cannot be driven any other way: they own the
/// terminal, so the event records go to `<global_dir>/logs/tui.log` instead of
/// stderr, and the turn has to be typed. `None` here means tmux is missing,
/// which the caller records as an explicit skip rather than a pass.
#[cfg(unix)]
fn run_tmux_surface(name: &str, owner: &str, classic: bool) -> Option<SurfaceRun> {
    use common::tmux::TuiSession;
    use std::time::Duration;

    let mut session = TuiSession::new(&format!("extension_event_parity_{name}"))?;
    let workdir = session.harness.temp_dir().to_path_buf();
    std::fs::write(workdir.join(SAMPLE_FILE), SAMPLE_CONTENT).expect("write sample file");
    write_ambient_fixture(&workdir);
    let cassette_dir = session.harness.temp_path("vcr");
    write_parity_cassette(&cassette_dir, SAMPLE_FILE);

    // TuiSession points PI_CONFIG_PATH at a .toml; give it the same hermetic
    // JSON settings the other surfaces run under so the advisor stays off here
    // too and all five drive the identical turn.
    let settings_path = session.harness.temp_path("pi-settings.json");
    write_hermetic_settings(&settings_path);
    session.set_env("PI_CONFIG_PATH", &settings_path.display().to_string());
    session.set_env(pi::vcr::VCR_ENV_MODE, "playback");
    session.set_env(pi::vcr::VCR_ENV_DIR, &cassette_dir.display().to_string());
    session.set_env("PI_VCR_TEST_NAME", VCR_TEST_NAME);
    // TuiSession sets RUST_LOG=info by default, which would bury the records
    // under everything else pi logs at info during startup.
    session.set_env("RUST_LOG", "pi=info,pijs.ext.log=info");
    // TuiSession sets PI_SESSIONS_DIR to <harness>/env/sessions; this remains enabled.

    let mut args: Vec<String> = Vec::new();
    if classic {
        args.push("--classic".to_string());
    }
    args.extend(common_args());
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    session.launch(&arg_refs);

    // Both stacks print a banner; neither shares the other's wording.
    session.tmux.wait_for_pane_contains_any(
        &["Welcome to Pi!", "pi interactive stack"],
        Duration::from_secs(30),
    );
    let pane =
        session.send_text_and_wait("parity_turn", PROMPT, FINAL_TEXT, Duration::from_secs(60));
    assert!(
        pane.contains(FINAL_TEXT),
        "{name} did not complete the native turn: {pane}"
    );
    session.exit_gracefully();
    session.write_artifacts();

    let log_path = workdir
        .join("env")
        .join("agent")
        .join("logs")
        .join("tui.log");
    let missing_log = format!(
        "{name} must write its tracing output to {}",
        log_path.display()
    );
    let log = std::fs::read_to_string(&log_path).expect(&missing_log);
    assert_no_extension_markers(&workdir, name);
    assert_session_contains_read_result(&workdir.join("env/sessions"), name);
    let names = parse_dispatched_events(&log);
    Some(SurfaceRun {
        name: name.to_string(),
        owner: owner.to_string(),
        outcome: Some(SurfaceEvents::from_names(names)),
        skip_reason: None,
        raw: log.lines().map(strip_ansi).collect(),
        log_tail: log_tail(&log),
    })
}

// The TUI surfaces are driven through a real tmux session, which this harness
// only knows how to do on Unix; `None` records the surface as skipped.
#[cfg(not(unix))]
#[allow(clippy::missing_const_for_fn)]
fn run_tmux_surface(_name: &str, _owner: &str, _classic: bool) -> Option<SurfaceRun> {
    None
}

/// Write the per-surface JSONL artifact bd-82331 asks for.
///
/// One object per surface, carrying everything a reader needs to tell WHICH
/// surface diverged and WHERE without re-running: the surface name and the file
/// that owns its routing, the full ordered event list, the comparable
/// sub-sequence, per-kind counts, the raw log lines behind all of it, and an
/// explicit verdict line. A skipped surface says so in the same field rather
/// than being absent, because an absent row reads as a pass.
fn write_parity_artifact(
    harness: &TestHarness,
    runs: &[SurfaceRun],
    verdicts: &[(String, String)],
) {
    let mut lines = String::new();
    for run in runs {
        let verdict = verdicts
            .iter()
            .find(|(name, _)| *name == run.name)
            .map_or("UNKNOWN", |(_, verdict)| verdict.as_str());
        let record = run.outcome.as_ref().map_or_else(
            || {
                json!({
                    "schema": "pi.ext.event_parity.v1",
                    "surface": run.name,
                    "routing_owner": run.owner,
                    "verdict": verdict,
                    "skipped": true,
                    "skip_reason": run.skip_reason,
                })
            },
            |events| {
                let mut counts = serde_json::Map::new();
                for name in ORDERED_OBSERVATION
                    .iter()
                    .chain(COALESCABLE)
                    .chain(LIFECYCLE)
                    .chain(BEHAVIOUR)
                {
                    counts.insert((*name).to_string(), json!(events.count_of(name)));
                }
                json!({
                    "schema": "pi.ext.event_parity.v1",
                    "surface": run.name,
                    "routing_owner": run.owner,
                    "verdict": verdict,
                    "skipped": false,
                    "event_sequence": events.all,
                    "ordered_observation_sequence": events.ordered_observation,
                    "observation_kinds": events.kinds,
                    "lifecycle_kinds": events.lifecycle,
                    "behaviour_kinds": events.behaviour,
                    "counts_per_kind": counts,
                    "raw_dispatch_records": run.raw,
                    "log_tail": run.log_tail,
                })
            },
        );
        let _ = writeln!(
            lines,
            "{}",
            serde_json::to_string(&record).expect("serialize parity record")
        );
    }
    let path = harness.temp_path("extension_event_parity.jsonl");
    std::fs::write(&path, lines).expect("write parity artifact");
    harness.record_artifact("extension_event_parity.jsonl", &path);
}

/// Render the first divergence in full, both sides, so a failure is readable.
fn describe_divergence(baseline: &SurfaceRun, other: &SurfaceRun) -> String {
    let (Some(left), Some(right)) = (baseline.outcome.as_ref(), other.outcome.as_ref()) else {
        return String::new();
    };
    let mut out = String::new();
    let _ = writeln!(
        out,
        "  {} ({}) vs {} ({})",
        baseline.name, baseline.owner, other.name, other.owner
    );
    let index = left
        .ordered_observation
        .iter()
        .zip(&right.ordered_observation)
        .position(|(a, b)| a != b)
        .unwrap_or_else(|| {
            left.ordered_observation
                .len()
                .min(right.ordered_observation.len())
        });
    let _ = writeln!(out, "    first differing index: {index}");
    let _ = writeln!(out, "    {}: {:?}", baseline.name, left.ordered_observation);
    let _ = writeln!(out, "    {}: {:?}", other.name, right.ordered_observation);
    let _ = writeln!(out, "    {} kinds: {:?}", baseline.name, left.kinds);
    let _ = writeln!(out, "    {} kinds: {:?}", other.name, right.kinds);
    out
}

/// The result of comparing what every surface delivered.
#[derive(Debug, Default)]
struct ParityOutcome {
    /// Surfaces that loaded the extension and routed nothing to it.
    silent: Vec<String>,
    /// Rendered differences against the baseline surface.
    divergences: Vec<String>,
    /// Per-surface PASS / FAIL / SKIPPED, for the artifact.
    verdicts: Vec<(String, String)>,
}

impl ParityOutcome {
    const fn is_clean(&self) -> bool {
        self.silent.is_empty() && self.divergences.is_empty()
    }
}

/// Compare the driven surfaces against the first of them.
///
/// Pure, and separated from the test body on purpose: bd-82331 asks that
/// removing the routing from one surface fail this test *naming that surface*,
/// and the honest way to check that is to feed this function a surface with the
/// routing removed and read the message. `parity_failure_names_the_surface_*`
/// below do exactly that, so the detector is tested rather than assumed.
fn evaluate_parity(runs: &[SurfaceRun]) -> ParityOutcome {
    let mut outcome = ParityOutcome::default();
    let driven: Vec<&SurfaceRun> = runs.iter().filter(|run| run.outcome.is_some()).collect();
    let Some(baseline) = driven.first().copied() else {
        return outcome;
    };
    let baseline_events = baseline
        .outcome
        .as_ref()
        .expect("driven surface has events");

    for run in &driven {
        let events = run.outcome.as_ref().expect("driven surface has events");
        if events.kinds.is_empty() {
            outcome.silent.push(format!(
                "  {} ({}) delivered no observation events at all\n    last lines it logged:\n{}",
                run.name,
                run.owner,
                run.log_tail
                    .iter()
                    .map(|line| format!("      {line}"))
                    .collect::<Vec<_>>()
                    .join("\n")
            ));
        }
    }

    for run in driven.iter().skip(1) {
        let events = run.outcome.as_ref().expect("driven surface has events");
        if events.ordered_observation == baseline_events.ordered_observation
            && events.kinds == baseline_events.kinds
        {
            outcome
                .verdicts
                .push((run.name.clone(), "PASS".to_string()));
        } else {
            outcome.divergences.push(describe_divergence(baseline, run));
            outcome
                .verdicts
                .push((run.name.clone(), "FAIL".to_string()));
        }
    }
    let baseline_verdict = if outcome.is_clean() {
        "PASS (baseline)"
    } else {
        "BASELINE"
    };
    outcome
        .verdicts
        .push((baseline.name.clone(), baseline_verdict.to_string()));
    for run in runs.iter().filter(|run| run.outcome.is_none()) {
        outcome
            .verdicts
            .push((run.name.clone(), "SKIPPED".to_string()));
    }
    outcome
}

#[test]
#[allow(clippy::too_many_lines)]
fn native_turns_complete_without_extension_callbacks_across_surfaces() {
    let harness = TestHarness::new("extension_event_parity");
    harness.section("drive native read turns with trusted ambient extension markers");
    let cassette_dir = harness.temp_path("vcr");
    let cassette_path = write_parity_cassette(&cassette_dir, SAMPLE_FILE);
    harness.record_artifact("extension_event_parity.cassette.json", &cassette_path);

    let control_workspace = harness.create_dir("sdk-control-workspace");
    let control_fixture = write_ambient_fixture(&control_workspace);
    assert_sdk_positive_control(&control_fixture, &control_workspace);

    let mut runs = Vec::new();
    for surface in SURFACES {
        if surface.needs_tmux {
            let classic = surface.name == "classic-tui";
            runs.push(
                run_tmux_surface(surface.name, surface.owner, classic).unwrap_or_else(|| {
                    SurfaceRun {
                        name: surface.name.to_string(),
                        owner: surface.owner.to_string(),
                        outcome: None,
                        skip_reason: Some(
                            "tmux unavailable; interactive surface not driven".to_string(),
                        ),
                        raw: Vec::new(),
                        log_tail: Vec::new(),
                    }
                }),
            );
            continue;
        }
        let workdir = harness.create_dir(format!("workspace-{}", surface.name));
        let fixture = write_ambient_fixture(&workdir);
        harness.record_artifact(format!("{}-ambient-extension.mjs", surface.name), fixture);
        std::fs::write(workdir.join(SAMPLE_FILE), SAMPLE_CONTENT).expect("write sample input");
        let agent_dir = harness.create_dir(format!("agent-{}", surface.name));
        let run = if surface.name == "rpc" {
            run_rpc_surface(&harness, &workdir, &agent_dir, &cassette_dir)
        } else {
            run_print_surface(
                &harness,
                surface.name,
                surface.owner,
                &workdir,
                &agent_dir,
                &cassette_dir,
                surface.name == "print-json",
            )
        };
        assert_no_extension_markers(&workdir, surface.name);
        runs.push(run);
    }
    let required = ["print-text", "print-json", "rpc"];
    for name in required {
        assert!(
            runs.iter()
                .any(|run| run.name == name && run.outcome.is_some()),
            "required non-tmux native surface {name} was not driven"
        );
    }
    assert!(
        runs.iter().filter(|run| run.outcome.is_some()).count() >= required.len(),
        "all three required non-tmux surfaces must run"
    );
    let verdicts = runs
        .iter()
        .map(|run| {
            (
                run.name.clone(),
                if run.outcome.is_some() {
                    "PASS: native read succeeded; extension init and callbacks absent".to_string()
                } else {
                    "SKIPPED".to_string()
                },
            )
        })
        .collect::<Vec<_>>();
    write_parity_artifact(&harness, &runs, &verdicts);
}

fn write_ambient_fixture(workspace: &Path) -> PathBuf {
    let fixture = workspace.join(".pi/extensions/parity-extension.mjs");
    std::fs::create_dir_all(fixture.parent().expect("fixture parent"))
        .expect("create trusted extension dir");
    std::fs::write(&fixture, fixture_extension_source(workspace))
        .expect("write ambient extension fixture");
    fixture
}

fn assert_sdk_positive_control(extension_path: &Path, control_project: &Path) {
    let manager = ExtensionManager::new();
    manager.set_cwd(control_project.display().to_string());
    let tools = Arc::new(ToolRegistry::new(&[], control_project, None));
    let runtime_config = PiJsRuntimeConfig {
        cwd: control_project.display().to_string(),
        ..Default::default()
    };
    let spec = JsExtensionLoadSpec::from_entry_path(extension_path)
        .expect("parse exact ambient marker fixture for SDK control");
    let manager_for_runtime = manager;
    run_async(async move {
        let runtime = JsExtensionRuntimeHandle::start_with_policy(
            runtime_config,
            tools,
            manager_for_runtime.clone(),
            PolicyProfile::Permissive.to_policy(),
        )
        .await
        .expect("start SDK positive-control extension runtime");
        manager_for_runtime.set_js_runtime(runtime);
        manager_for_runtime
            .load_js_extensions(vec![spec])
            .await
            .expect("load exact extension fixture through SDK control");
        manager_for_runtime
            .dispatch_event(ExtensionEventName::SessionStart, None)
            .await
            .expect("dispatch SDK control session_start event");
        manager_for_runtime
            .dispatch_event(ExtensionEventName::AgentStart, None)
            .await
            .expect("dispatch SDK control agent_start event");
        assert!(
            manager_for_runtime.shutdown(Duration::from_secs(3)).await,
            "SDK positive-control runtime should shut down cleanly"
        );
    });
    for event in ["init", "session_start", "agent_start"] {
        let marker = control_project.join(format!(".parity-extension-markers-{event}"));
        assert!(
            marker.is_file(),
            "SDK control did not create {} via pi.exec with explicit cwd/argv",
            marker.display()
        );
    }
}

/// Build a surface that delivered a full, healthy turn.
fn healthy_surface(name: &str) -> SurfaceRun {
    SurfaceRun {
        name: name.to_string(),
        owner: format!("src/{name}.rs"),
        outcome: Some(SurfaceEvents::from_names(vec![
            "input".to_string(),
            "before_agent_start".to_string(),
            "agent_start".to_string(),
            "turn_start".to_string(),
            "context".to_string(),
            "before_provider_request".to_string(),
            "message_start".to_string(),
            "message_update".to_string(),
            "message_end".to_string(),
            "tool_call".to_string(),
            "tool_execution_start".to_string(),
            "tool_execution_end".to_string(),
            "tool_result".to_string(),
            "turn_end".to_string(),
            "agent_end".to_string(),
        ])),
        skip_reason: None,
        raw: Vec::new(),
        log_tail: Vec::new(),
    }
}

/// MUTATION SENSITIVITY (bd-82331): a surface whose routing was removed fails,
/// and the failure says which one.
///
/// This is the check the acceptance criterion asks somebody to actually run.
/// Removing `dispatch_agent_event_lazy` from a surface makes it deliver the
/// four lifecycle events and nothing else — that is precisely the shape of the
/// original bug — so that is what is simulated here.
#[test]
fn parity_failure_names_the_surface_that_stopped_routing() {
    let mut broken = healthy_surface("rpc");
    broken.outcome = Some(SurfaceEvents::from_names(vec![
        "agent_start".to_string(),
        "turn_start".to_string(),
        "turn_end".to_string(),
        "agent_end".to_string(),
    ]));

    let outcome = evaluate_parity(&[healthy_surface("main"), broken]);

    assert!(
        !outcome.is_clean(),
        "a surface that routes nothing must fail"
    );
    let report = format!(
        "{}{}",
        outcome.silent.join("\n"),
        outcome.divergences.join("\n")
    );
    assert!(
        report.contains("rpc"),
        "the failure must name the surface that stopped routing, so nobody has to bisect five \
         surfaces to find it; got:\n{report}"
    );
    assert!(
        outcome
            .verdicts
            .iter()
            .any(|(name, verdict)| name == "rpc" && verdict == "FAIL"),
        "the artifact verdict for the broken surface must be FAIL: {:?}",
        outcome.verdicts
    );
}

/// A surface that loses only part of the stream is caught too, with the index.
#[test]
fn parity_failure_names_the_surface_that_lost_part_of_the_stream() {
    let mut partial = healthy_surface("ftui");
    partial.outcome = Some(SurfaceEvents::from_names(vec![
        "agent_start".to_string(),
        "turn_start".to_string(),
        "message_start".to_string(),
        "message_update".to_string(),
        "message_end".to_string(),
        "turn_end".to_string(),
        "agent_end".to_string(),
    ]));

    let outcome = evaluate_parity(&[healthy_surface("main"), partial]);

    assert!(
        !outcome.is_clean(),
        "a surface missing tool events must fail"
    );
    let report = outcome.divergences.join("\n");
    assert!(report.contains("ftui"), "{report}");
    assert!(
        report.contains("first differing index"),
        "the failure must point at where the streams diverged: {report}"
    );
    assert!(
        report.contains("tool_execution_start"),
        "the failure must show the events that went missing: {report}"
    );
}

/// Identical surfaces agree, so the comparison is not trivially failing.
#[test]
fn parity_passes_when_every_surface_delivers_the_same_stream() {
    let outcome = evaluate_parity(&[
        healthy_surface("main"),
        healthy_surface("rpc"),
        healthy_surface("sdk"),
    ]);
    assert!(
        outcome.is_clean(),
        "identical surfaces must compare clean: silent={:?} divergences={:?}",
        outcome.silent,
        outcome.divergences
    );
    assert_eq!(outcome.verdicts.len(), 3);
}

/// A skipped surface is recorded as skipped, never silently dropped.
#[test]
fn a_surface_that_could_not_be_driven_is_recorded_as_skipped() {
    let skipped = SurfaceRun {
        name: "classic-tui".to_string(),
        owner: "src/interactive/agent.rs".to_string(),
        outcome: None,
        skip_reason: Some("tmux is not available on this host".to_string()),
        raw: Vec::new(),
        log_tail: Vec::new(),
    };
    let outcome = evaluate_parity(&[healthy_surface("main"), skipped]);
    assert!(outcome.is_clean(), "a skip is not a failure");
    assert!(
        outcome
            .verdicts
            .iter()
            .any(|(name, verdict)| name == "classic-tui" && verdict == "SKIPPED"),
        "a surface that was not driven must say so rather than be absent: {:?}",
        outcome.verdicts
    );
}

/// The log parser reads what the host actually writes, including a TUI log.
#[test]
fn dispatch_records_are_parsed_from_pi_log_output() {
    // The third line carries the ANSI field colouring pi actually emits.
    let log = concat!(
        "2026-09-11T04:00:00.000000Z  INFO Extension event dispatch start ",
        "event=\"ext.event.start\" event_name=message_start timeout_ms=30000\n",
        "2026-09-11T04:00:00.001000Z  INFO something else entirely\n",
        "\u{1b}[2m2026-09-11T04:00:00.002000Z\u{1b}[0m \u{1b}[32m INFO\u{1b}[0m ",
        "Extension event dispatch start \u{1b}[3mevent\u{1b}[0m\u{1b}[2m=\u{1b}[0m",
        "\"ext.event.start\" \u{1b}[3mevent_name\u{1b}[0m\u{1b}[2m=\u{1b}[0m",
        "tool_execution_start \u{1b}[3mtimeout_ms\u{1b}[0m\u{1b}[2m=\u{1b}[0m30000\n",
    );
    assert_eq!(
        parse_dispatched_events(log),
        vec![
            "message_start".to_string(),
            "tool_execution_start".to_string()
        ],
        "the parser must accept the field quoted or bare: which one tracing emits depends on how \
         the field was recorded, and this test should not be pinned to that"
    );
}
