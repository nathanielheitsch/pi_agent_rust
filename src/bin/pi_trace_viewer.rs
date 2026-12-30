//! Offline viewer for `pi.ext.log.v1` JSONL trace files.
#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufRead, BufReader, Write as _};
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use clap::{Parser, ValueEnum};
use pi::extensions::{LogComponent, LogLevel, LogPayload};

#[derive(Debug, Parser)]
#[command(name = "pi_trace_viewer")]
#[command(about = "View a pi.ext.log.v1 JSONL trace file", long_about = None)]
struct Args {
    /// View a `pi.ext.log.v1` JSONL file (use "-" for stdin).
    #[arg(long, value_name = "PATH", required = true)]
    view_log: PathBuf,

    /// Trace output format (pretty summary lines or raw JSONL).
    #[arg(long, value_enum, default_value_t = TraceViewMode::Pretty)]
    view_mode: TraceViewMode,

    /// Minimum log level to display when viewing traces.
    #[arg(long, value_enum, default_value_t = TraceViewLevel::Debug)]
    view_min_level: TraceViewLevel,

    /// Filter: only show these extension IDs (repeatable).
    #[arg(long)]
    view_extension_id: Vec<String>,

    /// Filter: only show these scenario IDs (repeatable).
    #[arg(long)]
    view_scenario_id: Vec<String>,

    /// Filter: only show events with these prefixes (repeatable).
    #[arg(long)]
    view_event_prefix: Vec<String>,

    /// Suppress the summary footer when viewing traces.
    #[arg(long = "view-no-summary")]
    no_summary: bool,
}

