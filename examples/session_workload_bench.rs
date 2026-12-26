//! Session workload benchmark helper:
//! - `prepare`: create a large session file with synthetic messages
//! - `workload`: open/resume, append messages, save, emit timing JSON
//! - `prepare-realistic` / `workload-realistic`: daily-usage simulation with
//!   compactions, extension activity, slash-like state changes, forks, and exports.
//! - `index`: save two new sessions, save `--append` more messages one at a time,
//!   then query the index twice. Always uses a temporary root, not `--session`.
//! - `fleet`: synthetic cross-process fleet client. Requires explicit
//!   `--session <existing-directory>` as the shared sessions root (never a
//!   default user root); speaks a stdin/stdout JSON-line protocol driven by
//!   an external driver, with one `Session::create_with_dir` per process.
//!   Set `PI_BENCH_CORE=1` on macOS/Linux to share exact token tables in
//!   a fresh, private fleet root. Pass the same random 64 hex digits in
//!   `PI_BENCH_CORE_KEY` to every client. This never changes the installed CLI.

#![cfg_attr(
    any(target_os = "macos", target_os = "linux"),
    feature(peer_credentials_unix_socket)
)]

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[path = "session_workload_bench/core.rs"]
mod token_core;

use std::fmt::Write as _;
use std::io::{BufRead, Write as _};
use std::path::{Path, PathBuf};
use std::time::Instant;

use pi::error::Result;
use pi::model::{AssistantMessage, ContentBlock, StopReason, TextContent, Usage, UserContent};
use pi::session::{Session, SessionMessage};
use serde::Serialize;
use serde_json::json;

#[derive(Debug, Clone, PartialEq, Eq)]
enum Mode {
    Prepare,
    Workload,
    PrepareRealistic,
    WorkloadRealistic,
    Index,
    Fleet,
}

#[derive(Debug, Clone)]
struct Args {
    mode: Mode,
    session_path: PathBuf,
    messages: usize,
    append: usize,
    target_tokens: usize,
    compactions: usize,
    extension_ops: usize,
    slash_ops: usize,
    forks: usize,
    exports: usize,
}

#[derive(Debug, Serialize)]
struct Report {
    scenario: String,
    mode: String,
    session_path: String,
    existing_entries: usize,
    appended: usize,
    open_ms: f64,
    append_ms: f64,
    save_ms: f64,
    total_ms: f64,
    file_bytes: u64,
    target_tokens: usize,
    compactions: usize,
    extension_ops: usize,
    slash_ops: usize,
    forks: usize,
    exports: usize,
}

fn parse_args() -> Result<Args> {
    parse_args_from(std::env::args().skip(1))
}

fn parse_args_from(mut args: impl Iterator<Item = String>) -> Result<Args> {
    let mut mode = Mode::Workload;
    let mut session_path = None;
    let mut messages = 5_000usize;
    let mut append = 10usize;
    let mut target_tokens = 0usize;
    let mut compactions = 0usize;
    let mut extension_ops = 0usize;
    let mut slash_ops = 0usize;
    let mut forks = 0usize;
    let mut exports = 0usize;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--mode" => {
                let value = next_arg_value(&mut args, "--mode")?;
                mode = match value.as_str() {
                    "prepare" => Mode::Prepare,
                    "workload" => Mode::Workload,
                    "prepare-realistic" => Mode::PrepareRealistic,
                    "workload-realistic" => Mode::WorkloadRealistic,
                    "index" => Mode::Index,
                    "fleet" => Mode::Fleet,
                    _ => {
                        return Err(pi::Error::session(
                            "invalid --mode; use prepare|workload|prepare-realistic|workload-realistic|index|fleet",
                        ));
                    }
                };
            }
            "--session" => {
                let value = next_arg_value(&mut args, "--session")?;
                session_path = Some(PathBuf::from(value));
            }
            "--messages" => messages = parse_usize_flag(&mut args, "--messages")?,
            "--append" => append = parse_usize_flag(&mut args, "--append")?,
            "--target-tokens" => target_tokens = parse_usize_flag(&mut args, "--target-tokens")?,
            "--compactions" => compactions = parse_usize_flag(&mut args, "--compactions")?,
            "--extension-ops" => extension_ops = parse_usize_flag(&mut args, "--extension-ops")?,
            "--slash-ops" => slash_ops = parse_usize_flag(&mut args, "--slash-ops")?,
            "--forks" => forks = parse_usize_flag(&mut args, "--forks")?,
            "--exports" => exports = parse_usize_flag(&mut args, "--exports")?,
            _ => {}
        }
    }

    let session_path = match session_path {
        Some(path) => path,
        None if mode == Mode::Fleet => {
            return Err(pi::Error::session("fleet needs --session <dir>"));
        }
        None => PathBuf::from("/tmp/pi_session_bench/rust_large_session.jsonl"),
    };
    Ok(Args {
        mode,
        session_path,
        messages,
        append,
        target_tokens,
        compactions,
        extension_ops,
        slash_ops,
        forks,
        exports,
    })
}

