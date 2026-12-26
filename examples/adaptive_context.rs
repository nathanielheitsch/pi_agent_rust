//! Offline qualification only. No credentials, network, real tools or input files.
//! `cargo run --locked --example adaptive_context` runs paired synthetic captures.
#![recursion_limit = "256"]

use anyhow::{Context as _, Result, bail, ensure};
use pi::agent::{Agent, AgentConfig};
use pi::compaction::shadow::{
    ContextPressureRecord, Evidence, PageOpportunity, PressureBound, Shadow,
};
use pi::model::{
    AssistantMessage, ContentBlock, Message, StopReason, TextContent, ToolCall, ToolResultMessage,
    UserContent, UserMessage,
};
use pi::provider::{Context, Provider, StreamEvent, StreamOptions};
use pi::session::Session;
use pi::tools::ToolRegistry;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::fmt::Write as _;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Instant;

#[path = "adaptive_context/recovery.rs"]
mod recovery;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Manifest {
    revision: u32,
    window: u32,
    reserve: u32,
    recent: u32,
    lines: u32,
    tool_heavy: Vec<Scenario>,
    controls: Vec<Scenario>,
}

#[derive(Deserialize)]
struct Scenario(u32, String, String, u32);

fn manifest() -> Result<Manifest> {
    let source = include_str!("../docs/fork/adaptive-context-fixtures.json");
    Ok(serde_json::from_str(source)?)
}

const fn user(text: String) -> Message {
    Message::User(UserMessage {
        content: UserContent::Text(text),
        timestamp: 1,
    })
}

fn assistant(content: ContentBlock, stop_reason: StopReason) -> AssistantMessage {
    AssistantMessage {
        content: vec![content],
        api: "fixture".into(),
        provider: "fixture".into(),
        model: "fixture".into(),
        usage: pi::model::Usage::default(),
        stop_reason,
        stop_details: None,
        error_message: None,
        timestamp: 2,
    }
}

