//! Private, bounded archives and durable prefix overlays (session format v4).
//!
//! Native entries remain immutable. Overlays replace only a projected prefix;
//! unfolding restores the admitted projection, not tool effects or vault values.

use super::*;
use base64::Engine as _;

pub const FOLD_SESSION_VERSION: u8 = 4;
const MAX_SOURCE_BYTES: usize = 4 * 1024 * 1024;
const MAX_ENCODED_BYTES: usize = MAX_SOURCE_BYTES.div_ceil(3) * 4;
/// Prefix ceiling. `pub(crate)` so the reduction gates and their tests can
/// state the bound without widening it to the public API.
pub(crate) const MAX_MESSAGES: usize = 4096;
const MAX_DEPTH: usize = 16;
const MAX_EXPANSION_BYTES: usize = 16 * 1024 * 1024;

fn integrity() -> Error {
    Error::session("PI_FOLD_INTEGRITY: invalid context fold archive or overlay")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FoldOperation {
    Fold,
    Unfold,
}

/// Typed durable entry. Debug deliberately never prints the encoded archive.
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ContextFoldEntry {
    #[serde(flatten)]
    pub base: EntryBase,
    pub schema: u8,
    pub operation: FoldOperation,
    pub fold_id: String,
    pub first_entry_id: String,
    pub first_kept_entry_id: String,
    pub source_message_count: usize,
    pub prefix_message_count: usize,
    pub depth: usize,
    pub tokens_before: u64,
    pub tokens_after: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    archive: Option<FoldArchive>,
}

impl std::fmt::Debug for ContextFoldEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ContextFoldEntry")
            .field("fold_id", &self.fold_id)
            .field("operation", &self.operation)
            .field("prefix_message_count", &self.prefix_message_count)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct FoldArchive {
    source_bytes: usize,
    sha256: String,
    encoded: String,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ArchivePayload {
    /// Exact native fields, including entry timestamps and bash metadata.
    native_entries: Vec<MessageEntry>,
    /// Exact model-context projection, including synthetic timestamp provenance.
    messages: Vec<(Message, bool)>,
}

impl ContextFoldEntry {
    /// Public status projection: no archive bytes or digest escape here.
    pub fn status(&self) -> Value {
        json_status(self)
    }

    fn decode(&self) -> Result<Option<ArchivePayload>> {
        if self.schema != 1
            || self.fold_id.is_empty()
            || self.first_entry_id.is_empty()
            || self.first_kept_entry_id.is_empty()
            || self.depth == 0
            || self.depth > MAX_DEPTH
            || self.source_message_count == 0
            || self.source_message_count > MAX_MESSAGES
            || self.prefix_message_count == 0
            || self.prefix_message_count > MAX_MESSAGES
        {
            return Err(integrity());
        }
        match self.operation {
            FoldOperation::Unfold => {
                if self.archive.is_some() {
                    return Err(integrity());
                }
                Ok(None)
            }
            FoldOperation::Fold => {
                let archive = self.archive.as_ref().ok_or_else(integrity)?;
                if archive.source_bytes > MAX_SOURCE_BYTES
                    || archive.encoded.len() > MAX_ENCODED_BYTES
                    || archive.sha256.len() != 64
                {
                    return Err(integrity());
                }
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(&archive.encoded)
                    .map_err(|_| integrity())?;
                if bytes.len() != archive.source_bytes
                    || crate::package_manager::hex_encode(&Sha256::digest(&bytes)) != archive.sha256
                {
                    return Err(integrity());
                }
                // serde_json's recursion limit remains enabled (also for opaque
                // tool arguments). No decompression and no allocation by claims.
                let payload: ArchivePayload =
                    serde_json::from_slice(&bytes).map_err(|_| integrity())?;
                if payload.messages.len() != self.prefix_message_count
                    || payload.native_entries.len() != self.source_message_count
                    || payload
                        .native_entries
                        .first()
                        .and_then(|entry| entry.base.id.as_deref())
                        != Some(self.first_entry_id.as_str())
                {
                    return Err(integrity());
                }
                reject_media(&serde_json::to_value(&payload).map_err(|_| integrity())?, 0)?;
                Ok(Some(payload))
            }
        }
    }
}

fn json_status(entry: &ContextFoldEntry) -> Value {
    serde_json::json!({
        // Keeps ordinary compact clients parseable while carrying fold fields;
        // it describes the overlay only and never embeds archived bytes.
        "summary": if entry.operation == FoldOperation::Fold {
            format!(
                "lossless fold {}: {} messages folded, restorable via /unfold {}",
                entry.fold_id, entry.prefix_message_count, entry.fold_id
            )
        } else {
            format!(
                "lossless fold {} unfolded: {} messages restored",
                entry.fold_id, entry.prefix_message_count
            )
        },
        "firstKeptEntryId": entry.first_kept_entry_id,
        "foldId": entry.fold_id,
        "operation": entry.operation,
        "status": if entry.operation == FoldOperation::Fold { "folded" } else { "unfolded" },
        "firstEntryId": entry.first_entry_id,
        "messageCount": entry.prefix_message_count,
        "sourceBytes": entry.archive.as_ref().map_or(0, |archive| archive.source_bytes),
        "encodedBytes": entry.archive.as_ref().map_or(0, |archive| archive.encoded.len()),
        "tokensBefore": entry.tokens_before,
        "tokensAfter": entry.tokens_after,
        "depth": entry.depth,
    })
}

/// Fail closed only for the newly introduced entry kind, before the legacy
/// decoder's skip-corrupt-row handling. Other kinds retain their old behavior.
pub(crate) fn preflight(version: Option<u8>, json: &str) -> Result<()> {
    #[derive(Deserialize)]
    struct Kind<'a> {
        #[serde(borrow, rename = "type")]
        kind: &'a str,
    }
    let Ok(kind) = serde_json::from_str::<Kind<'_>>(json) else {
        return Ok(());
    };
    if kind.kind != "context_fold" {
        return Ok(());
    }
    if version != Some(FOLD_SESSION_VERSION) {
        return Err(Error::session(
            "PI_FOLD_VERSION: context_fold requires session format v4",
        ));
    }
    let entry: SessionEntry = serde_json::from_str(json).map_err(|_| integrity())?;
    let SessionEntry::ContextFold(fold) = entry else {
        return Err(integrity());
    };
    fold.decode()?;
    Ok(())
}