fn next_arg_value(args: &mut impl Iterator<Item = String>, flag: &str) -> Result<String> {
    args.next()
        .ok_or_else(|| pi::Error::session(format!("{flag} requires a value")))
}

fn parse_usize_flag(args: &mut impl Iterator<Item = String>, flag: &str) -> Result<usize> {
    let value = next_arg_value(args, flag)?;
    value
        .parse::<usize>()
        .map_err(|_| pi::Error::session(format!("invalid {flag}")))
}

fn ensure_parent_dir(path: &Path) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| pi::Error::session("session path has no parent"))?;
    std::fs::create_dir_all(parent)?;
    Ok(())
}

const fn mode_to_str(mode: &Mode) -> &'static str {
    match mode {
        Mode::Prepare => "prepare",
        Mode::Workload => "workload",
        Mode::PrepareRealistic => "prepare-realistic",
        Mode::WorkloadRealistic => "workload-realistic",
        Mode::Index => "index",
        Mode::Fleet => "fleet",
    }
}

const fn scenario_for_mode(mode: &Mode) -> &'static str {
    match mode {
        Mode::Prepare | Mode::Workload => "synthetic",
        Mode::PrepareRealistic | Mode::WorkloadRealistic => "realistic",
        Mode::Index => "index",
        Mode::Fleet => "fleet",
    }
}

fn report_to_json(report: &Report) -> Result<String> {
    serde_json::to_string(report).map_err(|err| pi::Error::Json(Box::new(err)))
}

fn per_entry_token_budget(target_tokens: usize, entries: usize) -> usize {
    if target_tokens == 0 || entries == 0 {
        return 12;
    }
    target_tokens.div_ceil(entries).max(4)
}

fn token_payload(prefix: &str, idx: usize, approx_tokens: usize) -> String {
    let mut out = String::new();
    let _ = write!(out, "{prefix} {idx}");
    for tok in 0..approx_tokens.saturating_sub(2) {
        let _ = write!(out, " tok{}_{}", idx % 127, tok % 97);
    }
    out
}

fn build_assistant_message(text: String) -> AssistantMessage {
    AssistantMessage {
        content: vec![ContentBlock::Text(TextContent::new(text))],
        api: "benchmark".to_string(),
        provider: "benchmark".to_string(),
        model: "benchmark".to_string(),
        usage: Usage::default(),
        stop_reason: StopReason::Stop,
        stop_details: None,
        error_message: None,
        timestamp: chrono::Utc::now().timestamp_millis(),
    }
}

fn append_user_messages(
    session: &mut Session,
    count: usize,
    prefix: &str,
    per_entry_tokens: usize,
) {
    for idx in 0..count {
        session.append_message(SessionMessage::User {
            content: UserContent::Text(token_payload(prefix, idx, per_entry_tokens)),
            timestamp: None,
        });
    }
}