fn group(kind: u8, seed: u32, step: u32, lines: u32) -> Result<(Vec<Message>, Evidence)> {
    let source = if matches!(kind, b'r' | b'p') {
        0
    } else {
        step + 1
    };
    let mut text = String::new();
    for line in 0..lines {
        if kind == b't' {
            writeln!(
                text,
                "Requirement {seed}.{step}.{line}: keep the old record visible and validate the correction before continuing."
            )?;
        } else {
            writeln!(
                text,
                "src/unit_{seed}_{source}/case_{line}.rs:{line}: check_item({seed}, {source})?;"
            )?;
        }
    }
    let (name, evidence) = match kind {
        b't' => return Ok((vec![user(text)], Evidence::Protected)),
        b'r' | b'a' => ("read", Evidence::FullRead(source)),
        b'p' => ("read", Evidence::Protected),
        b'g' => ("grep", Evidence::Lookup),
        b'f' => ("find", Evidence::Lookup),
        b'l' => ("ls", Evidence::Lookup),
        b'b' => ("bash", Evidence::Protected),
        b'e' | b's' => ("grep", Evidence::Protected),
        _ => bail!("unknown fixture class"),
    };
    let id = format!("private-call-{seed}-{step}");
    let path = format!("private-{seed}-{source}.rs");
    let arguments = if kind == b'p' {
        text.truncate(text.len() / 2);
        json!({"path":path, "limit":lines / 2})
    } else {
        json!({"path":path})
    };
    let call = ContentBlock::ToolCall(ToolCall {
        id: id.clone(),
        name: name.into(),
        arguments,
        thought_signature: None,
    });
    let result = Message::tool_result(ToolResultMessage {
        tool_call_id: id,
        tool_name: name.into(),
        content: vec![ContentBlock::Text(TextContent::new(text))],
        details: (kind == b's').then(|| json!({"truncated":true})),
        is_error: kind == b'e',
        timestamp: 3,
    });
    let request = Message::assistant(assistant(call, StopReason::ToolUse));
    Ok((vec![request, result], evidence))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Arm {
    Off,
    Eager,
    Deferred,
    Guarded,
}

fn append_attempt(planner: &mut Shadow, suffix: &[Message], evidence: Evidence) {
    let (prefix, latest) = suffix.split_at(suffix.len().saturating_sub(2));
    planner.append(prefix, Evidence::Protected);
    planner.append(latest, evidence);
}

#[derive(Default)]
struct Trace {
    // Only these fixed synthetic fixtures have out-of-band provenance.
    evidence: Evidence,
    consumed: usize,
    generation_base: u64,
    planner: Option<Shadow>,
    bound: Option<PressureBound>,
    opportunity: PageOpportunity,
    selections: Vec<Vec<usize>>,
    screened: Option<[u8; 32]>,
    recovered: usize,
    // Only offsets and fixture provenance; repeated offsets are retries.
    pending: Vec<(usize, Evidence)>,
    skipped: Vec<usize>,
    catch_up_us: Vec<u128>,
    requests: Vec<[u8; 32]>,
    records: Vec<ContextPressureRecord>,
    costs: Vec<u128>,
}

struct Capture {
    trace: Mutex<Trace>,
    arm: Arm,
    reader: bool,
    provider: &'static str,
    spec: Arc<Manifest>,
}

impl Capture {
    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Trace>> {
        self.trace
            .lock()
            .map_err(|_| anyhow::anyhow!("capture failed"))
    }

    fn should_count(&self, context: &Context<'_>, trace: &mut Trace) -> Result<bool> {
        if self.arm == Arm::Guarded {
            if context.messages.len() > trace.consumed {
                trace.opportunity.append(trace.evidence);
            }
            if !self.reader || !trace.opportunity.possible() {
                return Ok(false);
            }
        }
        // The first actionable group may follow a long protected prefix.
        // Include that prefix once, even if it alone would trigger pressure.
        let start = if trace.bound.is_some() {
            trace.consumed
        } else {
            trace.bound =
                PressureBound::new(context, self.spec.window, self.spec.reserve, self.reader);
            0
        };
        let bound = trace.bound.as_mut().context("invalid preflight budget")?;
        let suffix = context.messages.get(start..).context("unexpected rewind")?;
        Ok(bound.may_trigger(suffix))
    }

    fn measure(&self, context: &Context<'_>, trace: &mut Trace) -> Result<()> {
        let start = Instant::now();
        let suffix = context
            .messages
            .get(trace.consumed..)
            .context("unexpected rewind")?;
        let activating =
            matches!(self.arm, Arm::Deferred | Arm::Guarded) && trace.planner.is_none();
        let skip = activating && !self.should_count(context, trace)?;
        trace.consumed = context.messages.len();
        if skip {
            trace.pending.push((trace.consumed, trace.evidence));
            trace.skipped.push(trace.requests.len());
            if trace.costs.is_empty() {
                trace.costs.push(start.elapsed().as_micros());
            }
            return Ok(());
        }
        if trace.planner.is_none() {
            let mut planner = Shadow::new(
                context,
                self.provider,
                self.spec.window,
                self.spec.reserve,
                self.spec.recent,
                self.reader,
            )
            .context("invalid fixture budget")?;
            // Rebuild once from the borrowed, append-only projection. Replay
            // attempt boundaries, including retries, to restore exact counters.
            let mut from = 0;
            for (end, evidence) in std::mem::take(&mut trace.pending) {
                let group = context.messages.get(from..end).context("invalid segment")?;
                append_attempt(&mut planner, group, evidence);
                let prior = planner.evaluate();
                ensure!(!prior.would_reduce, "missed selection");
                if self.arm == Arm::Deferred {
                    ensure!(prior.projected_tokens < prior.threshold, "missed pressure");
                }
                from = end;
            }
            trace.planner = Some(planner);
        }
        let planner = trace.planner.as_mut().context("missing planner")?;
        append_attempt(planner, suffix, trace.evidence);
        let mut record = planner.evaluate();
        record.generation += trace.generation_base;
        record.latency_micros = start.elapsed().as_micros();
        if activating {
            trace.catch_up_us.push(record.latency_micros);
        }
        if trace.costs.is_empty() || (!activating && !suffix.is_empty()) {
            trace.costs.push(record.latency_micros);
        }
        trace.records.push(record);
        Ok(())
    }

    fn observe(&self, context: &Context<'_>) -> Result<()> {
        let mut trace = self.lock()?;
        if self.arm != Arm::Off {
            self.measure(context, &mut trace)?;
        }
        if self.arm == Arm::Guarded {
            trace.screened = Some(Sha256::digest(serde_json::to_vec(&context.messages)?).into());
        }
        let batch = trace
            .planner
            .as_ref()
            .map_or_else(Vec::new, |planner| planner.selected().to_vec());
        trace.selections.push(batch);
        // Hash the actual provider-bound context *after* observation. Neither
        // this digest nor the synthetic request is part of measurement output.
        ensure!(context.tools.iter().all(|tool| tool.name != "observation"));
        let tools: Vec<_> = context
            .tools
            .iter()
            .map(|tool| (&tool.name, &tool.description, &tool.parameters))
            .collect();
        let request = (&context.system_prompt, tools, &context.messages);
        let encoded = serde_json::to_vec(&request)?;
        trace.requests.push(Sha256::digest(encoded).into());
        drop(trace);
        Ok(())
    }
}

#[async_trait::async_trait]
impl Provider for Capture {
    fn name(&self) -> &'static str {
        self.provider
    }
    fn api(&self) -> &'static str {
        "fixture"
    }
    fn model_id(&self) -> &'static str {
        "fixture"
    }

    async fn stream(
        &self,
        context: &Context<'_>,
        _: &StreamOptions,
    ) -> pi::error::Result<
        std::pin::Pin<Box<dyn futures::Stream<Item = pi::error::Result<StreamEvent>> + Send>>,
    > {
        self.observe(context)
            .map_err(|err| pi::Error::session(err.to_string()))?;
        let message = assistant(
            ContentBlock::Text(TextContent::new("ack")),
            StopReason::Stop,
        );
        Ok(Box::pin(futures::stream::iter([Ok(StreamEvent::Done {
            reason: StopReason::Stop,
            message,
        })])))
    }
}