/// Unsupported native media blocks the *oldest* prefix, never redirects the
/// planner to a newer span. Conservatively refuse opaque media-shaped values.
fn reject_media(value: &Value, depth: usize) -> Result<()> {
    if depth > 64 {
        return Err(integrity());
    }
    match value {
        Value::Object(object) => {
            for (key, child) in object {
                if matches!(
                    key.as_str(),
                    "attachmentRef"
                        | "attachment"
                        | "attachments"
                        | "snapPayload"
                        | "snapcompact"
                        | "fullOutputPath"
                ) && !child.is_null()
                {
                    return Err(Error::validation(
                        "PI_FOLD_MEDIA: oldest prefix contains unsupported media or external payload",
                    ));
                }
                if key == "type"
                    && child.as_str().is_some_and(|kind| {
                        matches!(
                            kind,
                            "image"
                                | "image_url"
                                | "input_image"
                                | "audio"
                                | "video"
                                | "media"
                                | "attachment"
                        )
                    })
                {
                    return Err(Error::validation(
                        "PI_FOLD_MEDIA: oldest prefix contains unsupported media",
                    ));
                }
                reject_media(child, depth + 1)?;
            }
        }
        Value::Array(array) => {
            for child in array {
                reject_media(child, depth + 1)?;
            }
        }
        _ => {}
    }
    Ok(())
}

struct ActiveFold {
    entry: ContextFoldEntry,
    messages: Vec<(Message, bool)>,
}

/// One ledger for active messages and bounded LIFO expansion; archives never
/// contribute to the provider token estimate.
#[derive(Default)]
pub(super) struct FoldReplay {
    stack: Vec<ActiveFold>,
    expansion_bytes: usize,
}