fn append_seed_messages_mixed(session: &mut Session, count: usize, per_entry_tokens: usize) {
    for idx in 0..count {
        if idx % 2 == 0 {
            session.append_message(SessionMessage::User {
                content: UserContent::Text(token_payload("seed user", idx, per_entry_tokens)),
                timestamp: None,
            });
            continue;
        }
        let assistant =
            build_assistant_message(token_payload("seed assistant", idx, per_entry_tokens));
        session.append_message(SessionMessage::Assistant { message: assistant });
    }
}

fn user_message_entry_ids(session: &Session) -> Vec<String> {
    session
        .entries
        .iter()
        .filter_map(|entry| {
            if let pi::session::SessionEntry::Message(msg_entry) = entry
                && matches!(msg_entry.message, SessionMessage::User { .. })
            {
                return msg_entry.base.id.clone();
            }
            None
        })
        .collect()
}

fn append_tool_result(session: &mut Session, idx: usize, per_entry_tokens: usize) {
    session.append_message(SessionMessage::ToolResult {
        tool_call_id: format!("call-{idx}"),
        tool_name: "read".to_string(),
        content: vec![ContentBlock::Text(TextContent::new(token_payload(
            "tool result",
            idx,
            per_entry_tokens,
        )))],
        details: Some(json!({"ok": true, "idx": idx})),
        is_error: false,
        timestamp: Some(chrono::Utc::now().timestamp_millis()),
    });
}

fn run_realistic_ops(session: &mut Session, args: &Args) -> Result<()> {
    let per_entry_tokens =
        per_entry_token_budget(args.target_tokens, args.append.saturating_mul(2));

    for idx in 0..args.append {
        let user_text = token_payload("daily user", idx, per_entry_tokens);
        session.append_message(SessionMessage::User {
            content: UserContent::Text(user_text),
            timestamp: None,
        });

        let assistant =
            build_assistant_message(token_payload("daily assistant", idx, per_entry_tokens));
        session.append_message(SessionMessage::Assistant { message: assistant });

        if idx % 2 == 0 {
            append_tool_result(session, idx, per_entry_tokens / 2);
        }
    }

    for idx in 0..args.extension_ops {
        session.append_custom_entry(
            "benchmark.extension.op".to_string(),
            Some(json!({"idx": idx, "phase": "workload"})),
        );
    }

    let user_ids = user_message_entry_ids(session);

    for idx in 0..args.slash_ops {
        match idx % 4 {
            0 => {
                session.append_model_change(
                    "benchmark-provider".to_string(),
                    format!("benchmark-model-{}", idx % 3),
                );
            }
            1 => {
                let level = if idx % 2 == 0 { "high" } else { "medium" };
                session.append_thinking_level_change(level.to_string());
            }
            2 => {
                session.append_session_info(Some(format!("session-name-{idx}")));
            }
            _ => {
                if let Some(target_id) = user_ids.get(idx % user_ids.len().max(1)) {
                    let _ = session.add_label(target_id, Some(format!("label-{idx}")));
                }
            }
        }
    }

    if args.compactions > 0 && !user_ids.is_empty() {
        let stride = user_ids.len().div_ceil(args.compactions).max(1);
        for idx in 0..args.compactions {
            let target = user_ids[(idx.saturating_mul(stride)).min(user_ids.len() - 1)].clone();
            session.append_compaction(
                format!("realistic compaction {idx}"),
                target.clone(),
                args.target_tokens as u64,
                Some(json!({"idx": idx, "target": target})),
                Some(false),
            );
        }
    }

    if args.forks > 0 && !user_ids.is_empty() {
        for idx in 0..args.forks {
            let target = user_ids[idx % user_ids.len()].clone();
            if let Ok(plan) = session.plan_fork_from_user_message(&target) {
                session.append_branch_summary(
                    target,
                    format!("fork simulation {idx}"),
                    Some(json!({
                        "entriesCopied": plan.entries.len(),
                        "selectedChars": plan.selected_text.len()
                    })),
                    Some(false),
                );
            }
        }
    }

    if args.exports > 0 {
        let stem = args
            .session_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("session");
        for idx in 0..args.exports {
            let html = session.to_html();
            let export_path = args
                .session_path
                .with_file_name(format!("{stem}.export.{idx}.html"));
            std::fs::write(export_path, html)?;
        }
    }

    Ok(())
}