#[derive(Default, Serialize)]
struct Summary {
    attempts: usize,
    pressure: usize,
    landed: usize,
    schema_induced: usize,
    paged: usize,
    over_limit: usize,
    saved_tokens: u64,
    skipped: usize,
    catch_up_us: Vec<u128>,
    first_us: u128,
    append_p95_us: u128,
}

fn summarize(trace: &Trace, limit: u64, verbose: bool) -> Result<Summary> {
    let mut result = Summary {
        attempts: trace.requests.len(),
        skipped: trace.skipped.len(),
        catch_up_us: trace.catch_up_us.clone(),
        ..Summary::default()
    };
    let mut previous = 0;
    for record in &trace.records {
        if verbose {
            println!("{}", serde_json::to_string(record)?);
        }
        if record.generation == previous {
            continue;
        }
        previous = record.generation;
        if record.projected_tokens < record.threshold {
            continue;
        }
        result.pressure += 1;
        result.schema_induced += usize::from(
            record.projected_tokens.saturating_sub(record.reader_tokens) < record.threshold,
        );
        result.landed += usize::from(record.after_tokens <= record.landing_target);
        result.over_limit += usize::from(record.after_tokens > limit);
        result.paged += record.paged_count;
        result.saved_tokens += record.projected_tokens - record.after_tokens;
    }
    if let Some((&first, rest)) = trace.costs.split_first() {
        result.first_us = first;
        if !rest.is_empty() {
            let mut costs = rest.to_vec();
            costs.sort_unstable();
            let rank = (costs.len() * 95).div_ceil(100);
            result.append_p95_us = *costs.get(rank - 1).context("missing timing")?;
        }
    }
    Ok(result)
}

