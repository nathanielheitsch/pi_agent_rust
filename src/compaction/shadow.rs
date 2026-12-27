//! Offline pressure accounting for append-only replay.
//!
//! No request construction, archive access, model calls or content-bearing
//! telemetry. One instance per replay segment;
//! replace it on any non-append change (including model, schema or branch).

use super::EstimateAccumulator;
use crate::model::{ContentBlock, Message, StopReason, UserContent};
use crate::provider::Context;
use crate::token_count::count_tokens;
use serde::Serialize;
use std::collections::{BTreeMap, HashMap};
use std::time::Instant;

// Price the hypothetical tool, not just its name. Never mount it.
const READER: &str = r#"{"name":"observation","description":"Inspect, search and retrieve bounded historical tool evidence. Never re-runs a command or grants filesystem access.","parameters":{"type":"object","additionalProperties":false,"required":["op"],"properties":{"op":{"enum":["status","search","peek","pin","unpin"]},"handle":{"type":"string"},"query":{"type":"string"},"kind":{"enum":["read","grep","find","ls"]},"limit":{"type":"integer","minimum":1},"offset":{"type":"integer","minimum":0}}}}"#;

/// Fixture provenance, supplied separately from untrusted model messages.
/// Never infer native origin, complete coverage or pin state from a tool name.
#[derive(Clone, Copy, Debug, Default)]
pub enum Evidence {
    #[default]
    Protected,
    /// One completed, native, unmodified, unpinned lookup, no truncation.
    Lookup,
    /// Full native read with edit anchors; only a subsequent complete read of
    /// the same fixture source may retire the anchor protection.
    FullRead(u32),
}

/// Cheap negative test for paging only, never a pressure or overflow check.
///
/// Feed trusted provenance once per appended group (not per retry). Reset on
/// any segment change. A positive answer still requires full eligibility checks.
#[derive(Default)]
pub struct PageOpportunity {
    reads: std::collections::HashSet<u32>,
    possible: bool,
}

impl PageOpportunity {
    pub fn append(&mut self, evidence: Evidence) {
        if !self.possible {
            self.possible = match evidence {
                Evidence::Protected => false,
                Evidence::Lookup => true,
                Evidence::FullRead(source) => !self.reads.insert(source),
            };
        }
    }

    #[must_use]
    pub const fn possible(&self) -> bool {
        self.possible
    }
}

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    BelowThreshold,
    ReaderUnavailable,
    NoEligibleBody,
    EligibleAboveThreshold,
}

/// Serialized by the offline harness. All strings are closed vocabulary.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ContextPressureRecord {
    schema: &'static str,
    pub generation: u64,
    pub turn: u64,
    pub attempt: u64,
    pub projected_tokens: u64,
    pub reported_input_tokens: Option<u64>,
    pub reported_cache_read: Option<u64>,
    pub reported_cache_write: Option<u64>,
    pub eligible_tokens: u64,
    pub protected_tokens: u64,
    pub threshold: u64,
    pub landing_target: u64,
    pub after_tokens: u64,
    pub would_reduce: bool,
    pub reduction_reason: Reason,
    pub batch_count: u8,
    pub paged_count: usize,
    pub earliest_changed_message_index: Option<usize>,
    estimated_prefix_reuse: &'static str,
    pub reader_tokens: u64,
    pub retrieval_calls: u64,
    pub repeat_reads: u64,
    pub latency_micros: u128,
}

#[derive(Clone, Copy)]
struct Candidate {
    ordinal: usize,
    end: u64,
    body: u64,
    saving: u64,
}

/// Only counts, ordinals and synthetic source numbers survive an append.
///
/// The floor uses the unmasked timeline: selections always leave the most
/// recent `recent` tokens intact, even when old reads become superseded.
pub struct Shadow {
    provider: &'static str,
    threshold: u64,
    target: u64,
    recent: u64,
    reader: u64,
    fixed: u64,
    total: u64,
    saved: u64,
    messages: usize,
    generation: u64,
    attempt: u64,
    turn: u64,
    reported: Option<(u64, u64, u64)>,
    pending: BTreeMap<usize, (Candidate, bool)>,
    anchors: HashMap<u32, Candidate>,
    // Superseded full reads first, then oldest. At most one eligible result
    // per assistant step: parallel/ambiguous groups are entirely protected.
    ready: BTreeMap<(bool, usize), Candidate>,
    eligible: u64,
    repeat_reads: u64,
    selected: Vec<usize>,
    last: Option<ContextPressureRecord>,
}