fn seed_realistic_session(session: &mut Session, args: &Args) {
    let per_entry_tokens = per_entry_token_budget(args.target_tokens, args.messages);
    append_seed_messages_mixed(session, args.messages, per_entry_tokens);

    for idx in 0..args.extension_ops {
        session.append_custom_entry(
            "benchmark.extension.seed".to_string(),
            Some(json!({"idx": idx, "phase": "prepare"})),
        );
    }

    let user_ids = user_message_entry_ids(session);
    if args.compactions > 0 && !user_ids.is_empty() {
        let stride = user_ids.len().div_ceil(args.compactions).max(1);
        for idx in 0..args.compactions {
            let keep_id = user_ids[(idx.saturating_mul(stride)).min(user_ids.len() - 1)].clone();
            session.append_compaction(
                format!("seed compaction {idx}"),
                keep_id,
                args.target_tokens as u64,
                Some(json!({"phase": "prepare", "idx": idx})),
                Some(false),
            );
        }
    }
}

fn init_persistence_trace() {
    if std::env::var("RUST_LOG").as_deref() == Ok("pi_persistence=trace") {
        tracing_subscriber::fmt()
            .with_env_filter("pi_persistence=trace")
            .with_writer(std::io::stderr)
            .with_ansi(false)
            .init();
    }
}

// Time the same filtered index query the picker uses, not terminal rendering.
fn run_index(append: usize) -> Result<()> {
    init_persistence_trace();
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let index = pi::session_index::SessionIndex::for_sessions_root(&root);
    let runtime = asupersync::runtime::RuntimeBuilder::current_thread()
        .build()
        .map_err(|err| pi::Error::session(format!("runtime init failed: {err}")))?;
    let save = |session: &mut Session| -> Result<u128> {
        append_user_messages(session, 1, "index", 12);
        let start = Instant::now();
        runtime.block_on(async { session.save().await })?;
        Ok(start.elapsed().as_micros())
    };

    let mut first = Session::create_with_dir(Some(root.clone()));
    let fresh_us = save(&mut first)?;
    let mut active = Session::create_with_dir(Some(root));
    let populated_us = save(&mut active)?;
    let mut append_us = Vec::new();
    for _ in 0..append {
        append_us.push(save(&mut active)?);
    }

    let mut list_us = Vec::new();
    for _ in 0..2 {
        let start = Instant::now();
        let rows = index.list_sessions(Some(&active.header.cwd))?;
        list_us.push(start.elapsed().as_micros());
        // Index updates are best effort. Reject a fast but stale/missing result.
        if rows.len() != 2
            || !rows
                .iter()
                .any(|row| row.id == first.header.id && row.message_count == 1)
            || !rows.iter().any(|row| {
                row.id == active.header.id && row.message_count == active.entries.len() as u64
            })
        {
            return Err(pi::Error::session("unexpected saved session index rows"));
        }
    }
    let report = json!({
        "mode": "index", "fresh_us": fresh_us, "populated_us": populated_us,
        "subsequent_save_us": append_us, "list_us": list_us,
    });
    println!("{report}");
    Ok(())
}

/// Fixed ~4 KiB mixed source/text corpus for the fleet token-count commands.
/// Includes Unicode and literal special-token strings that must be counted as
/// ordinary text, never collapsed into control tokens.
fn fleet_corpus() -> String {
    let mut corpus = String::from(
        "fn main() { let greeting = \"héllo wörld 漢字 ñ o_O 🦀\"; }\n\
         Mixed prose with literal special-token strings: <|endoftext|> and <|file_separator|> stay ordinary text.\n",
    );
    let mut idx = 0usize;
    while corpus.len() < 4096 {
        let _ = writeln!(
            corpus,
            "segment {idx}: cargo build --release; async {{}}; commenté àéîõü 中文字"
        );
        idx += 1;
    }
    corpus
}