async fn replay(spec: &Arc<Manifest>, case: &Scenario, arm: Arm) -> Result<Trace> {
    let Scenario(seed, name, pattern, steps) = case;
    let reader = name != "restricted";
    let capture = Arc::new(Capture {
        trace: Mutex::default(),
        arm,
        reader,
        provider: "openai-codex",
        spec: Arc::clone(spec),
    });
    let tools = ToolRegistry::new(
        &["read", "grep", "find", "ls", "bash"],
        Path::new("."),
        None,
    );
    let mut agent = Agent::new(
        capture.clone(),
        tools,
        AgentConfig {
            system_prompt: Some("Preserve earlier decisions. Verify before editing.".into()),
            ..AgentConfig::default()
        },
    );
    let mut history = Session::in_memory();
    let mut audit = recovery::Audit::default();
    let mut active = capture;
    let mut kinds = pattern.bytes().cycle();
    for step in 0..*steps {
        if name == "model-switch" && step == steps / 2 {
            let mut trace = std::mem::take(&mut *active.lock()?);
            trace.planner = None;
            trace.bound = None;
            trace.opportunity = PageOpportunity::default();
            audit = recovery::Audit::default();
            trace.pending.clear();
            trace.consumed = 0;
            // One distinct generation per step, even if preflight skipped it.
            trace.generation_base = u64::from(step);
            active = Arc::new(Capture {
                trace: Mutex::new(trace),
                arm,
                reader,
                provider: "anthropic",
                spec: Arc::clone(spec),
            });
            agent.set_provider(Arc::clone(&active) as Arc<dyn Provider>);
        }
        let kind = kinds.next().context("empty fixture pattern")?;
        let (mut messages, evidence) = group(kind, *seed, step, spec.lines)?;
        if step == 0 || (name == "multi-turn" && step % 4 == 0) {
            let mut prompt = String::new();
            write!(prompt, "private-user-{seed}: inspect pass {step}")?;
            messages.insert(0, user(prompt));
        }
        history_append(&mut history, &messages);
        if arm == Arm::Guarded {
            audit.admit(&history, evidence)?;
        }
        for message in messages {
            agent.add_message(message);
        }
        active.lock()?.evidence = evidence;
        // Probe the real attempt boundary; discard the canned reply, not the
        // scripted call/result history. Repeat one identical request per case.
        for retry in 0..=usize::from(step == steps / 2) {
            let len = agent.messages().len();
            agent.run_continue_with_abort(None, |_| {}).await?;
            agent.truncate_messages(len);
            if arm == Arm::Guarded {
                let mut trace = active.lock()?;
                let recovered =
                    audit.verify(&history, &trace, active.provider, reader, retry != 0)?;
                trace.recovered += recovered;
            }
        }
    }
    ensure!(
        serde_json::to_vec(agent.messages())? == serde_json::to_vec(&history.to_messages())?,
        "session drift"
    );
    Ok(std::mem::take(&mut *active.lock()?))
}

// Keep a separate canonical transcript to catch accidental request mutations.
fn history_append(history: &mut Session, messages: &[Message]) {
    for message in messages.iter().cloned() {
        history.append_model_message(message);
    }
}

fn check_deferred(eager: &Trace, deferred: &Trace) -> Result<()> {
    ensure!(
        eager.requests == deferred.requests,
        "deferred request drift"
    );
    ensure!(eager.selections == deferred.selections, "selection drift");
    let mut exact = deferred.records.iter();
    for (index, reference) in eager.records.iter().enumerate() {
        if deferred.skipped.binary_search(&index).is_ok() {
            if deferred.screened.is_some() {
                ensure!(!reference.would_reduce);
            } else {
                ensure!(reference.projected_tokens < reference.threshold);
            }
        } else {
            let mut record = exact.next().context("missing decision")?.clone();
            record.latency_micros = reference.latency_micros;
            ensure!(&record == reference, "decision drift at attempt {index}");
        }
    }
    ensure!(exact.next().is_none());
    Ok(())
}

async fn run() -> Result<()> {
    let spec = Arc::new(manifest()?);
    ensure!(spec.revision == 1);
    let mode = std::env::args().nth(1).unwrap_or_else(|| "paired".into());
    if mode == "recovery" {
        return recovery::run(&spec).await;
    }
    // Separate process per arm, including runtime and first request. Never
    // include startup probes in the opportunity denominator.
    if let Some(probe) = mode.strip_prefix("startup-") {
        let arm = match probe {
            "off" => Arm::Off,
            "shadow" => Arm::Eager,
            "deferred" => Arm::Deferred,
            _ => bail!("unknown probe"),
        };
        let short = spec
            .controls
            .iter()
            .find(|case| case.1 == "short")
            .context("missing control")?;
        let trace = replay(&spec, short, arm).await?;
        ensure!(trace.requests.len() == 2);
        if arm == Arm::Deferred {
            ensure!(trace.skipped.len() == 2 && trace.planner.is_none());
        }
        return Ok(());
    }
    ensure!(matches!(
        mode.as_str(),
        "paired" | "records" | "off" | "shadow" | "deferred"
    ));
    let mut pressure = 0;
    let mut landed = 0;
    let mut scenarios = 0;
    for (index, case) in spec.tool_heavy.iter().chain(&spec.controls).enumerate() {
        let first = match mode.as_str() {
            "deferred" => Arm::Deferred,
            "off" => Arm::Off,
            "shadow" => Arm::Eager,
            _ if index % 2 == 0 => Arm::Eager,
            _ => Arm::Off,
        };
        let mut trace = replay(&spec, case, first).await?;
        if matches!(mode.as_str(), "paired" | "records") {
            let second = if first == Arm::Off {
                Arm::Eager
            } else {
                Arm::Off
            };
            let other = replay(&spec, case, second).await?;
            ensure!(trace.requests == other.requests, "request drift");
            if first == Arm::Off {
                trace = other;
            }
            let deferred = replay(&spec, case, Arm::Deferred).await?;
            check_deferred(&trace, &deferred)?;
        }
        let summary = summarize(
            &trace,
            u64::from(spec.window - spec.reserve),
            mode == "records",
        )?;
        if index < spec.tool_heavy.len() {
            pressure += summary.pressure;
            landed += summary.landed;
            scenarios += usize::from(summary.pressure != 0);
        }
        println!("{}", json!({"case":case.1,"summary":summary}));
    }
    let verdict = if pressure < 20 || scenarios < 5 || spec.tool_heavy.len() < 10 {
        "inconclusive"
    } else if landed * 5 >= pressure * 3 {
        "met"
    } else {
        "hold"
    };
    let totals = json!({
        "revision":spec.revision, "mode":mode, "toolHeavyPressure":pressure,
        "landed":landed, "scenarios":scenarios, "opportunityFloor":verdict
    });
    println!("{totals}");
    Ok(())
}

