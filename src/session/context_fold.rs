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
// Aggregate ceilings per validation invocation, not per branch or active stack.
// Large valid graphs may refuse explicitly rather than consume unbounded work.
const MAX_VALIDATION_WORK: usize = 1_000_000;
const MAX_VALIDATION_ARCHIVE_BYTES: usize = 512 * 1024 * 1024;

fn integrity() -> Error {
    Error::session("PI_FOLD_INTEGRITY: invalid context fold archive or overlay")
}

#[cfg(test)]
thread_local! {
    pub(crate) static ARCHIVE_DECODES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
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
    archive: Option<Arc<FoldArchive>>,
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

// One decoded projection per session, never the native entries or a copy of
// the encoded archive. The source and message ceilings in decode still apply.
// A Weak pins the exact immutable allocation without extending its lifetime;
// even Arc::make_mut must detach before an archive can be changed.
#[derive(Default)]
pub(super) struct ProjectionCache(std::sync::Mutex<Option<CachedProjection>>);

struct CachedProjection {
    archive: std::sync::Weak<FoldArchive>,
    first_entry_id: String,
    source_message_count: usize,
    messages: Arc<Vec<(Message, bool)>>,
}

impl std::fmt::Debug for ProjectionCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProjectionCache").finish_non_exhaustive()
    }
}

impl ContextFoldEntry {
    /// Public status projection: no archive bytes or digest escape here.
    pub fn status(&self) -> Value {
        json_status(self)
    }

    fn validate_metadata(&self) -> Result<()> {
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
        Ok(())
    }