// Fixed message boundaries shared by the real local planner, pressure shadow
// and the IPC replay. Only synthetic text can reach the experiment.
fn fleet_turn(corpus: &str, turn: usize) -> [String; 2] {
    let question = token_payload(&format!("question {turn}"), 0, 10);
    let reply = match turn % 32 {
        0 => corpus.repeat(3),
        8 | 16 | 24 => corpus.to_owned(),
        _ => format!("turn {turn}: {}", corpus.lines().next().unwrap_or_default()),
    };
    [question, reply]
}

fn fleet_history(corpus: &str, measured: bool) -> Session {
    let mut session = Session::in_memory();
    for turn in 0..128 {
        let [question, text] = fleet_turn(corpus, turn);
        session.append_message(SessionMessage::User {
            content: UserContent::Text(question),
            timestamp: None,
        });
        let mut assistant = build_assistant_message(text);
        if measured && turn == 127 {
            assistant.usage.total_tokens = 42_000;
        }
        session.append_message(SessionMessage::Assistant { message: assistant });
    }
    session
}

fn fleet_plan(history: &Session, shadow: bool) -> Result<serde_json::Value> {
    use pi::compaction::shadow::{Evidence, Shadow};
    use pi::compaction::{ResolvedCompactionSettings, prepare_compaction};

    if shadow {
        let mut pressure = Shadow::new(
            &pi::provider::Context::default(),
            "openai",
            32_000,
            4096,
            2048,
            false,
        )
        .ok_or_else(|| pi::Error::session("invalid pressure settings"))?;
        let messages = history.to_messages();
        for group in messages.chunks(2) {
            pressure.append(group, Evidence::Protected);
        }
        let record = pressure.evaluate();
        return Ok(json!({"tokens": record.projected_tokens, "messages": messages.len()}));
    }
    let settings = ResolvedCompactionSettings {
        context_window_tokens: 32_000,
        reserve_tokens: 4096,
        keep_recent_tokens: 2048,
        ..Default::default()
    };
    let plan = prepare_compaction(&history.entries, settings)
        .ok_or_else(|| pi::Error::session("expected a compaction cut"))?;
    Ok(json!({
        "tokens": plan.tokens_before,
        "summarize": plan.messages_to_summarize.len(),
        "prefix": plan.turn_prefix_messages.len(),
        "split": plan.is_split_turn,
    }))
}

/// Replay exactly the independent O200k strings counted by `fleet_history`.
/// Assistant text blocks include the planner's trailing newline. Never take
/// command-supplied input or persistent session messages here.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn fleet_scan(
    corpus: &str,
    mut core: Option<&mut token_core::Client>,
    width: usize,
) -> serde_json::Value {
    use pi::token_count::{TokenTable, active_counter};

    let mut texts = Vec::with_capacity(256);
    for turn in 0..128 {
        let [question, mut reply] = fleet_turn(corpus, turn);
        reply.push('\n');
        texts.extend([question, reply]);
    }
    let table = TokenTable::O200k;
    let mut counts = Vec::with_capacity(texts.len());
    let mut pids = std::collections::BTreeSet::new();
    let mut local = 0;
    for group in texts.chunks(width) {
        let inputs: Vec<_> = group.iter().map(String::as_str).collect();
        if let Some((batch, pid)) = core.as_mut().and_then(|c| c.batch(&inputs, table)) {
            counts.extend(batch);
            pids.insert(pid);
        } else {
            local += inputs.len();
            counts.extend(
                inputs
                    .iter()
                    .map(|text| active_counter().count(text, table)),
            );
        }
    }
    json!({"counts": counts, "cores": pids, "local": local})
}