fn main() -> Result<()> {
    asupersync::runtime::RuntimeBuilder::current_thread()
        .build()
        .map_err(|err| anyhow::anyhow!("{err}"))?
        .block_on(Box::pin(run()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(recent: u32) -> Result<Shadow> {
        Shadow::new(&Context::default(), "fixture", 2048, 256, recent, true)
            .context("valid fixture budget")
    }

    #[test]
    fn only_complete_superseding_reads_retire_anchors_and_recent_floor_wins() -> Result<()> {
        let mut shadow = plan(8192)?;
        for (step, kind) in b"rpr".iter().enumerate() {
            let (messages, evidence) = group(*kind, 5, u32::try_from(step)?, 104)?;
            shadow.append(&messages, evidence);
            ensure!(shadow.evaluate().paged_count == 0);
        }
        shadow.append(&[user(" unchanged".repeat(9000))], Evidence::Protected);
        let result = shadow.evaluate();
        ensure!(result.paged_count == 1);
        ensure!(result.earliest_changed_message_index == Some(1));
        ensure!(result.repeat_reads == 1);
        Ok(())
    }

    #[test]
    fn uncertain_groups_stay_visible_even_with_lookup_hint() -> Result<()> {
        for kind in b"esba" {
            let mut shadow = plan(0)?;
            let (messages, _) = group(*kind, 7, 1, 104)?;
            shadow.append(&messages, Evidence::Lookup);
            ensure!(shadow.evaluate().eligible_tokens == 0);
        }
        let mut shadow = plan(0)?;
        let (messages, _) = group(b'g', 7, 1, 104)?;
        let (call, result) = messages.split_at_checked(1).context("missing call")?;
        shadow.append(call, Evidence::Lookup);
        shadow.append(result, Evidence::Lookup);
        shadow.append(&messages, Evidence::Protected);
        ensure!(shadow.evaluate().paged_count == 0);
        Ok(())
    }

    #[test]
    fn pressure_record_is_flat_closed_vocabulary_and_separates_usage() -> Result<()> {
        let mut shadow = plan(0)?;
        shadow.append(&[user("private-user".into())], Evidence::Protected);
        let (mut messages, evidence) = group(b'g', 11, 1, 104)?;
        let Some(Message::Assistant(message)) = messages.first_mut() else {
            bail!("missing assistant");
        };
        let usage = &mut Arc::make_mut(message).usage;
        usage.input = 17;
        usage.cache_read = 5;
        usage.cache_write = 3;
        shadow.append(&messages, evidence);
        let record = shadow.evaluate();
        ensure!(record.would_reduce);
        ensure!(record.reported_input_tokens == Some(17));
        ensure!(record.reported_cache_read == Some(5));
        ensure!(record.reported_cache_write == Some(3));
        let encoded = serde_json::to_string(&record)?;
        for marker in ["private-", "src/", ".rs", "check_item", "handle", "path"] {
            ensure!(!encoded.contains(marker));
        }
        let value = serde_json::to_value(&record)?;
        for field in value.as_object().context("record shape")?.values() {
            ensure!(
                field.is_number()
                    || field.is_null()
                    || field.is_boolean()
                    || matches!(
                        field.as_str(),
                        Some(
                            "pi.session.context_pressure.v1"
                                | "eligible_above_threshold"
                                | "before_first_change"
                        )
                    )
            );
        }
        Ok(())
    }

    #[test]
    fn retry_before_activation_restores_attempt_and_generation() -> Result<()> {
        let capture = Capture {
            trace: Mutex::default(),
            arm: Arm::Deferred,
            reader: true,
            provider: "openai-codex",
            spec: Arc::new(manifest()?),
        };
        let mut context = Context::default();
        context.messages.to_mut().push(user("small".into()));
        capture.observe(&context)?;
        capture.observe(&context)?;
        {
            let trace = capture.lock()?;
            ensure!(trace.planner.is_none() && trace.records.is_empty());
            ensure!(trace.skipped == [0, 1]);
        }
        let (messages, _) = group(b'g', 3, 1, 500)?;
        context.messages.to_mut().extend(messages);
        capture.observe(&context)?;
        let trace = capture.lock()?;
        let record = trace.records.first().context("missing activation")?;
        ensure!(record.generation == 2 && record.attempt == 3);
        ensure!(trace.pending.is_empty() && trace.catch_up_us.len() == 1);
        Ok(())
    }

    #[test]
    fn protected_pressure_and_retries_defer_until_supersession() -> Result<()> {
        let capture = Capture {
            trace: Mutex::default(),
            arm: Arm::Guarded,
            reader: true,
            provider: "openai-codex",
            spec: Arc::new(manifest()?),
        };
        let mut context = Context::default();
        context.messages.to_mut().push(user(" old".repeat(22000)));
        capture.observe(&context)?;
        let (read, evidence) = group(b'r', 1, 0, 104)?;
        capture.lock()?.evidence = evidence;
        context.messages.to_mut().extend(read);
        capture.observe(&context)?;
        capture.observe(&context)?;
        let (partial, evidence) = group(b'p', 1, 1, 104)?;
        capture.lock()?.evidence = evidence;
        context.messages.to_mut().extend(partial);
        capture.observe(&context)?;
        {
            let trace = capture.lock()?;
            ensure!(trace.bound.is_none() && trace.planner.is_none());
            ensure!(trace.skipped == [0, 1, 2, 3]);
        }
        let (next, evidence) = group(b'r', 1, 2, 104)?;
        capture.lock()?.evidence = evidence;
        context.messages.to_mut().extend(next);
        capture.observe(&context)?;
        let trace = capture.lock()?;
        let first = trace.records.first().context("missed activation")?;
        ensure!(first.projected_tokens > first.threshold);
        ensure!(first.attempt == 5 && first.generation == 4 && first.repeat_reads == 1);
        Ok(())
    }

    #[test]
    fn paired_provider_replay_is_byte_stable_and_retries_do_not_inflate_pressure() -> Result<()> {
        let runtime = asupersync::runtime::RuntimeBuilder::current_thread()
            .build()
            .map_err(|err| anyhow::anyhow!("{err}"))?;
        runtime.block_on(Box::pin(async {
            let spec = Arc::new(manifest()?);
            let case = spec.tool_heavy.first().context("missing long turn")?;
            let baseline = replay(&spec, case, Arm::Off).await?;
            let shadow = replay(&spec, case, Arm::Eager).await?;
            ensure!(baseline.requests == shadow.requests);
            let deferred = replay(&spec, case, Arm::Deferred).await?;
            check_deferred(&shadow, &deferred)?;
            ensure!(!deferred.skipped.is_empty() && deferred.catch_up_us.len() == 1);
            ensure!(shadow.records.len() == case.3 as usize + 1);
            let summary = summarize(&shadow, u64::from(spec.window - spec.reserve), false)?;
            ensure!(summary.landed >= 2);
            let last = shadow.records.last().context("missing record")?;
            ensure!(last.generation == u64::from(case.3));
            let switch = spec
                .controls
                .iter()
                .find(|case| case.1 == "model-switch")
                .context("missing switch")?;
            let eager = replay(&spec, switch, Arm::Eager).await?;
            let deferred = replay(&spec, switch, Arm::Deferred).await?;
            ensure!(deferred.catch_up_us.len() == 2);
            check_deferred(&eager, &deferred)?;
            Ok(())
        }))
    }
}