impl Args {
    fn matches(&self, payload: &LogPayload) -> bool {
        let ids = &payload.correlation;
        self.view_min_level.allows(&payload.level)
            && (self.view_extension_id.is_empty()
                || self.view_extension_id.contains(&ids.extension_id))
            && (self.view_scenario_id.is_empty()
                || self.view_scenario_id.contains(&ids.scenario_id))
            && (self.view_event_prefix.is_empty()
                || self
                    .view_event_prefix
                    .iter()
                    .any(|prefix| payload.event.starts_with(prefix)))
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum TraceViewMode {
    Pretty,
    Jsonl,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum TraceViewLevel {
    Debug,
    Info,
    Warn,
    Error,
}

impl TraceViewLevel {
    const fn allows(self, level: &LogLevel) -> bool {
        level_rank(level) >= self.min_rank()
    }

    const fn min_rank(self) -> u8 {
        match self {
            Self::Debug => 0,
            Self::Info => 1,
            Self::Warn => 2,
            Self::Error => 3,
        }
    }
}

const fn level_rank(level: &LogLevel) -> u8 {
    match level {
        LogLevel::Debug => 0,
        LogLevel::Info => 1,
        LogLevel::Warn => 2,
        LogLevel::Error => 3,
    }
}

const fn level_label(level: &LogLevel) -> &'static str {
    match level {
        LogLevel::Debug => "debug",
        LogLevel::Info => "info",
        LogLevel::Warn => "warn",
        LogLevel::Error => "error",
    }
}

fn run_trace_viewer(args: &Args, input: &Path) -> Result<()> {
    let mut reader: Box<dyn BufRead> = if input.as_os_str() == "-" {
        Box::new(BufReader::new(std::io::stdin()))
    } else {
        let file =
            File::open(input).with_context(|| format!("open trace log {}", input.display()))?;
        Box::new(BufReader::new(file))
    };

    let stdout = std::io::stdout();
    let mut out = stdout.lock();

    let summarize = matches!(args.view_mode, TraceViewMode::Pretty) && !args.no_summary;
    let mut total: usize = 0;
    let mut kept: usize = 0;
    let mut levels: BTreeMap<&str, usize> = BTreeMap::new();
    let mut events: BTreeMap<String, usize> = BTreeMap::new();
    let mut extensions: BTreeMap<String, usize> = BTreeMap::new();
    let mut scenarios: BTreeMap<String, usize> = BTreeMap::new();

    let mut line = String::new();
    let mut line_idx: usize = 0;
    loop {
        line.clear();
        let n = reader
            .read_line(&mut line)
            .with_context(|| format!("read trace log line {}", line_idx + 1))?;
        if n == 0 {
            break;
        }
        line_idx += 1;

        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        total += 1;

        let payload: LogPayload = serde_json::from_str(trimmed)
            .with_context(|| format!("parse trace log JSON on line {line_idx}"))?;

        if !args.matches(&payload) {
            continue;
        }

        match args.view_mode {
            TraceViewMode::Jsonl => {
                writeln!(out, "{trimmed}")?;
            }
            TraceViewMode::Pretty => {
                writeln!(out, "{}", format_trace_line(&payload))?;
            }
        }
        if summarize {
            kept += 1;
            *levels.entry(level_label(&payload.level)).or_default() += 1;
            *events.entry(payload.event).or_default() += 1;
            *extensions
                .entry(payload.correlation.extension_id)
                .or_default() += 1;
            *scenarios
                .entry(payload.correlation.scenario_id)
                .or_default() += 1;
        }
    }

    if summarize {
        writeln!(out)?;
        writeln!(out, "--- trace summary ---")?;
        writeln!(out, "lines: {kept} (of {total})")?;
        write_counts(&mut out, "levels", &levels)?;
        write_counts(&mut out, "extensions", &extensions)?;
        write_counts(&mut out, "scenarios", &scenarios)?;
        write_counts(&mut out, "events", &events)?;
    }

    Ok(())
}

fn write_counts(
    out: &mut impl std::io::Write,
    label: &str,
    counts: &BTreeMap<impl std::fmt::Display, usize>,
) -> std::io::Result<()> {
    if counts.is_empty() {
        return Ok(());
    }
    write!(out, "{label}: ")?;
    for (idx, (key, value)) in counts.iter().enumerate() {
        if idx > 0 {
            write!(out, ", ")?;
        }
        write!(out, "{key}={value}")?;
    }
    writeln!(out)
}

fn format_trace_line(payload: &LogPayload) -> String {
    let mut out = String::new();

    out.push_str(&payload.ts);
    out.push(' ');
    out.push_str(level_label(&payload.level));
    out.push(' ');
    out.push_str(&payload.event);
    if !payload.message.trim().is_empty() {
        out.push(' ');
        out.push_str(&payload.message);
    }

    out.push_str(" ext=");
    out.push_str(&payload.correlation.extension_id);
    out.push_str(" scn=");
    out.push_str(&payload.correlation.scenario_id);

    append_correlation_id(&mut out, "sess", payload.correlation.session_id.as_deref());
    append_correlation_id(&mut out, "run", payload.correlation.run_id.as_deref());
    append_correlation_id(&mut out, "art", payload.correlation.artifact_id.as_deref());
    append_correlation_id(
        &mut out,
        "tool",
        payload.correlation.tool_call_id.as_deref(),
    );
    append_correlation_id(
        &mut out,
        "cmd",
        payload.correlation.slash_command_id.as_deref(),
    );
    append_correlation_id(&mut out, "evt", payload.correlation.event_id.as_deref());
    append_correlation_id(
        &mut out,
        "host",
        payload.correlation.host_call_id.as_deref(),
    );
    append_correlation_id(&mut out, "rpc", payload.correlation.rpc_id.as_deref());
    append_correlation_id(&mut out, "trace", payload.correlation.trace_id.as_deref());
    append_correlation_id(&mut out, "span", payload.correlation.span_id.as_deref());

    if let Some(source) = &payload.source {
        out.push_str(" src=");
        out.push_str(match source.component {
            LogComponent::Capture => "capture",
            LogComponent::Harness => "harness",
            LogComponent::Runtime => "runtime",
            LogComponent::Extension => "extension",
        });
        if let Some(pid) = source.pid {
            out.push_str(" pid=");
            out.push_str(&pid.to_string());
        }
        if let Some(host) = source.host.as_deref()
            && !host.trim().is_empty()
        {
            out.push_str(" host=");
            out.push_str(host);
        }
    }

    if let Some(data) = &payload.data
        && let Ok(text) = serde_json::to_string(data)
    {
        let truncated = truncate_chars(&text, 200);
        out.push_str(" data=");
        out.push_str(&truncated);
    }

    out
}

fn append_correlation_id(out: &mut String, label: &str, value: Option<&str>) {
    let Some(value) = value else {
        return;
    };
    let value = value.trim();
    if value.is_empty() {
        return;
    }
    out.push(' ');
    out.push_str(label);
    out.push('=');
    out.push_str(value);
}

fn truncate_chars(input: &str, max_len: usize) -> String {
    if input.chars().count() <= max_len {
        return input.to_string();
    }
    let mut out = String::new();
    for ch in input.chars().take(max_len) {
        out.push(ch);
    }
    out.push('…');
    out
}

fn main() -> Result<()> {
    let args = Args::parse();
    run_trace_viewer(&args, &args.view_log)
}