fn limits(window: u32, reserve: u32) -> Option<(u64, u64)> {
    let threshold = u64::from(window.checked_sub(reserve)?) * 85 / 100;
    let target = threshold * 80 / 100;
    (target != 0).then_some((threshold, target))
}

fn fixed_cost(
    context: &Context<'_>,
    reader_available: bool,
    count: impl Fn(&str) -> u64,
) -> Option<(u64, u64)> {
    let reader = if reader_available { count(READER) } else { 0 };
    let mut fixed = count(context.system_prompt.as_deref().unwrap_or_default());
    let mut encoded = Vec::new();
    for tool in context.tools.iter() {
        let schema = serde_json::json!({
            "name": tool.name, "description": tool.description, "parameters": tool.parameters
        });
        encoded.clear();
        serde_json::to_writer(&mut encoded, &schema).ok()?;
        fixed = fixed.saturating_add(count(std::str::from_utf8(&encoded).ok()?));
    }
    Some((reader, fixed.saturating_add(reader)))
}

fn message_cost(message: &Message, provider: Option<&str>) -> u64 {
    let mut acc = EstimateAccumulator::new();
    let blocks: &[ContentBlock] = match message {
        Message::User(user) => match &user.content {
            UserContent::Text(text) => {
                acc.text.push_str(text);
                &[]
            }
            UserContent::Blocks(blocks) => blocks.as_slice(),
        },
        Message::Assistant(assistant) => assistant.content.as_slice(),
        Message::ToolResult(result) => {
            acc.text.push_str(&result.tool_call_id);
            acc.text.push_str(&result.tool_name);
            result.content.as_slice()
        }
        Message::Custom(custom) => {
            acc.text.push_str(&custom.content);
            &[]
        }
    };
    for block in blocks {
        acc.add_block(block);
    }
    // Both paths charge identical framing, separators and flat media costs.
    let tokens = if let Some(provider) = provider {
        acc.assistant_provider = Some(provider);
        acc.exact_tokens()
    } else {
        acc.upper_bound_tokens()
    };
    tokens.saturating_add(4)
}

/// Preflight only, for one append-only segment with stable prompt and tools.
///
/// As with `EstimateAccumulator::upper_bound_tokens`, each ordinary token
/// covers at least one byte. This bounds the planner, not provider wire usage.
pub struct PressureBound {
    tokens: u64,
    threshold: u64,
}

impl PressureBound {
    #[must_use]
    pub fn new(
        context: &Context<'_>,
        window: u32,
        reserve: u32,
        reader_available: bool,
    ) -> Option<Self> {
        let (threshold, _) = limits(window, reserve)?;
        let (_, tokens) = fixed_cost(context, reader_available, |text| text.len() as u64)?;
        Some(Self { tokens, threshold })
    }

    /// Pass only new messages. On true, switch to the exact planner with
    /// the full visible history. Never use the bound as a pressure record.
    #[must_use]
    pub fn may_trigger(&mut self, suffix: &[Message]) -> bool {
        for message in suffix {
            self.tokens = self.tokens.saturating_add(message_cost(message, None));
            if self.tokens >= self.threshold {
                break;
            }
        }
        self.tokens >= self.threshold
    }
}

impl Shadow {
    /// `reserve` includes output and reasoning headroom once. `context` supplies
    /// the stable prompt/schema only. Pass the initial history to `append`.
    #[must_use]
    pub fn new(
        context: &Context<'_>,
        provider: &'static str,
        window: u32,
        reserve: u32,
        recent: u32,
        reader_available: bool,
    ) -> Option<Self> {
        let (threshold, target) = limits(window, reserve)?;
        if provider.is_empty() {
            return None;
        }
        let (reader, fixed) = fixed_cost(context, reader_available, |s| count_tokens(s, provider))?;
        Some(Self {
            provider,
            threshold,
            target,
            recent: u64::from(recent),
            reader,
            fixed,
            total: 0,
            saved: 0,
            messages: 0,
            generation: 0,
            attempt: 0,
            turn: 0,
            reported: None,
            pending: BTreeMap::new(),
            anchors: HashMap::new(),
            ready: BTreeMap::new(),
            eligible: 0,
            repeat_reads: 0,
            selected: Vec::new(),
            last: None,
        })
    }