    fn decode(&self) -> Result<Option<ArchivePayload>> {
        self.validate_metadata()?;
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
                #[cfg(test)]
                ARCHIVE_DECODES.set(ARCHIVE_DECODES.get() + 1);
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
///
/// The structural check is version-independent: it asserts that a context_fold
/// row is a well-formed archive and overlay. Header-derived admission lives in
/// [`admit_fold_entry`], which is what every loader and write path calls.
pub fn check_frame_integrity(json: &str) -> Result<()> {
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
    let entry: SessionEntry = serde_json::from_str(json).map_err(|_| integrity())?;
    let SessionEntry::ContextFold(fold) = entry else {
        return Err(integrity());
    };
    fold.decode()?;
    Ok(())
}

/// Header-derived admission: a context_fold row is legal only under a v4
/// header. Loader and write paths must pass the verified header version.
pub fn admit_fold_entry(version: Option<u8>, json: &str) -> Result<()> {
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
    check_frame_integrity(json)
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
    messages: Arc<Vec<(Message, bool)>>,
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
        self.apply_cached(fold, messages, None)
    }

    pub(super) fn apply_cached(
        &mut self,
        fold: &ContextFoldEntry,
        messages: &mut Vec<(Message, bool)>,
        cache: Option<&ProjectionCache>,
    ) -> Result<()> {
        // Keep the base fold across nested overlays. Only immutable archive
        // decoding is reusable: check the envelope and live prefix every time.
        let cache = cache.filter(|_| fold.operation == FoldOperation::Fold && fold.depth == 1);
        if let (Some(cache), Some(archive)) = (cache, &fold.archive)
            && let Ok(slot) = cache.0.try_lock()
            && let Some(hit) = slot.as_ref()
            && hit.archive.ptr_eq(&Arc::downgrade(archive))
            && hit.first_entry_id == fold.first_entry_id
            && hit.source_message_count == fold.source_message_count
            && hit.messages.len() == fold.prefix_message_count
        {
            fold.validate_metadata()?;
            let archived = Arc::clone(&hit.messages);
            drop(slot);
            return self.apply_decoded(fold, Some(archived), messages);
        }

        let archived = fold.decode()?.map(|payload| Arc::new(payload.messages));
        self.apply_decoded(fold, archived, messages)?;
        if let (Some(cache), Some(archive), Some(active)) =
            (cache, &fold.archive, self.stack.last())
            && let Ok(mut slot) = cache.0.try_lock()
        {
            *slot = Some(CachedProjection {
                archive: Arc::downgrade(archive),
                first_entry_id: fold.first_entry_id.clone(),
                source_message_count: fold.source_message_count,
                messages: Arc::clone(&active.messages),
            });
        }
        Ok(())
    }

    // Let source-chain validation compare the native prefix and then move
    // that same decoded payload into replay, without a second decode.
    fn apply_decoded(
        &mut self,
        fold: &ContextFoldEntry,
        payload: Option<Arc<Vec<(Message, bool)>>>,
        messages: &mut Vec<(Message, bool)>,
    ) -> Result<()> {
        match (fold.operation, payload) {
            (FoldOperation::Fold, Some(payload)) => {
                let bytes = fold.archive.as_ref().ok_or_else(integrity)?.source_bytes;
                if fold.depth != self.stack.len() + 1
                    || fold.prefix_message_count >= messages.len()
                    || self
                        .expansion_bytes
                        .checked_add(bytes)
                        .is_none_or(|total| total > MAX_EXPANSION_BYTES)
                    || !projections_equal(&messages[..fold.prefix_message_count], &payload)?
                {
                    return Err(integrity());
                }
                self.expansion_bytes += bytes;
                messages.drain(..fold.prefix_message_count);
                messages.insert(0, (placeholder(fold), false));
                self.stack.push(ActiveFold {
                    entry: fold.clone(),
                    messages: payload,
                });
            }
            (FoldOperation::Unfold, None) => {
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
                messages.splice(..1, Arc::unwrap_or_clone(active.messages));
            }
            _ => return Err(integrity()),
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
        if exact_projection_equal(
            live_message,
            *live_synthetic,
            archived_message,
            *archived_synthetic,
        ) {
            continue;
        }
        if comparable_projection(live_message, *live_synthetic)?
            != comparable_projection(archived_message, *archived_synthetic)?
        {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Prove equality for text turns without building two JSON trees. Destructure
/// exhaustively so new fields cannot silently escape validation. A miss is not
/// a rejection: e.g. different non-finite costs both serialize to JSON null.
pub fn exact_projection_equal(
    live: &Message,
    live_synthetic: bool,
    archived: &Message,
    archived_synthetic: bool,
) -> bool {
    let same_time = |a, b| {
        let a = if live_synthetic { 0 } else { a };
        let b = if archived_synthetic { 0 } else { b };
        a == b
    };
    match (live, archived) {
        (Message::User(UserMessage { content, timestamp }), Message::User(other)) => {
            same_time(*timestamp, other.timestamp)
                && matches!((content, &other.content), (UserContent::Text(a), UserContent::Text(b)) if a == b)
        }
        (Message::Assistant(message), Message::Assistant(other)) => {
            let AssistantMessage {
                content,
                api,
                provider,
                model,
                usage,
                stop_reason,
                stop_details,
                error_message,
                timestamp,
            } = message.as_ref();
            same_time(*timestamp, other.timestamp)
                && api == &other.api
                && provider == &other.provider
                && model == &other.model
                && usage == &other.usage
                && stop_reason == &other.stop_reason
                && stop_details == &other.stop_details
                && error_message == &other.error_message
                && content.len() == other.content.len()
                && content.iter().zip(&other.content).all(
                    |pair| matches!(pair, (ContentBlock::Text(a), ContentBlock::Text(b)) if a == b),
                )
        }
        _ => false,
    }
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

fn validation_limit() -> Error {
    Error::session("PI_FOLD_LIMIT: aggregate context fold validation work budget exceeded")
}

struct ValidationBudget {
    work: usize,
    archive_bytes: usize,
}

impl Default for ValidationBudget {
    fn default() -> Self {
        Self {
            work: MAX_VALIDATION_WORK,
            archive_bytes: MAX_VALIDATION_ARCHIVE_BYTES,
        }
    }
}

impl ValidationBudget {
    /// Reserve atomically: a failed reservation spends neither allowance.
    fn charge(&mut self, work: usize, archive_bytes: usize) -> Result<()> {
        let work = self.work.checked_sub(work).ok_or_else(validation_limit)?;
        let archive_bytes = self
            .archive_bytes
            .checked_sub(archive_bytes)
            .ok_or_else(validation_limit)?;
        self.work = work;
        self.archive_bytes = archive_bytes;
        Ok(())
    }

    fn projection_work(path_len: usize, transforms: usize) -> Result<usize> {
        transforms
            .checked_add(8)
            .and_then(|passes| path_len.checked_mul(passes))
            .ok_or_else(validation_limit)
    }

    /// Reserve before cloning messages, shifting prefixes, or decoding archives.
    /// Each transform can rescan/shift a whole path; eight base passes cover
    /// boundary checks and metadata/reminder rebuilds. Keep charging both
    /// source checks (native comparison and replay) against the existing
    /// admission limit even though they now share the decoded payload.
    fn reserve_projection(&mut self, path: &[&SessionEntry], archive_copies: usize) -> Result<()> {
        self.charge(path.len(), 0)?; // Pay for the metadata-only reservation scan.
        let mut transforms = 0_usize;
        let mut archive_bytes = 0_usize;
        for entry in path {
            match entry {
                SessionEntry::ContextFold(fold) => {
                    transforms = transforms.checked_add(1).ok_or_else(validation_limit)?;
                    if let Some(archive) = &fold.archive {
                        archive_bytes = archive_bytes
                            .checked_add(archive.source_bytes)
                            .ok_or_else(validation_limit)?;
                    }
                }
                SessionEntry::Compaction(_) => {
                    transforms = transforms.checked_add(1).ok_or_else(validation_limit)?;
                }
                SessionEntry::Custom(custom) if custom.custom_type == "rewind" => {
                    transforms = transforms.checked_add(1).ok_or_else(validation_limit)?;
                }
                _ => {}
            }
        }
        let work = Self::projection_work(path.len(), transforms)?;
        let archive_bytes = archive_bytes
            .checked_mul(archive_copies)
            .ok_or_else(validation_limit)?;
        self.charge(work, archive_bytes)
    }
}

/// Validate every fold's full source chain and every terminal retained path.
/// Callers normalize IDs and validate the structural graph first. Unrelated
/// legacy paths retain their existing admission behavior.
/// Shared crate-level API; the containing module is `pub(crate)`.
pub fn validate_entries(version: Option<u8>, entries: &[SessionEntry]) -> Result<()> {
    validate_entries_with_budget(version, entries, &mut ValidationBudget::default())
}

fn validate_entries_with_budget(
    version: Option<u8>,
    entries: &[SessionEntry],
    budget: &mut ValidationBudget,
) -> Result<()> {
    if !entries
        .iter()
        .any(|entry| matches!(entry, SessionEntry::ContextFold(_)))
    {
        return Ok(());
    }
    if version != Some(FOLD_SESSION_VERSION) {
        return Err(Error::session(
            "PI_FOLD_VERSION: context_fold requires session format v4",
        ));
    }
    // Index construction, source selection, parent collection and leaf selection.
    let metadata_work = entries.len().checked_mul(4).ok_or_else(validation_limit)?;
    budget.charge(metadata_work, 0)?;
    let index = entries
        .iter()
        .filter_map(|entry| entry.base_id().map(|id| (id.as_str(), entry)))
        .collect::<HashMap<_, _>>();
    validate_source_chains(entries, &index, budget)?;
    validate_terminal_paths(entries, &index, budget)
}

fn validate_source_chains(
    entries: &[SessionEntry],
    index: &HashMap<&str, &SessionEntry>,
    budget: &mut ValidationBudget,
) -> Result<()> {
    for entry in entries {
        let SessionEntry::ContextFold(_) = entry else {
            continue;
        };
        let mut path = Vec::new();
        let mut cursor = Some(entry);
        let mut visited = HashSet::new();
        while let Some(current) = cursor {
            budget.charge(1, 0)?; // Before growing or repeatedly walking an ancestry.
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
        budget.reserve_projection(&path, 2)?;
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
        // The floor must be known BEFORE the walk reaches a marker, because
        // markers appended after a fold row are visited after the row that
        // establishes the floor, and markers inside an archived prefix are
        // visited BEFORE it. Establishing the floor in a pre-pass over the same
        // path is what makes the boundary rule below reachable at all.
        for (step, current) in path.iter().enumerate() {
            if let SessionEntry::Message(_) = current {
                native_steps.push(step);
            } else if let SessionEntry::ContextFold(fold) = current
                && fold.operation == FoldOperation::Fold
                && fold.archive.is_some()
                && let Some(&kept_step) = native_steps.get(fold.source_message_count)
            {
                archived_floor =
                    Some(archived_floor.map_or(kept_step, |floor: usize| floor.max(kept_step)));
            }
        }
        for (step, current) in path.iter().enumerate() {
            match current {
                SessionEntry::Message(entry) => {
                    native.push(entry);
                    if let Some(projected) = projected_message(entry) {
                        messages.push(projected);
                    }
                }
                SessionEntry::ContextFold(fold) => {
                    let payload = fold.decode()?;
                    if let Some(payload) = &payload
                        && (fold.source_message_count >= native.len()
                            || native
                                .get(fold.source_message_count)
                                .and_then(|entry| entry.base.id.as_deref())
                                != Some(fold.first_kept_entry_id.as_str())
                            || !native_entries_equal(
                                &native[..fold.source_message_count],
                                &payload.native_entries,
                            )?)
                    {
                        return Err(integrity());
                    }
                    replay.apply_decoded(
                        fold,
                        payload.map(|p| Arc::new(p.messages)),
                        &mut messages,
                    )?;
                }
                // A lossy transform or a checkpoint/rewind collapse threatens
                // replay only when it sits INSIDE an archived prefix, where the
                // archive cannot account for it. Appended after a fold it lies
                // outside the archive and stays legal, because `/checkpoint`,
                // `/rewind` and a branch-switch summary legitimately follow a
                // fold. Compaction mixing is checked below and by actual
                // retained-window replay.
                SessionEntry::BranchSummary(_) => {
                    if archived_floor.is_some_and(|floor| step < floor) {
                        return Err(integrity());
                    }
                }
                SessionEntry::Custom(custom)
                    if matches!(custom.custom_type.as_str(), "checkpoint" | "rewind")
                        && archived_floor.is_some_and(|floor| step < floor) =>
                {
                    return Err(integrity());
                }
                _ => {}
            }
        }
        // A compaction row anywhere on the path of an ACTIVE fold is fatal: the
        // rebuild walk truncates the prefix at the newest summary and resumes at
        // `first_kept_entry_id`, so the archived rows are never replayed, the
        // placeholder vanishes, and a later unfold pops an empty stack. The
        // archive digest comparison cannot catch a reduction appended AFTER the
        // fold row, because the archived bytes still match the rows they claim.
        // A CLOSED fold tolerates it: its archive is already restored and the
        // remaining rows are ordinary history, so `/unfold` then `/compact`
        // stays a legal sequence.
        if !replay.stack.is_empty()
            && path
                .iter()
                .any(|entry| matches!(entry, SessionEntry::Compaction(_)))
        {
            return Err(integrity());
        }
    }
    Ok(())
}

fn validate_terminal_paths(
    entries: &[SessionEntry],
    index: &HashMap<&str, &SessionEntry>,
    budget: &mut ValidationBudget,
) -> Result<()> {
    // A fold's ancestor walk cannot see a later compaction. Check every terminal
    // branch using the same retained-window rebuild as provider context, even
    // when the selected leaf belongs to another branch.
    let parents = entries
        .iter()
        .filter_map(|entry| entry.base().parent_id.as_deref())
        .collect::<HashSet<_>>();
    for terminal in entries.iter().filter(|entry| {
        entry
            .base_id()
            .is_some_and(|id| !parents.contains(id.as_str()))
    }) {
        let mut path = Vec::new();
        let mut cursor = Some(terminal);
        let mut visited = HashSet::new();
        while let Some(entry) = cursor {
            budget.charge(1, 0)?; // Shared prefixes are charged again, never reset per leaf.
            let id = entry.base_id().ok_or_else(integrity)?;
            if !visited.insert(id) {
                return Err(integrity());
            }
            path.push(entry);
            cursor = entry
                .base()
                .parent_id
                .as_deref()
                .and_then(|parent| index.get(parent).copied());
        }
        path.reverse();
        validate_retained_fold_path(&path, budget)?;
    }
    Ok(())
}

fn validate_retained_fold_path(
    path: &[&SessionEntry],
    budget: &mut ValidationBudget,
) -> Result<()> {
    budget.charge(path.len(), 0)?;
    if !path
        .iter()
        .any(|entry| matches!(entry, SessionEntry::ContextFold(_)))
    {
        return Ok(());
    }
    budget.reserve_projection(path, 1)?;
    if compaction_cut_skips_a_fold(path) {
        return Err(Error::session(
            "PI_FOLD_INTEGRITY: a reduction excludes an unclosed context fold from its retained window",
        ));
    }
    if let Some(error) =
        Session::rebuild_from_path(path.len(), |index| path[index], None).replay_failure
    {
        return Err(Error::session(format!(
            "PI_FOLD_INTEGRITY: session path cannot replay its context folds: {error}"
        )));
    }
    Ok(())
}

/// Check the selected path too: a persisted selection may be a nonterminal
/// ancestor, whose retained window differs from its terminal descendants.
pub fn reject_unprojectable_fold_graph(session: &Session) -> Result<()> {
    if !session
        .entries
        .iter()
        .any(|entry| matches!(entry, SessionEntry::ContextFold(_)))
    {
        return Ok(());
    }
    let mut budget = ValidationBudget::default();
    // Bound path collection before it allocates/walks, even for a nonterminal
    // selection. The complete graph is a conservative upper bound on its path.
    budget.charge(session.entries.len(), 0)?;
    let path = session.entries_for_current_path();
    // Preserve the existing combined collection/projection admission ceiling
    // before handing an already collected path to the shared primitive.
    budget.charge(path.len(), 0)?;
    if path
        .iter()
        .any(|entry| matches!(entry, SessionEntry::ContextFold(_)))
    {
        budget.reserve_projection(&path, 1)?;
    }
    validate_path_projection(&path)
}

/// Validate an already collected, structurally admitted root-to-leaf path.
/// Recovery shares native retained-window replay without constructing a Session.
pub fn validate_path_projection(path: &[&SessionEntry]) -> Result<()> {
    validate_retained_fold_path(path, &mut ValidationBudget::default())
}

/// Whether an unclosed fold crosses the newest compaction's retained boundary.
/// A pair closed BEFORE the boundary may be excluded together. An unfold kept
/// without its fold, or an active archive omitted entirely, must still refuse.
/// This boundary check supplements full-source validation and real replay; a
/// balanced final stack alone never makes a cut admissible.
pub fn compaction_cut_skips_a_fold(path: &[&SessionEntry]) -> bool {
    let cut = path.iter().rev().find_map(|entry| match entry {
        SessionEntry::Compaction(compaction) => Some(compaction.first_kept_entry_id.as_str()),
        _ => None,
    });
    let Some(cut_id) = cut else {
        return false;
    };
    // Match the rebuild's missing-kept-ID fallback exactly.
    let cut_index = path
        .iter()
        .position(|candidate| candidate.base_id().map(String::as_str) == Some(cut_id))
        .or_else(|| {
            path.iter()
                .rposition(|candidate| matches!(candidate, SessionEntry::Compaction(_)))
        });
    let Some(cut_index) = cut_index else {
        return false;
    };
    let mut excluded = Vec::new();
    for entry in &path[..cut_index] {
        if let SessionEntry::ContextFold(fold) = entry {
            match fold.operation {
                FoldOperation::Fold => excluded.push(fold),
                FoldOperation::Unfold => {
                    let Some(active) = excluded.pop() else {
                        return true;
                    };
                    if active.fold_id != fold.fold_id || active.depth != fold.depth {
                        return true;
                    }
                }
            }
        }
    }
    !excluded.is_empty()
}

impl Session {
    /// Refuse a staged reduction whose durable graph cannot project. Validation
    /// covers every branch containing a fold; the current path must also replay
    /// without a failure, which is what catches a reduction appended after a
    /// fold row.
    pub(crate) fn validate_staged_fold_projection(&self) -> Result<()> {
        validate_entries(self.header.version, &self.entries)?;
        reject_unprojectable_fold_graph(self)
    }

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

    /// Whether any fold is still active on the current path, i.e. whether a
    /// lossless archive is standing in for real context right now. Lossy
    /// reduction must never run over an active fold, whatever the configured
    /// policy says: a compaction row appended after a fold row truncates the
    /// rebuild walk past the archive, so the fold stops replaying and its
    /// `/unfold` can no longer restore the prefix it still holds.
    #[must_use]
    pub fn has_active_fold(&self) -> bool {
        self.newest_active_fold_id().is_some()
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
            archive: Some(Arc::new(FoldArchive {
                source_bytes: bytes.len(),
                sha256: crate::package_manager::hex_encode(&Sha256::digest(&bytes)),
                encoded: base64::engine::general_purpose::STANDARD.encode(bytes),
            })),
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

#[cfg(test)]
mod validation_budget_tests {
    use super::*;

    fn fanout_session(shared_messages: usize, terminals: usize) -> Session {
        let mut session = Session::in_memory();
        session.header.version = Some(FOLD_SESSION_VERSION);
        for index in 0..3 {
            session.append_message(SessionMessage::User {
                content: UserContent::Text(format!("source {index} {}", "filler ".repeat(100))),
                timestamp: Some(0),
            });
        }
        session
            .fold_oldest(
                1,
                &crate::compaction::CompactionPrivacy::from_settings(None),
            )
            .expect("initial fold");
        for index in 0..shared_messages {
            session.append_message(SessionMessage::User {
                content: UserContent::Text(format!("shared suffix {index}")),
                timestamp: Some(0),
            });
        }
        let fork = session.leaf_id().expect("fork point").to_string();
        for index in 0..terminals {
            assert!(session.navigate_to(&fork));
            session.append_message(SessionMessage::User {
                content: UserContent::Text(format!("terminal {index}")),
                timestamp: Some(0),
            });
        }
        validate_session_entry_graph(&session.entries).expect("valid structural graph");
        session
    }

    fn archive_bytes(session: &Session) -> usize {
        session
            .entries
            .iter()
            .filter_map(|entry| match entry {
                SessionEntry::ContextFold(fold) => {
                    fold.archive.as_ref().map(|archive| archive.source_bytes)
                }
                _ => None,
            })
            .sum()
    }

    #[test]
    fn aggregate_validation_budget_counts_fanout_before_repeated_replay() {
        // Source path: 4 entries; each of three terminal paths: 12 entries.
        // Metadata 56 + source 44 + three retained paths at 144 = 532 units.
        let session = fanout_session(7, 3);
        let before = serde_json::to_value(&session.entries).expect("snapshot");
        let bytes = archive_bytes(&session);
        let mut complete = ValidationBudget::default();
        validate_entries_with_budget(session.header.version, &session.entries, &mut complete)
            .expect("ordinary fanout graph stays admissible");
        assert_eq!(MAX_VALIDATION_WORK - complete.work, 532);
        assert_eq!(
            MAX_VALIDATION_ARCHIVE_BYTES - complete.archive_bytes,
            5 * bytes
        );

        let mut bounded = ValidationBudget {
            work: 531,
            ..ValidationBudget::default()
        };
        let error =
            validate_entries_with_budget(session.header.version, &session.entries, &mut bounded)
                .expect_err("third terminal must not reset the aggregate budget");
        assert!(error.to_string().contains("PI_FOLD_LIMIT"), "{error}");
        // Third ancestry/reservation scan is paid, but its expensive replay and
        // archive decode have not been reserved or executed.
        assert_eq!(bounded.work, 107);
        assert_eq!(
            MAX_VALIDATION_ARCHIVE_BYTES - bounded.archive_bytes,
            4 * bytes
        );
        assert_eq!(
            serde_json::to_value(&session.entries).expect("after refusal"),
            before
        );

        let small = fanout_session(7, 1);
        let mut same_limit = ValidationBudget {
            work: 531,
            ..ValidationBudget::default()
        };
        validate_entries_with_budget(small.header.version, &small.entries, &mut same_limit)
            .expect("same budget admits a smaller graph");
        assert_eq!(same_limit.work, 531 - 236);
    }

    #[test]
    fn aggregate_validation_archive_budget_is_shared_by_source_ancestor_checks() {
        let mut session = fanout_session(0, 1);
        session.append_message(SessionMessage::User {
            content: UserContent::Text("newest turn retains old terminal".to_string()),
            timestamp: Some(0),
        });
        session
            .fold_oldest(
                1,
                &crate::compaction::CompactionPrivacy::from_settings(None),
            )
            .expect("nested fold");
        validate_entries(session.header.version, &session.entries).expect("valid nested graph");
        let first = session
            .entries
            .iter()
            .find_map(|entry| match entry {
                SessionEntry::ContextFold(fold) => {
                    fold.archive.as_ref().map(|archive| archive.source_bytes)
                }
                _ => None,
            })
            .expect("first archive");
        let required_sources = 2 * first + 2 * archive_bytes(&session);
        let mut budget = ValidationBudget {
            archive_bytes: required_sources - 1,
            ..ValidationBudget::default()
        };
        let error =
            validate_entries_with_budget(session.header.version, &session.entries, &mut budget)
                .expect_err("second source path cannot reset the archive budget");
        assert!(error.to_string().contains("PI_FOLD_LIMIT"), "{error}");
        assert_eq!(budget.archive_bytes, required_sources - 1 - 2 * first);
    }

    #[test]
    fn aggregate_validation_production_limit_refuses_large_valid_fanout() {
        let session = fanout_session(256, 400);
        let error = validate_entries(session.header.version, &session.entries)
            .expect_err("valid but excessive fanout must refuse, never skip remaining leaves");
        assert!(error.to_string().contains("PI_FOLD_LIMIT"), "{error}");
    }

    #[test]
    fn aggregate_validation_reservations_are_checked_and_fold_free_v3_is_unchanged() {
        let mut budget = ValidationBudget {
            work: 2,
            archive_bytes: 3,
        };
        budget
            .charge(1, 4)
            .expect_err("archive allowance exhausted");
        assert_eq!((budget.work, budget.archive_bytes), (2, 3));
        budget.charge(3, 1).expect_err("work allowance exhausted");
        assert_eq!((budget.work, budget.archive_bytes), (2, 3));
        ValidationBudget::projection_work(usize::MAX, 1).expect_err("product overflow");
        ValidationBudget::projection_work(1, usize::MAX).expect_err("pass count overflow");
        budget.charge(2, 3).expect("exact remaining allowance");
        assert_eq!((budget.work, budget.archive_bytes), (0, 0));

        let mut legacy = Session::in_memory();
        legacy.append_message(SessionMessage::User {
            content: UserContent::Text("ordinary v3 history".to_string()),
            timestamp: Some(0),
        });
        validate_entries_with_budget(legacy.header.version, &legacy.entries, &mut budget)
            .expect("fold-free v3 does not use the new budget");
        assert_eq!((budget.work, budget.archive_bytes), (0, 0));
    }

    #[test]
    fn aggregate_validation_budget_does_not_admit_an_invalid_sibling() {
        let mut session = fanout_session(7, 3);
        let kept = session.leaf_id().expect("terminal").to_string();
        session.append_compaction("invalid sibling cut".to_string(), kept, 1000, None, None);
        let error = validate_entries(session.header.version, &session.entries)
            .expect_err("adequate budget still checks every retained window");
        assert!(error.to_string().contains("PI_FOLD_INTEGRITY"), "{error}");
    }

    #[test]
    fn projection_cache_reuses_only_the_validated_archive() {
        let mut session = fanout_session(2, 1);
        ARCHIVE_DECODES.set(0);
        for _ in 0..2 {
            session.try_to_messages_for_current_path().unwrap();
        }
        assert_eq!(ARCHIVE_DECODES.get(), 1);
        session.clone().try_to_messages_for_current_path().unwrap();
        assert_eq!(ARCHIVE_DECODES.get(), 2);

        let SessionEntry::ContextFold(fold) = &mut session.entries[3] else {
            panic!("expected fold");
        };
        fold.schema += 1;
        assert!(session.try_to_messages_for_current_path().is_err());
        let SessionEntry::ContextFold(fold) = &mut session.entries[3] else {
            unreachable!()
        };
        fold.schema -= 1;
        // Same entry, length and recorded digest; different archive bytes.
        let archive = Arc::make_mut(fold.archive.as_mut().unwrap());
        archive.encoded.replace_range(..1, "!");
        assert!(session.try_to_messages_for_current_path().is_err());
        assert_eq!(ARCHIVE_DECODES.get(), 3);
    }

    #[test]
    fn source_chain_decodes_once_per_archive_visit() {
        let mut session = fanout_session(2, 1);
        session.unfold_latest("").expect("unfold");
        let index = session
            .entries
            .iter()
            .filter_map(|entry| entry.base_id().map(|id| (id.as_str(), entry)))
            .collect::<HashMap<_, _>>();

        ARCHIVE_DECODES.set(0);
        validate_source_chains(&session.entries, &index, &mut ValidationBudget::default())
            .expect("valid fold and unfold");
        // The fold is visited on its own path and again on the unfold path.
        // Unfold has no payload. The independent terminal replay is not counted.
        assert_eq!(ARCHIVE_DECODES.get(), 2);
    }

    #[test]
    fn source_chain_rejects_changed_native_prefix() {
        let mut session = fanout_session(2, 1);
        let SessionEntry::Message(first) = &mut session.entries[0] else {
            panic!("expected source message");
        };
        first.message = SessionMessage::User {
            content: UserContent::Text("changed source".to_string()),
            timestamp: Some(0),
        };
        let error = validate_entries(session.header.version, &session.entries)
            .expect_err("archive must match the original source");
        assert!(error.to_string().contains("PI_FOLD_INTEGRITY"), "{error}");
    }
}

#[cfg(test)]
mod projection_fast_path_tests {
    use super::*;

    fn check(left: &Message, synthetic: bool, right: &Message, other_synthetic: bool) {
        let expected = comparable_projection(left, synthetic).unwrap()
            == comparable_projection(right, other_synthetic).unwrap();
        let live = [(left.clone(), synthetic)];
        let archived = [(right.clone(), other_synthetic)];
        assert_eq!(projections_equal(&live, &archived).unwrap(), expected);
        assert_eq!(projections_equal(&archived, &live).unwrap(), expected);
    }

    #[test]
    fn user_timestamp_normalization_matches_json() {
        let user = |timestamp| {
            Message::User(UserMessage {
                content: UserContent::Text("hello".into()),
                timestamp,
            })
        };
        assert!(exact_projection_equal(&user(1), true, &user(2), true));
        for (left, right) in [(true, true), (false, false), (true, false), (false, true)] {
            for timestamp in [0, 1, 2] {
                check(&user(1), left, &user(timestamp), right);
            }
        }
    }

    #[test]
    fn assistant_metadata_and_fallback_match_json() {
        let base = AssistantMessage {
            content: vec![ContentBlock::Text(TextContent::new("reply"))],
            timestamp: 12,
            ..AssistantMessage::default()
        };
        let original = Message::assistant(base.clone());
        assert!(exact_projection_equal(&original, false, &original, false));
        let changed = |edit: fn(&mut AssistantMessage)| {
            let mut message = base.clone();
            edit(&mut message);
            Message::assistant(message)
        };
        for other in [
            changed(|m| m.timestamp += 1),
            changed(|m| m.model.push('x')),
            changed(|m| m.api.push('x')),
            changed(|m| m.provider.push('x')),
            changed(|m| m.usage.cache_read += 1),
            changed(|m| m.usage.cost.total = 0.25),
            changed(|m| m.stop_reason = StopReason::Length),
            changed(|m| m.error_message = Some("error".into())),
            changed(|m| {
                m.stop_details = Some(crate::model::StopDetails {
                    kind: "refusal".into(),
                    category: None,
                    explanation: None,
                });
            }),
            changed(|m| m.content.clear()),
            changed(|m| {
                let ContentBlock::Text(text) = &mut m.content[0] else {
                    unreachable!()
                };
                text.text_signature = Some("signed".into());
            }),
        ] {
            check(&original, false, &other, false);
        }
        let nan = changed(|m| m.usage.cost.total = f64::NAN);
        let inf = changed(|m| m.usage.cost.total = f64::INFINITY);
        check(&nan, false, &inf, false);
        check(&original, false, &nan, false);
        let tool = changed(|m| {
            m.content
                .push(ContentBlock::ToolCall(crate::model::ToolCall {
                    id: "call".into(),
                    name: "read".into(),
                    arguments: serde_json::json!({"path": "file"}),
                    thought_signature: None,
                }));
        });
        assert!(!exact_projection_equal(&tool, false, &tool, false));
        check(&tool, false, &tool, false);
    }
}