impl FoldReplay {
    pub(super) fn apply(
        &mut self,
        fold: &ContextFoldEntry,
        messages: &mut Vec<(Message, bool)>,
    ) -> Result<()> {
        match fold.operation {
            FoldOperation::Fold => {
                let payload = fold.decode()?.ok_or_else(integrity)?;
                let bytes = fold.archive.as_ref().ok_or_else(integrity)?.source_bytes;
                if fold.depth != self.stack.len() + 1
                    || fold.prefix_message_count >= messages.len()
                    || self
                        .expansion_bytes
                        .checked_add(bytes)
                        .is_none_or(|total| total > MAX_EXPANSION_BYTES)
                    || !projections_equal(
                        &messages[..fold.prefix_message_count],
                        &payload.messages,
                    )?
                {
                    return Err(integrity());
                }
                self.expansion_bytes += bytes;
                messages.drain(..fold.prefix_message_count);
                messages.insert(0, (placeholder(fold), false));
                self.stack.push(ActiveFold {
                    entry: fold.clone(),
                    messages: payload.messages,
                });
            }
            FoldOperation::Unfold => {
                fold.decode()?;
                let active = self.stack.pop().ok_or_else(integrity)?;
                if active.entry.fold_id != fold.fold_id
                    || fold.depth != active.entry.depth
                    || !messages.first().is_some_and(|(message, synthetic)| {
                        comparable_projection(message, *synthetic).is_ok_and(|live| {
                            comparable_projection(&placeholder(&active.entry), false)
                                .is_ok_and(|expected| live == expected)
                        })
                    })
                {
                    return Err(integrity());
                }
                self.expansion_bytes = self.expansion_bytes.saturating_sub(
                    active
                        .entry
                        .archive
                        .as_ref()
                        .ok_or_else(integrity)?
                        .source_bytes,
                );
                messages.splice(..1, active.messages);
            }
        }
        Ok(())
    }
}

fn placeholder(fold: &ContextFoldEntry) -> Message {
    Message::User(UserMessage {
        content: UserContent::Text(format!(
            "[Context folded losslessly: {} messages. Use /unfold {} to restore the oldest prefix.]",
            fold.source_message_count, fold.fold_id,
        )),
        timestamp: 0,
    })
}

/// Decode-side projection of a model message for integrity comparison.
///
/// Integrity compares decoded CONTENT, never serialized bytes. Byte comparison
/// is canonical rather than content-exact, and two spurious mismatches are
/// provable inside this codebase:
/// * `SessionMessage::BashExecution.extra` is a `HashMap<String, Value>` and
///   `serde_json` here has no `preserve_order`, so two independently decoded
///   copies of the same JSON serialize their keys in different orders.
/// * `session_message_to_model` synthesizes `Utc::now()` whenever a durable
///   entry carries no timestamp, so one entry projects to a different value on
///   every read.
///
/// `Value` equality is order-insensitive for object keys, and a synthesized
/// timestamp normalizes to zero so it never differs between reads. Everything
/// else stays exact: durable timestamps, ids, tool payloads and ordering are
/// all still compared strictly.
fn comparable_projection(message: &Message, synthetic_timestamp: bool) -> Result<Value> {
    let mut value = serde_json::to_value(message)?;
    if synthetic_timestamp && let Some(object) = value.as_object_mut() {
        object.insert("timestamp".to_string(), Value::from(0_i64));
    }
    Ok(value)
}