    fn charge(&mut self, message: &Message) {
        match message {
            Message::User(_) => {
                self.turn += 1;
                self.attempt = 0;
            }
            Message::Assistant(assistant) => {
                let usage = &assistant.usage;
                if usage.total_tokens != 0
                    || usage.input != 0
                    || usage.cache_read != 0
                    || usage.cache_write != 0
                {
                    self.reported = Some((usage.input, usage.cache_read, usage.cache_write));
                }
            }
            Message::ToolResult(_) | Message::Custom(_) => {}
        }
        self.total = self
            .total
            .saturating_add(message_cost(message, Some(self.provider)));
        self.messages += 1;
    }

    /// Result ordinals selected by the last evaluation, stable on retry.
    /// For offline verification only; ordinals are not retrieval credentials.
    #[must_use]
    pub fn selected(&self) -> &[usize] {
        &self.selected
    }

    fn candidate(&self, group: &[Message], evidence: Evidence) -> Option<Candidate> {
        let [Message::Assistant(assistant), Message::ToolResult(result)] = group else {
            return None;
        };
        let [ContentBlock::ToolCall(call)] = assistant.content.as_slice() else {
            return None;
        };
        let [ContentBlock::Text(text)] = result.content.as_slice() else {
            return None;
        };
        if self.reader == 0
            || assistant.stop_reason != StopReason::ToolUse
            || call.id.is_empty()
            || call.id != result.tool_call_id
            || call.name != result.tool_name
            || result.is_error
            || result.details.is_some()
            || text.text_signature.is_some()
            || !matches!(
                (evidence, call.name.as_str()),
                (Evidence::Lookup, "grep" | "find" | "ls") | (Evidence::FullRead(_), "read")
            )
        {
            return None;
        }
        let body = count_tokens(&text.text, self.provider);
        if body < 512 {
            return None;
        }
        let ordinal = self.messages - 1;
        let descriptor = format!(
            "Historical {} result ({} bytes). Use observation peek handle=obs_{ordinal:032x} to retrieve; not current state.",
            call.name,
            text.text.len()
        );
        let saving = body.checked_sub(count_tokens(&descriptor, self.provider))?;
        (saving > 0).then_some(Candidate {
            ordinal,
            end: self.total,
            body,
            saving,
        })
    }

    fn admit(&mut self, candidate: Candidate, ordinary: bool) {
        self.eligible = self.eligible.saturating_add(candidate.body);
        self.ready.insert((ordinary, candidate.ordinal), candidate);
    }

    /// Append exactly one fixture group. No decision until `evaluate`, so a
    /// request may include multiple new groups. Split groups stay protected.
    pub fn append(&mut self, group: &[Message], evidence: Evidence) {
        if group.is_empty() {
            return;
        }
        self.last = None;
        for message in group {
            self.charge(message);
        }
        if let Some(candidate) = self.candidate(group, evidence) {
            if let Evidence::FullRead(source) = evidence {
                if let Some(previous) = self.anchors.insert(source, candidate) {
                    self.repeat_reads += 1;
                    self.pending.insert(previous.ordinal, (previous, false));
                }
            } else {
                self.pending.insert(candidate.ordinal, (candidate, true));
            }
        }
        while let Some((_, &(first, ordinary))) = self.pending.first_key_value() {
            if self.total.saturating_sub(first.end) < self.recent {
                break;
            }
            self.pending.pop_first();
            self.admit(first, ordinary);
        }
    }

    /// Identical retries get the same decision and generation, not another
    /// opportunity. No object here can write to the original transcript.
    pub fn evaluate(&mut self) -> ContextPressureRecord {
        let start = Instant::now();
        self.attempt += 1;
        if let Some(last) = &self.last {
            let mut retry = last.clone();
            retry.attempt = self.attempt;
            retry.latency_micros = start.elapsed().as_micros();
            return retry;
        }
        self.generation += 1;
        let projected = self
            .total
            .saturating_sub(self.saved)
            .saturating_add(self.fixed);
        let eligible = self.eligible;
        let mut after = projected;
        self.selected.clear();
        if projected >= self.threshold {
            while after > self.target {
                let Some((_, next)) = self.ready.pop_first() else {
                    break;
                };
                self.eligible = self.eligible.saturating_sub(next.body);
                self.saved = self.saved.saturating_add(next.saving);
                after = after.saturating_sub(next.saving);
                self.selected.push(next.ordinal);
            }
        }
        let count = self.selected.len();
        let earliest = self.selected.iter().copied().min();
        let reason = if projected < self.threshold {
            Reason::BelowThreshold
        } else if self.reader == 0 {
            Reason::ReaderUnavailable
        } else if count == 0 {
            Reason::NoEligibleBody
        } else {
            Reason::EligibleAboveThreshold
        };
        let record = ContextPressureRecord {
            schema: "pi.session.context_pressure.v1",
            generation: self.generation,
            turn: self.turn,
            attempt: self.attempt,
            projected_tokens: projected,
            reported_input_tokens: self.reported.map(|u| u.0),
            reported_cache_read: self.reported.map(|u| u.1),
            reported_cache_write: self.reported.map(|u| u.2),
            eligible_tokens: eligible,
            protected_tokens: projected.saturating_sub(eligible),
            threshold: self.threshold,
            landing_target: self.target,
            after_tokens: after,
            would_reduce: count != 0,
            reduction_reason: reason,
            batch_count: u8::from(count != 0),
            paged_count: count,
            earliest_changed_message_index: earliest,
            estimated_prefix_reuse: if count == 0 {
                "unchanged"
            } else {
                "before_first_change"
            },
            reader_tokens: self.reader,
            retrieval_calls: 0,
            repeat_reads: self.repeat_reads,
            latency_micros: start.elapsed().as_micros(),
        };
        self.last = Some(record.clone());
        record
    }
}