/// Each client owns one session; the parent coordinates operations with line barriers.
fn run_fleet(root: &Path) -> Result<()> {
    init_persistence_trace();
    if !root.is_dir() {
        return Err(pi::Error::session(format!(
            "--session for fleet mode must be an existing directory: {}",
            root.display()
        )));
    }
    let mut session = Session::create_with_dir(Some(root.to_path_buf()));
    let index = pi::session_index::SessionIndex::for_sessions_root(root);
    let runtime = asupersync::runtime::RuntimeBuilder::current_thread()
        .build()
        .map_err(|err| pi::Error::session(format!("runtime init failed: {err}")))?;
    let corpus = fleet_corpus();
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    let mut core = (std::env::var("PI_BENCH_CORE").as_deref() == Ok("1"))
        .then(|| token_core::Client::new(root))
        .transpose()?;
    let mut history = None;
    let mut measured = None;
    let mut output = std::io::stdout().lock();
    let mut emit = |value: serde_json::Value| -> Result<()> {
        writeln!(output, "{value}")?;
        output.flush()?;
        Ok(())
    };
    emit(json!({"op": "ready", "id": session.header.id}))?;
    for line in std::io::stdin().lock().lines() {
        let line = line?;
        let command = line.trim();
        let start = Instant::now();
        let mut reply = match command {
            "save" => {
                append_user_messages(&mut session, 1, "fleet", 12);
                runtime.block_on(session.save())?;
                json!({"count": session.entries.len()})
            }
            "list" => {
                let mut rows = std::collections::BTreeMap::new();
                for row in index.list_sessions(None)? {
                    if rows.insert(row.id, row.message_count).is_some() {
                        return Err(pi::Error::session("duplicate session id in index"));
                    }
                }
                json!({"rows": rows})
            }
            "compact" | "shadow" => fleet_plan(
                history.get_or_insert_with(|| fleet_history(&corpus, false)),
                command == "shadow",
            )?,
            "measured" => fleet_plan(
                measured.get_or_insert_with(|| fleet_history(&corpus, true)),
                false,
            )?,
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            "batch" | "scalar" => {
                let width = if command == "batch" { 32 } else { 1 };
                fleet_scan(&corpus, core.as_mut(), width)
            }
            "o200k" | "cl100k" => {
                let table = if command == "o200k" {
                    pi::token_count::TokenTable::O200k
                } else {
                    pi::token_count::TokenTable::Cl100k
                };
                #[cfg(any(target_os = "macos", target_os = "linux"))]
                let shared = core
                    .as_mut()
                    .and_then(|client| client.batch(&[&corpus], table))
                    .and_then(|(tokens, pid)| tokens.first().map(|&count| (count, pid)));
                #[cfg(not(any(target_os = "macos", target_os = "linux")))]
                let shared: Option<(u64, u32)> = None;
                let tokens = shared.map_or_else(
                    || pi::token_count::active_counter().count(&corpus, table),
                    |(tokens, _)| tokens,
                );
                json!({"tokens": tokens, "bytes": corpus.len(), "core": shared.map(|v| v.1)})
            }
            "quit" => json!({}),
            _ => return Err(pi::Error::session("unknown fleet command")),
        };
        let fields = reply
            .as_object_mut()
            .ok_or_else(|| pi::Error::session("expected a fleet reply object"))?;
        fields.insert("us".into(), json!(start.elapsed().as_micros()));
        fields.insert("op".into(), json!(command));
        emit(reply)?;
        if command == "quit" {
            break;
        }
    }
    Ok(())
}