/// Content-exact comparison of a live projection against an archived one.
fn projections_equal(live: &[(Message, bool)], archived: &[(Message, bool)]) -> Result<bool> {
    if live.len() != archived.len() {
        return Ok(false);
    }
    for ((live_message, live_synthetic), (archived_message, archived_synthetic)) in
        live.iter().zip(archived)
    {
        if comparable_projection(live_message, *live_synthetic)?
            != comparable_projection(archived_message, *archived_synthetic)?
        {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Content-exact comparison of archived native entries against the durable
/// entries they claim to hold. Entry timestamps are durable here, so map key
/// order is the only thing that can differ; `Value` equality absorbs exactly
/// that and nothing more.
fn native_entries_equal(durable: &[&MessageEntry], archived: &[MessageEntry]) -> Result<bool> {
    if durable.len() != archived.len() {
        return Ok(false);
    }
    for (durable, archived) in durable.iter().copied().zip(archived) {
        if serde_json::to_value(durable)? != serde_json::to_value(archived)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Model projection of one native entry, including the synthetic-timestamp
/// provenance the archive must restore exactly. Every projection walk (loader
/// validation, planner, suffix budget) must use this so counts stay identical.
fn projected_message(entry: &MessageEntry) -> Option<(Message, bool)> {
    session_message_to_model(&entry.message).map(|message| {
        (
            message,
            session_message_has_synthetic_timestamp(&entry.message),
        )
    })
}

/// Validate every branch containing a fold, not merely the selected leaf.
/// This intentionally does not change legacy admission for unrelated entries.
pub(super) fn validate_entries(version: Option<u8>, entries: &[SessionEntry]) -> Result<()> {
    let index = entries
        .iter()
        .filter_map(|entry| entry.base_id().map(|id| (id.as_str(), entry)))
        .collect::<HashMap<_, _>>();
    for entry in entries {
        let SessionEntry::ContextFold(_) = entry else {
            continue;
        };
        if version != Some(FOLD_SESSION_VERSION) {
            return Err(Error::session(
                "PI_FOLD_VERSION: context_fold requires session format v4",
            ));
        }
        let mut path = Vec::new();
        let mut cursor = Some(entry);
        let mut visited = HashSet::new();
        while let Some(current) = cursor {
            let id = current.base_id().ok_or_else(integrity)?;
            if !visited.insert(id) {
                return Err(integrity());
            }
            path.push(current);
            cursor = current
                .base()
                .parent_id
                .as_deref()
                .map(|parent| index.get(parent).copied().ok_or_else(integrity))
                .transpose()?;
        }
        path.reverse();
        let mut replay = FoldReplay::default();
        let mut messages = Vec::new();
        let mut native = Vec::new();
        // Path step of the entry each fold row retained, i.e. the lowest path
        // step still outside an archived prefix. A fold's own archived span is
        // everything on the chain strictly below that step.
        let mut archived_floor: Option<usize> = None;
        // Native message index -> path step, so a fold's native boundary maps
        // onto the path walk.
        let mut native_steps: Vec<usize> = Vec::new();
        for (step, current) in path.iter().enumerate() {
            match current {
                SessionEntry::Message(entry) => {
                    native_steps.push(step);
                    native.push(entry);
                    if let Some(projected) = projected_message(entry) {
                        messages.push(projected);
                    }
                }
                SessionEntry::ContextFold(fold) => {
                    if let Some(payload) = fold.decode()? {
                        let kept_step = native_steps
                            .get(fold.source_message_count)
                            .copied()
                            .ok_or_else(integrity)?;
                        if fold.source_message_count >= native.len()
                            || native
                                .get(fold.source_message_count)
                                .and_then(|entry| entry.base.id.as_deref())
                                != Some(fold.first_kept_entry_id.as_str())
                            || !native_entries_equal(
                                &native[..fold.source_message_count],
                                &payload.native_entries,
                            )?
                        {
                            return Err(integrity());
                        }
                        archived_floor = Some(
                            archived_floor.map_or(kept_step, |floor: usize| floor.max(kept_step)),
                        );
                    }
                    replay.apply(fold, &mut messages)?;
                }
                // A lossy transform or a checkpoint/rewind collapse threatens
                // replay only when it sits INSIDE an archived prefix, where the
                // archive cannot account for it. Appended after a fold it lies
                // outside the archive and stays legal, because `/checkpoint`,
                // `/rewind` and a branch-switch summary legitimately follow a
                // fold.
                SessionEntry::Compaction(_) | SessionEntry::BranchSummary(_) => {
                    if archived_floor.is_some_and(|floor| step < floor) {
                        return Err(integrity());
                    }
                }
                SessionEntry::Custom(custom)
                    if matches!(custom.custom_type.as_str(), "checkpoint" | "rewind") =>
                {
                    if archived_floor.is_some_and(|floor| step < floor) {
                        return Err(integrity());
                    }
                }
                _ => {}
            }
        }
    }
    Ok(())
}

impl Session {
    /// Set only by the session factory. Resuming v3 never changes its version.
    pub(crate) fn configure_fold_policy(&mut self, config: &Config, new_session: bool) {
        self.lossless_fold_policy = config
            .compaction
            .as_ref()
            .and_then(|settings| settings.policy)
            == Some(crate::compaction::ReductionPolicy::LosslessFold);
        if new_session && self.lossless_fold_policy {
            self.header.version = Some(FOLD_SESSION_VERSION);
        }
    }

    /// The reduction policy selects lossless folding, regardless of whether
    /// this session can actually honor it. Reporting and policy routing use
    /// this; every reduction gate must use [`Self::fold_capability`] instead.
    pub fn uses_lossless_folding(&self) -> bool {
        self.lossless_fold_policy
    }

    /// A session may fold only when the policy is selected AND its durable
    /// header is v4. A session written as v3 is never upgraded, so resuming
    /// one under `compaction.policy=lossless-fold` must behave exactly as it
    /// does today: ordinary compaction, never a fold error on every later
    /// turn.
    #[must_use]
    pub fn fold_capability(&self) -> bool {
        self.lossless_fold_policy && self.header.version == Some(FOLD_SESSION_VERSION)
    }

    /// Fold identity of the newest active fold on the current path, when one
    /// is present. UI surfaces use this to offer `/unfold` without exposing
    /// any archived bytes.
    #[must_use]
    pub fn newest_active_fold_id(&self) -> Option<String> {
        let mut stack: Vec<&ContextFoldEntry> = Vec::new();
        for entry in self.entries_for_current_path() {
            if let SessionEntry::ContextFold(fold) = entry {
                match fold.operation {
                    FoldOperation::Fold => stack.push(fold),
                    FoldOperation::Unfold => {
                        stack.pop();
                    }
                }
            }
        }
        stack.pop().map(|fold| fold.fold_id.clone())
    }

    /// Stage a reduction on a cloned Session; the caller owns persistence and
    /// installation. No mutation whatsoever occurs on admission failure.
    pub(crate) fn fold_oldest(
        &mut self,
        keep_recent_tokens: u32,
        privacy: &crate::compaction::CompactionPrivacy,
    ) -> Result<Value> {
        if self.header.version != Some(FOLD_SESSION_VERSION) {
            return Err(Error::session(
                "PI_FOLD_VERSION: v3 sessions cannot fold; create a new lossless-fold session",
            ));
        }
        if self.v2_partial_hydration {
            return Err(Error::session(
                "PI_FOLD_INTEGRITY: folding requires full hydration",
            ));
        }
        let path = self.entries_for_current_path();
        validate_entries(self.header.version, &self.entries)?;
        let mut replay = FoldReplay::default();
        let mut projected = Vec::new();
        let mut native: Vec<MessageEntry> = Vec::new();
        // Path steps where a lossy transform or a checkpoint/rewind collapse
        // appears. Whether one blocks the fold depends on the boundary decided
        // below: only an entry inside the candidate prefix matters, because
        // that is the span the archive has to account for exactly.
        let mut transform_steps: Vec<usize> = Vec::new();
        // Native message index -> path step, so the boundary the planner picks
        // maps onto the path walk where transforms are located.
        let mut native_steps: Vec<usize> = Vec::new();
        for (step, entry) in path.iter().enumerate() {
            match entry {
                SessionEntry::Message(message_entry) => {
                    native_steps.push(step);
                    native.push((*message_entry).clone());
                    if let Some(projected_pair) = projected_message(message_entry) {
                        projected.push(projected_pair);
                    }
                }
                SessionEntry::ContextFold(fold) => replay.apply(fold, &mut projected)?,
                SessionEntry::Compaction(_) | SessionEntry::BranchSummary(_) => {
                    transform_steps.push(step);
                }
                SessionEntry::Custom(custom)
                    if matches!(custom.custom_type.as_str(), "checkpoint" | "rewind") =>
                {
                    transform_steps.push(step);
                }
                _ => {}
            }
        }
        let hidden = replay
            .stack
            .last()
            .map_or(0, |fold| fold.entry.source_message_count);
        let mut suffix_tokens = 0_u64;
        let mut boundary = None;
        // Cut only at authored user turns, preserving tool call/result groups.
        for index in (hidden..native.len()).rev() {
            if let Some((message, _)) = projected_message(&native[index]) {
                suffix_tokens = suffix_tokens
                    .saturating_add(crate::compaction::estimate_model_context_tokens(&[message]));
            }
            if matches!(native[index].message, SessionMessage::User { .. })
                && suffix_tokens >= u64::from(keep_recent_tokens)
            {
                boundary = Some(index);
                break;
            }
        }
        let boundary = boundary.filter(|index| *index > hidden).ok_or_else(|| {
            Error::session("PI_FOLD_NO_PREFIX: no older complete turn can be folded")
        })?;
        // A lossy transform or a checkpoint/rewind collapse ANYWHERE on the
        // path makes the projection this archive would have to restore
        // ambiguous: an ordinary compaction row truncates the rebuild walk to
        // its summary, and a rewind collapses a span, so an archive built by
        // walking the whole path can never match the projection a later replay
        // produces. Creating a NEW fold over such a path therefore refuses.
        //
        // This is deliberately stricter than `validate_entries`, which only
        // rejects a marker lying INSIDE an archive already written. A
        // `/checkpoint`, `/rewind` or branch summary appended AFTER a fold
        // keeps that fold openable and unfoldable (B4); it merely cannot be
        // folded over again.
        if let Some(step) = transform_steps.first() {
            let kind = match path[*step] {
                SessionEntry::Compaction(_) => "lossy compaction",
                SessionEntry::BranchSummary(_) => "branch summary",
                _ => "checkpoint/rewind collapse",
            };
            return Err(Error::session(format!(
                "PI_FOLD_CONTEXT: path contains a {kind}; folding over it is not supported"
            )));
        }
        // Bound the cut to the largest admissible prefix instead of refusing a
        // long session outright: `MAX_MESSAGES` is a prefix ceiling, and
        // refusing whenever it is exceeded would mean the longest sessions can
        // never fold at all. Moving the boundary earlier only retains MORE
        // recent context, so the keep-recent budget still holds at any earlier
        // authored user turn.
        let deepest_prefix_boundary = MAX_MESSAGES.saturating_sub(1);
        let boundary = if boundary <= deepest_prefix_boundary {
            boundary
        } else {
            (hidden + 1..=deepest_prefix_boundary)
                .rev()
                .find(|index| matches!(native[*index].message, SessionMessage::User { .. }))
                .ok_or_else(|| {
                    Error::session(
                        "PI_FOLD_LIMIT: no authored turn boundary fits the fold prefix limit",
                    )
                })?
        };
        let original_prefix = native[..boundary].to_vec();
        let original_model_count = original_prefix
            .iter()
            .filter(|entry| projected_message(entry).is_some())
            .count();
        let hidden_model_count = native[..hidden]
            .iter()
            .filter(|entry| projected_message(entry).is_some())
            .count();
        let prefix_message_count =
            original_model_count.saturating_sub(hidden_model_count) + usize::from(hidden > 0);
        if prefix_message_count == 0
            || prefix_message_count > MAX_MESSAGES
            || prefix_message_count >= projected.len()
            || replay.stack.len() >= MAX_DEPTH
        {
            return Err(Error::session(
                "PI_FOLD_LIMIT: prefix or nesting exceeds fold limits",
            ));
        }
        let payload = ArchivePayload {
            native_entries: original_prefix,
            messages: projected[..prefix_message_count].to_vec(),
        };
        let value = serde_json::to_value(&payload)?;
        reject_media(&value, 0)?;
        privacy.admit_fold(&value)?;
        // Hashes and encoded private bodies are created only after admission.
        let bytes = serde_json::to_vec(&payload)?;
        if bytes.len() > MAX_SOURCE_BYTES
            || replay
                .expansion_bytes
                .checked_add(bytes.len())
                .is_none_or(|total| total > MAX_EXPANSION_BYTES)
        {
            return Err(Error::session(
                "PI_FOLD_LIMIT: source or expansion budget exceeded",
            ));
        }
        let id = self.next_entry_id();
        let mut fold = ContextFoldEntry {
            base: EntryBase::new(self.leaf_id.clone(), id.clone()),
            schema: 1,
            operation: FoldOperation::Fold,
            fold_id: id,
            first_entry_id: native[0].base.id.clone().ok_or_else(integrity)?,
            first_kept_entry_id: native[boundary].base.id.clone().ok_or_else(integrity)?,
            source_message_count: boundary,
            prefix_message_count,
            depth: replay.stack.len() + 1,
            tokens_before: crate::compaction::estimate_model_context_tokens(
                &projected
                    .iter()
                    .map(|(message, _)| message.clone())
                    .collect::<Vec<_>>(),
            ),
            tokens_after: 0,
            archive: Some(FoldArchive {
                source_bytes: bytes.len(),
                sha256: crate::package_manager::hex_encode(&Sha256::digest(&bytes)),
                encoded: base64::engine::general_purpose::STANDARD.encode(bytes),
            }),
        };
        replay.apply(&fold, &mut projected)?;
        fold.tokens_after = crate::compaction::estimate_model_context_tokens(
            &projected
                .into_iter()
                .map(|(message, _)| message)
                .collect::<Vec<_>>(),
        );
        if fold.tokens_after >= fold.tokens_before {
            return Err(Error::session(
                "PI_FOLD_NO_REDUCTION: prefix is smaller than its fold marker",
            ));
        }
        validate_jsonl_value_for_write(&SessionEntry::ContextFold(fold.clone()), "context fold")?;
        let status = fold.status();
        self.append_context_fold(fold);
        Ok(status)
    }

    pub(crate) fn unfold_latest(&mut self, fold_id: &str) -> Result<Value> {
        if self.header.version != Some(FOLD_SESSION_VERSION) {
            return Err(Error::session(
                "PI_FOLD_VERSION: unfolding requires session format v4",
            ));
        }
        validate_entries(self.header.version, &self.entries)?;
        let mut stack = Vec::new();
        for entry in self.entries_for_current_path() {
            if let SessionEntry::ContextFold(fold) = entry {
                match fold.operation {
                    FoldOperation::Fold => stack.push(fold.clone()),
                    FoldOperation::Unfold => {
                        stack.pop();
                    }
                }
            }
        }
        let mut fold = stack
            .pop()
            .ok_or_else(|| Error::session("PI_FOLD_NOT_FOUND: no active fold"))?;
        if !fold_id.is_empty() && fold.fold_id != fold_id {
            return Err(Error::session(
                "PI_FOLD_ORDER: only the newest active fold may unfold",
            ));
        }
        fold.operation = FoldOperation::Unfold;
        fold.archive = None;
        fold.base = EntryBase::new(self.leaf_id.clone(), self.next_entry_id());
        let status = fold.status();
        self.append_context_fold(fold);
        Ok(status)
    }

    fn append_context_fold(&mut self, fold: ContextFoldEntry) {
        let id = fold.base.id.clone().expect("generated fold entry ID");
        self.leaf_id = Some(id.clone());
        self.entries.push(SessionEntry::ContextFold(fold));
        self.entry_index.insert(id.clone(), self.entries.len() - 1);
        self.entry_ids.insert(id);
        self.clear_persisted_leaf_override_after_append();
        self.enqueue_autosave_mutation(AutosaveMutationKind::Metadata);
    }
}