/// Test-only provider snapshots. Replay at the captured instant, so neither
/// timestamps nor generated fold IDs have to be normalized away. Never use
/// this content-bearing trace as a pressure record or write it to a log.
#[cfg(test)]
pub(crate) mod replay {
    use super::{Context, Evidence, Message, Shadow};
    use anyhow::{Context as _, Result, ensure};

    #[derive(Default)]
    pub struct Trace(std::sync::Mutex<Vec<Context<'static>>>);

    impl Trace {
        pub fn capture(&self, context: &Context<'_>) -> crate::error::Result<()> {
            let snapshot = Context::owned(
                context.system_prompt.as_deref().map(str::to_owned),
                context.messages.to_vec(),
                context.tools.to_vec(),
            );
            self.0
                .lock()
                .map_err(|_| crate::Error::session("fixture trace poisoned"))?
                .push(snapshot);
            Ok(())
        }

        pub fn take(&self) -> Result<Vec<Context<'static>>> {
            let mut attempts = self
                .0
                .lock()
                .map_err(|_| anyhow::anyhow!("trace poisoned"))?;
            Ok(std::mem::take(&mut *attempts))
        }
    }

    fn encode(context: &Context<'_>) -> serde_json::Result<Vec<u8>> {
        let tools: Vec<_> = context
            .tools
            .iter()
            .map(|tool| (&tool.name, &tool.description, &tool.parameters))
            .collect();
        serde_json::to_vec(&(&context.system_prompt, tools, &context.messages))
    }

    /// The off arm is the actual request. Replay its framing against an
    /// independently reopened projection, not the agent's in-memory history.
    /// Each snapshot is a fresh segment; no live provenance is inferred.
    pub fn verify(off: &Context<'_>, saved: &[Message]) -> Result<()> {
        ensure!(off.tools.iter().all(|tool| tool.name != "observation"));
        let replay = Context {
            system_prompt: off.system_prompt.as_deref().map(std::borrow::Cow::Borrowed),
            messages: std::borrow::Cow::Borrowed(saved),
            tools: std::borrow::Cow::Borrowed(&off.tools),
        };
        let mut shadow = Shadow::new(&replay, "openai-codex", 24_576, 4096, 4096, true)
            .context("fixture budget")?;
        shadow.append(&replay.messages, Evidence::Protected);
        let decision = shadow.evaluate();
        ensure!(!decision.would_reduce && shadow.selected().is_empty());
        ensure!(encode(off)? == encode(&replay)?, "provider replay drift");
        Ok(())
    }

    /// A summary request isn't itself a transcript row. Recreate the default
    /// single-cut prompt from the two old rows, retaining only its request clock.
    pub fn verify_summary(
        off: &Context<'_>,
        prefix: &[crate::session::SessionMessage],
    ) -> Result<()> {
        use crate::compaction::{SummaryPrompts, summary_prompt_text};
        use crate::model::{ContentBlock, TextContent, UserContent, UserMessage};

        let [Message::User(input)] = off.messages.as_ref() else {
            anyhow::bail!("expected one summary instruction");
        };
        let prompts = SummaryPrompts::default();
        ensure!(off.system_prompt.as_deref() == Some(prompts.system.as_str()));
        ensure!(off.tools.is_empty());
        let prompt = summary_prompt_text(prefix, None, None, &prompts);
        let expected = Message::User(UserMessage {
            content: UserContent::Blocks(vec![ContentBlock::Text(TextContent::new(prompt))]),
            timestamp: input.timestamp,
        });
        verify(off, &[expected])
    }