fn run() -> Result<()> {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    if std::env::args_os().nth(1).as_deref() == Some("--bench-token-listener".as_ref()) {
        return token_core::run().map_err(Into::into);
    }
    let args = parse_args()?;
    let prepare = match args.mode {
        Mode::Index => return run_index(args.append),
        Mode::Fleet => return run_fleet(&args.session_path),
        Mode::Prepare | Mode::PrepareRealistic => true,
        Mode::Workload | Mode::WorkloadRealistic => false,
    };
    ensure_parent_dir(&args.session_path)?;

    if prepare {
        let mut session = Session::create();
        session.path = Some(args.session_path.clone());

        let append_started = Instant::now();
        if args.mode == Mode::PrepareRealistic {
            seed_realistic_session(&mut session, &args);
        } else {
            let per_entry_tokens = per_entry_token_budget(args.target_tokens, args.messages);
            append_seed_messages_mixed(&mut session, args.messages, per_entry_tokens);
        }
        let append_ms = append_started.elapsed().as_secs_f64() * 1000.0;

        let save_started = Instant::now();
        let runtime = asupersync::runtime::RuntimeBuilder::current_thread()
            .build()
            .map_err(|err| pi::Error::session(format!("runtime init failed: {err}")))?;
        runtime.block_on(async { session.save().await })?;
        let save_ms = save_started.elapsed().as_secs_f64() * 1000.0;

        let file_bytes = std::fs::metadata(&args.session_path)?.len();
        let report = Report {
            scenario: scenario_for_mode(&args.mode).to_string(),
            mode: mode_to_str(&args.mode).to_string(),
            session_path: args.session_path.display().to_string(),
            existing_entries: session.entries.len(),
            appended: session.entries.len(),
            open_ms: 0.0,
            append_ms,
            save_ms,
            total_ms: append_ms + save_ms,
            file_bytes,
            target_tokens: args.target_tokens,
            compactions: args.compactions,
            extension_ops: args.extension_ops,
            slash_ops: args.slash_ops,
            forks: args.forks,
            exports: args.exports,
        };

        println!("{}", report_to_json(&report)?);
        return Ok(());
    }

    let runtime = asupersync::runtime::RuntimeBuilder::current_thread()
        .build()
        .map_err(|err| pi::Error::session(format!("runtime init failed: {err}")))?;

    let open_started = Instant::now();
    let mut session = runtime
        .block_on(async { Session::open(args.session_path.to_string_lossy().as_ref()).await })?;
    let open_ms = open_started.elapsed().as_secs_f64() * 1000.0;
    let existing_entries = session.entries.len();

    let append_started = Instant::now();
    if args.mode == Mode::WorkloadRealistic {
        run_realistic_ops(&mut session, &args)?;
    } else {
        let per_entry_tokens = per_entry_token_budget(args.target_tokens, args.append);
        append_user_messages(
            &mut session,
            args.append,
            "workload append",
            per_entry_tokens,
        );
    }
    let append_ms = append_started.elapsed().as_secs_f64() * 1000.0;

    let save_started = Instant::now();
    runtime.block_on(async { session.save().await })?;
    let save_ms = save_started.elapsed().as_secs_f64() * 1000.0;

    let total_ms = open_ms + append_ms + save_ms;
    let file_bytes = std::fs::metadata(&args.session_path)?.len();
    let report = Report {
        scenario: scenario_for_mode(&args.mode).to_string(),
        mode: mode_to_str(&args.mode).to_string(),
        session_path: args.session_path.display().to_string(),
        existing_entries,
        appended: session.entries.len().saturating_sub(existing_entries),
        open_ms,
        append_ms,
        save_ms,
        total_ms,
        file_bytes,
        target_tokens: args.target_tokens,
        compactions: args.compactions,
        extension_ops: args.extension_ops,
        slash_ops: args.slash_ops,
        forks: args.forks,
        exports: args.exports,
    };

    println!("{}", report_to_json(&report)?);
    Ok(())
}

fn main() {
    if let Err(err) = run() {
        eprintln!("session_workload_bench error: {err}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod fleet_tests {
    use super::*;

    #[test]
    fn fleet_requires_a_root_even_with_default_workload_path() -> Result<()> {
        let flags = ["--mode", "fleet"];
        if parse_args_from(flags.into_iter().map(String::from)).is_ok() {
            return Err(pi::Error::session("fleet accepted an implicit root"));
        }
        let args = parse_args_from(
            flags
                .into_iter()
                .chain(["--session", "private"])
                .map(String::from),
        )?;
        if args.session_path != Path::new("private") {
            return Err(pi::Error::session("fleet ignored the explicit root"));
        }
        Ok(())
    }
}