    /// After an explicit UI reduction, submit a real SDK turn. The reopened
    /// transcript minus its terminal reply must be exactly the provider input.
    #[cfg(feature = "tui")]
    pub async fn manual_prompt(
        handle: &mut crate::sdk::AgentSessionHandle,
        folded: bool,
        trace: &Trace,
    ) -> Result<()> {
        ensure!(trace.take()?.is_empty(), "reduction called the provider");
        let path = handle
            .with_session(|session| session.path.clone())
            .await?
            .context("manual reduction did not persist")?;
        let path = path.to_str().context("fixture path")?;
        let before = crate::session::Session::open(path).await?;
        ensure!(before.has_active_fold() == folded);
        let prior = before.try_to_messages_for_current_path()?;
        let reply = handle
            .prompt("follow up after manual reduction", |_| {})
            .await?;
        let after = crate::session::Session::open(path).await?;
        ensure!(after.has_active_fold() == folded);
        let mut saved = after.try_to_messages_for_current_path()?;
        let Some(Message::Assistant(last)) = saved.pop() else {
            anyhow::bail!("missing saved reply");
        };
        ensure!(serde_json::to_vec(&last)? == serde_json::to_vec(&reply)?);
        let Some((Message::User(_), prefix)) = saved.split_last() else {
            anyhow::bail!("missing follow-up");
        };
        ensure!(serde_json::to_vec(prefix)? == serde_json::to_vec(&prior)?);
        let attempts = trace.take()?;
        let [request] = attempts.as_slice() else {
            anyhow::bail!("expected a single follow-up");
        };
        verify(request, &saved)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::{Context as _, ensure};

    #[test]
    fn invalid_limits_and_extreme_windows() -> anyhow::Result<()> {
        let build = |window, reserve| {
            Shadow::new(&Context::default(), "fixture", window, reserve, 0, false)
        };
        ensure!(build(0, 0).is_none());
        ensure!(build(1, 0).is_none());
        ensure!(build(100, 101).is_none());
        let mut large = build(u32::MAX, 0).context("valid large window")?;
        large.total = u64::MAX;
        large.fixed = 200;
        let record = large.evaluate();
        ensure!(record.threshold == u64::from(u32::MAX) * 85 / 100);
        ensure!(record.after_tokens == u64::MAX);
        ensure!(record.reduction_reason == Reason::ReaderUnavailable);
        ensure!(!record.would_reduce);
        Ok(())
    }

    #[test]
    fn bound_includes_reader_prompt_and_triggers_at_equality() -> anyhow::Result<()> {
        let context = Context {
            system_prompt: Some("λ".into()),
            ..Context::default()
        };
        let mut bound = PressureBound::new(&context, 1000, 0, true).context("budget")?;
        ensure!(bound.tokens == (READER.len() + "λ".len()) as u64);
        ensure!(!bound.may_trigger(&[]));
        let padding = usize::try_from(bound.threshold - bound.tokens - 4)?;
        let message = Message::User(crate::model::UserMessage {
            content: UserContent::Text("x".repeat(padding)),
            timestamp: 0,
        });
        ensure!(bound.may_trigger(&[message]));
        ensure!(bound.tokens == bound.threshold);
        Ok(())
    }

    #[test]
    fn equality_starts_and_stops_one_batch_then_carries_masks() -> anyhow::Result<()> {
        let mut plan = Shadow::new(&Context::default(), "fixture", 10_000, 0, 0, true)
            .context("valid fixture budget")?;
        plan.total = plan.threshold - plan.fixed - 1;
        for ordinal in [1, 3] {
            plan.admit(
                Candidate {
                    ordinal,
                    end: 2000,
                    body: 1800,
                    saving: 1700,
                },
                true,
            );
        }
        ensure!(!plan.evaluate().would_reduce);
        plan.total += 1;
        plan.last = None;
        let record = plan.evaluate();
        ensure!(record.after_tokens == record.landing_target);
        ensure!(record.paged_count == 1);
        ensure!(record.earliest_changed_message_index == Some(1));
        let retry = plan.evaluate();
        ensure!(retry.generation == record.generation);
        ensure!(retry.attempt == record.attempt + 1);
        ensure!(retry.after_tokens == record.after_tokens);
        plan.total += 1;
        plan.last = None;
        let next = plan.evaluate();
        ensure!(next.projected_tokens == record.after_tokens + 1);
        ensure!(next.eligible_tokens == 1800);
        ensure!(!next.would_reduce);
        Ok(())
    }
}
