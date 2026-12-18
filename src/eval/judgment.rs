//! Invocation-owned host calls and typed judgments over the eval bridge.
//!
//! A model must be selected explicitly by the host or by this cell's
//! judge_model field. Neither interpreter holds credentials, a privacy vault,
//! a provider handle. Explicit background starts transfer only prepared,
//! tool-free requests into the native session-owned jobs registry.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::Serialize;
use serde_json::{Value, json};

use crate::agent_cx::AgentCx;
use crate::auth::AuthStorage;
use crate::config::Config;
use crate::error::{Error, Result};
use crate::judgment::{Judge, JudgmentRequest, Protect};
use crate::models::ModelRegistry;
use crate::provider::StreamOptions;
use crate::tools::{ToolInvocationHost, ToolOutput};

mod background;
mod batch;
mod completion;
mod images;

pub(super) const BRIDGE_NAME: &str = "__pi_judge";
pub(super) const TOOL_CATALOG_BRIDGE_NAME: &str = "__pi_tool_catalog";
const MAX_CALLS: usize = 16;
const MAX_TOOL_CALLS: usize = 64;
const MAX_HOST_BRIDGE_ERROR_BYTES: usize = 1024 * 1024;

pub(super) struct ReservedHostCall {
    index: usize,
    call: crate::model::ToolCall,
    session: Option<String>,
    structured: bool,
}

pub(super) enum JsHostReservation {
    Native(ReservedHostCall),
    Dispatch { tool: String, input: Value },
}

/// Reserve through the invocation's shared metadata ledger without borrowing
/// Invocation. The JS scheduler uses this while a serial dispatch future owns
/// its mutable borrow.
pub(super) fn reserve_js_host_call(
    ledger: &NativeReceiptLedger,
    session: Option<&str>,
    has_host: bool,
    name: String,
    input: Value,
) -> std::result::Result<JsHostReservation, String> {
    if background::Operation::for_bridge(&name).is_some()
        || name == BRIDGE_NAME
        || name == batch::BRIDGE_NAME
        || name == completion::BRIDGE_NAME
        || (name.starts_with("__pi_") && name != "__pi_tool_result")
        || !has_host
    {
        return Ok(JsHostReservation::Dispatch { tool: name, input });
    }
    let request = super::bridge_result::Request::parse(&name, input)?;
    if request.name.starts_with("__pi_") {
        return Err(
            "EVAL_BRIDGE_RECURSION: internal eval bridges cannot be nested as host tools".into(),
        );
    }
    ledger
        .reserve(
            request.name,
            request.args,
            request.structured,
            session.map(str::to_owned),
        )
        .map(JsHostReservation::Native)
}

/// Validate the bridge envelope before a synchronous mixed-mode refusal can
/// bypass the ordinary ordered reservation path. This grants no authority and
/// mutates no receipt state.
pub(super) fn validate_js_host_call(
    name: &str,
    input: &Value,
    has_host: bool,
) -> std::result::Result<bool, String> {
    if background::Operation::for_bridge(name).is_some()
        || name == BRIDGE_NAME
        || name == batch::BRIDGE_NAME
        || name == completion::BRIDGE_NAME
        || (name.starts_with("__pi_") && name != "__pi_tool_result")
        || !has_host
    {
        return Ok(false);
    }
    let request = super::bridge_result::Request::parse(name, input.clone())?;
    if request.name.starts_with("__pi_") {
        return Err(
            "EVAL_BRIDGE_RECURSION: internal eval bridges cannot be nested as host tools".into(),
        );
    }
    if request.name.is_empty()
        || request.name.len() > 128
        || request.name.chars().any(char::is_control)
        || !request.args.is_object()
    {
        return Err("EVAL_BRIDGE_INPUT: expected a bounded tool name and object arguments".into());
    }
    Ok(true)
}

pub(super) enum HostCallAdmission {
    Read {
        reserved: ReservedHostCall,
        admission: crate::tools::EvalReadAdmission,
    },
    Barrier(ReservedHostCall),
}

pub(super) enum HostCallAdmissionResult {
    Ready(Box<HostCallAdmission>),
    Failed(HostCallCompletion),
}

pub(super) struct HostCallCompletion {
    index: usize,
    reply: std::result::Result<String, String>,
    tool_error: bool,
}

/// Cell-owned receipt metadata shared with the scheduler while it owns a
/// mutable Invocation borrow. It contains no host capability and never crosses
/// an await while locked.
#[derive(Clone, Default)]
pub(super) struct NativeReceiptLedger(Arc<Mutex<Vec<Value>>>);

impl NativeReceiptLedger {
    pub(super) fn reserve(
        &self,
        name: String,
        args: Value,
        structured: bool,
        session: Option<String>,
    ) -> std::result::Result<ReservedHostCall, String> {
        if name.is_empty()
            || name.len() > 128
            || name.chars().any(char::is_control)
            || !args.is_object()
        {
            return Err(
                "EVAL_BRIDGE_INPUT: expected a bounded tool name and object arguments".into(),
            );
        }
        let call = crate::model::ToolCall {
            id: format!("eval-{}", uuid::Uuid::new_v4().simple()),
            name,
            arguments: args,
            thought_signature: None,
        };
        let index = {
            let mut receipts = self
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if receipts.len() >= MAX_TOOL_CALLS {
                return Err("EVAL_BRIDGE_LIMIT: at most 64 host tool calls per cell".into());
            }
            let index = receipts.len();
            receipts.push(json!({
                "toolCallId": call.id,
                "tool": call.name,
                "status": "incomplete",
            }));
            drop(receipts);
            index
        };
        Ok(ReservedHostCall {
            index,
            call,
            session,
            structured,
        })
    }

    pub(super) fn len(&self) -> usize {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    pub(super) fn snapshot(&self) -> Vec<Value> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub(super) fn complete(
        &self,
        completion: HostCallCompletion,
    ) -> std::result::Result<String, String> {
        {
            let mut receipts = self
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let receipt = receipts
                .get_mut(completion.index)
                .and_then(Value::as_object_mut)
                .ok_or_else(|| {
                    "EVAL_TOOL_RECEIPT: native call receipt was unavailable".to_string()
                })?;
            receipt.insert(
                "status".into(),
                json!(if completion.tool_error {
                    "failed"
                } else {
                    "completed"
                }),
            );
            receipt.insert("isError".into(), json!(completion.tool_error));
            drop(receipts);
        }
        completion.reply
    }

    fn fail(&self, index: usize, reason: &str) {
        let mut receipts = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(receipt) = receipts.get_mut(index).and_then(Value::as_object_mut) {
            receipt.insert("status".into(), json!("failed"));
            receipt.insert("isError".into(), json!(true));
            receipt.insert(
                "admissionError".into(),
                json!(bounded_host_error(reason.to_owned())),
            );
        }
    }

    fn finish_output(&self, index: usize, outcome: &Result<ToolOutput>) {
        let mut receipts = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(receipt) = receipts.get_mut(index).and_then(Value::as_object_mut) {
            if let Ok(output) = outcome {
                receipt.insert(
                    "status".into(),
                    json!(if output.is_error {
                        "failed"
                    } else {
                        "completed"
                    }),
                );
                receipt.insert("isError".into(), json!(output.is_error));
            } else {
                receipt.insert("status".into(), json!("failed"));
                receipt.insert("isError".into(), json!(true));
            }
        }
    }
}

impl HostCallCompletion {
    pub(super) fn reply_bytes(&self) -> usize {
        self.reply.as_ref().map_or_else(String::len, String::len)
    }

    pub(super) fn reject_result_budget(&mut self) {
        self.reply = Err("EVAL_BRIDGE_LIMIT: concurrent result byte budget exceeded".into());
    }

    pub(super) fn refusal(index: usize, message: String) -> Self {
        Self {
            index,
            reply: Err(bounded_host_error(message)),
            tool_error: true,
        }
    }
}

fn bounded_host_error(message: String) -> String {
    if message.len() <= MAX_HOST_BRIDGE_ERROR_BYTES {
        return message;
    }
    let mut end = MAX_HOST_BRIDGE_ERROR_BYTES;
    while !message.is_char_boundary(end) {
        end -= 1;
    }
    message[..end].to_owned() // ubs:ignore[rust.panic.direct-indexing] -- The preceding length check bounds end, and the character-boundary loop makes the UTF-8 slice valid.
}

impl ReservedHostCall {
    pub(super) const fn receipt_index(&self) -> usize {
        self.index
    }
}

pub(super) type SnapshotPrivacy<'a> =
    dyn Fn() -> crate::text_completion::AuxiliaryPrivacySnapshot + Send + Sync + 'a;

#[derive(Clone, Debug, Serialize)]
struct Selection {
    provider: String,
    model: String,
}

impl Selection {
    fn parse(value: &Value) -> Result<Self> {
        let fields = value
            .as_object()
            .filter(|fields| fields.len() == 2)
            .ok_or_else(input_error)?;
        let provider = fields
            .get("provider")
            .and_then(Value::as_str)
            .ok_or_else(input_error)?;
        let model = fields
            .get("model")
            .and_then(Value::as_str)
            .ok_or_else(input_error)?;
        if [provider, model].into_iter().any(|part| {
            part.is_empty()
                || part.len() > 256
                || part.trim() != part
                || part.chars().any(char::is_control)
        }) {
            return Err(input_error());
        }
        // Bound borrowed names before making any copy of guest-controlled data.
        Ok(Self {
            provider: provider.to_owned(),
            model: model.to_owned(),
        })
    }
}

fn input_error() -> Error {
    Error::tool(
        "eval",
        "EVAL_INPUT: judge_model requires exactly nonempty provider and model strings (at most 256 bytes each)",
    )
}

fn binding_error() -> Error {
    Error::tool(
        "judge",
        "PI_JUDGE_BINDING: selected model, trusted configuration or credentials unavailable; no fallback",
    )
}

/// Only non-secret model names may come from the cell. Model endpoints,
/// credentials and request headers come from the host's existing registry.
fn resolve(cwd: &Path, selection: &Selection) -> Result<Judge> {
    let global_dir = Config::global_dir();
    let override_path = std::env::var_os("PI_CONFIG_PATH").map(PathBuf::from);
    let global = Config::load_with_roots_and_project_trust(
        override_path.as_deref(),
        &global_dir,
        cwd,
        false,
    )
    .map_err(|_| binding_error())?;
    let trust = crate::workspace_trust::establish(
        cwd,
        &global_dir.join(crate::workspace_trust::TRUST_STORE_FILE),
        &crate::workspace_trust::TrustInputs {
            cli_trust: false,
            trust_all_workspaces: global.trust_all_workspaces.unwrap_or(false),
            env_override: std::env::var(crate::workspace_trust::TRUST_ENV_VAR).ok(),
            interactive: false,
        },
        |_| Err(binding_error()),
    )
    .map_err(|_| binding_error())?;
    let config = Config::load_with_roots_and_project_trust(
        override_path.as_deref(),
        &global_dir,
        cwd,
        trust.trusted,
    )
    .map_err(|_| binding_error())?;
    if config.disabled_providers.as_ref().is_some_and(|providers| {
        providers.iter().any(|provider| {
            crate::provider_metadata::provider_ids_match(provider, &selection.provider)
        })
    }) {
        return Err(binding_error());
    }
    let mut auth = AuthStorage::load(Config::auth_path()).map_err(|_| binding_error())?;
    auth.set_command_working_directory(cwd)
        .map_err(|_| binding_error())?;
    let registry = ModelRegistry::load(&auth, None);
    let entry = registry
        .find(&selection.provider, &selection.model)
        .ok_or_else(binding_error)?;
    if config.disabled_providers.as_ref().is_some_and(|providers| {
        providers.iter().any(|provider| {
            crate::provider_metadata::provider_ids_match(provider, &entry.model.provider)
        })
    }) {
        return Err(binding_error());
    }
    let api_key =
        crate::models::normalize_api_key_opt(auth.resolve_api_key(&entry.model.provider, None))
            .or_else(|| crate::models::normalize_api_key_opt(entry.api_key.clone()));
    if crate::models::model_requires_configured_credential(&entry) && api_key.is_none() {
        return Err(binding_error());
    }
    let options = StreamOptions {
        api_key,
        headers: entry.headers.clone(),
        max_tokens: Some(entry.model.max_tokens.min(4096)),
        ..StreamOptions::default()
    };
    let provider = crate::providers::create_provider_with_auth(&entry, None, Some(&auth))
        .map_err(|_| binding_error())?;
    Ok(Judge::new(provider, options)
        .with_image_support(
            entry
                .model
                .input
                .contains(&crate::provider::InputType::Image),
        )
        .with_secrets_settings(config.secrets.as_ref()))
}

/// Deliberately borrowed through the native runner. Never retain the Agent's
/// live privacy callback in a shared tool, interpreter realm or background task.
pub(super) struct Invocation<'p> {
    judge: Option<Judge>,
    selection: Option<Selection>,
    protect: Option<&'p Protect<'p>>,
    receipts: Vec<Value>,
    host: Option<&'p dyn ToolInvocationHost>,
    host_session: Option<String>,
    native_receipts: NativeReceiptLedger,
    snapshot_privacy: Option<&'p SnapshotPrivacy<'p>>,
}

impl<'p> Invocation<'p> {
    pub(super) fn new(
        judge: Option<Judge>,
        input: &Value,
        protect: Option<&'p Protect<'p>>,
    ) -> Result<Self> {
        let selection = input.get("judge_model").map(Selection::parse).transpose()?;
        if judge.is_some() && selection.is_some() {
            return Err(Error::tool(
                "eval",
                "EVAL_INPUT: judge_model cannot replace a host-bound Judge",
            ));
        }
        Ok(Self {
            judge,
            selection,
            protect,
            receipts: Vec::new(),
            host: None,
            host_session: None,
            native_receipts: NativeReceiptLedger::default(),
            snapshot_privacy: None,
        })
    }

    pub(super) fn with_host(mut self, host: Option<&'p dyn ToolInvocationHost>) -> Self {
        self.host = host;
        self
    }

    pub(super) fn with_snapshot_privacy(
        mut self,
        snapshot: Option<&'p SnapshotPrivacy<'p>>,
    ) -> Self {
        self.snapshot_privacy = snapshot;
        self
    }

    pub(super) fn bind_host_session(&mut self, session: &str) {
        self.host_session = Some(session.to_owned());
    }

    pub(super) fn host(&self) -> Option<&'p dyn ToolInvocationHost> {
        self.host
    }

    pub(super) fn native_receipt_ledger(&self) -> NativeReceiptLedger {
        self.native_receipts.clone()
    }

    pub(super) fn native_receipt_snapshot(&self) -> Vec<Value> {
        self.native_receipts.snapshot()
    }

    pub(super) fn native_session(&self) -> Option<String> {
        self.host_session.clone()
    }

    /// Reserve an ordinary mounted-host call without awaiting or exposing a
    /// mutable receipt borrow. Internal judgment/completion/background bridges
    /// and standalone fallback retain their existing dispatch path.
    pub(super) fn reserve_js_host_call(
        &self,
        name: String,
        input: Value,
    ) -> std::result::Result<JsHostReservation, String> {
        reserve_js_host_call(
            &self.native_receipts,
            self.host_session.as_deref(),
            self.host.is_some(),
            name,
            input,
        )
    }

    fn reserve_host_call(
        &self,
        name: String,
        args: Value,
        structured: bool,
    ) -> std::result::Result<ReservedHostCall, String> {
        self.native_receipts
            .reserve(name, args, structured, self.host_session.clone())
    }

    /// Async classification is separate from serial execution: `None` is
    /// returned to the ordered dispatcher as a barrier decision, never run
    /// inline while earlier reads may still be active.
    pub(super) async fn admit_host_call(
        reserved: ReservedHostCall,
        host: &dyn ToolInvocationHost,
    ) -> HostCallAdmissionResult {
        let Some(session) = reserved.session.as_deref() else {
            return HostCallAdmissionResult::Failed(HostCallCompletion {
                index: reserved.index,
                reply: Err("EVAL_SESSION_UNAVAILABLE: native cell owner was not captured".into()),
                tool_error: true,
            });
        };
        match host.reserve_eval_read(&reserved.call, session).await {
            Ok(Some(admission)) => {
                HostCallAdmissionResult::Ready(Box::new(HostCallAdmission::Read {
                    reserved,
                    admission,
                }))
            }
            Ok(None) => {
                HostCallAdmissionResult::Ready(Box::new(HostCallAdmission::Barrier(reserved)))
            }
            Err(error) => HostCallAdmissionResult::Failed(HostCallCompletion {
                index: reserved.index,
                reply: Err(bounded_host_error(error.to_string())),
                tool_error: true,
            }),
        }
    }

    pub(super) async fn run_admitted_host_call(
        reserved: ReservedHostCall,
        admission: crate::tools::EvalReadAdmission,
        host: &dyn ToolInvocationHost,
    ) -> HostCallCompletion {
        let ReservedHostCall {
            index, structured, ..
        } = reserved;
        let outcome = host.call_tool_for_eval(admission).await;
        Self::encode_host_completion(index, structured, outcome)
    }

    pub(super) async fn run_barrier_host_call(
        reserved: ReservedHostCall,
        host: &dyn ToolInvocationHost,
    ) -> HostCallCompletion {
        let ReservedHostCall {
            index,
            call,
            session,
            structured,
        } = reserved;
        let outcome = match session.as_deref() {
            Some(session) => host.call_tool(call, session).await,
            None => Err(crate::error::Error::tool(
                "eval",
                "EVAL_SESSION_UNAVAILABLE: native cell owner was not captured",
            )),
        };
        Self::encode_host_completion(index, structured, outcome)
    }

    fn encode_host_completion(
        index: usize,
        structured: bool,
        outcome: crate::error::Result<ToolOutput>,
    ) -> HostCallCompletion {
        let (reply, tool_error) = match outcome {
            Ok(output) => {
                let is_error = output.is_error;
                let encoded = if structured {
                    super::bridge_result::structured(&output)
                } else {
                    super::bridge_result::text(&output)
                };
                (encoded, is_error)
            }
            Err(error) => (Err(bounded_host_error(error.to_string())), true),
        };
        HostCallCompletion {
            index,
            reply,
            tool_error,
        }
    }

    /// Apply a detached completion only on the owning event loop, in original
    /// receipt order. No child future ever borrows `Invocation` mutably.
    pub(super) fn complete_host_call(
        &self,
        completion: HostCallCompletion,
    ) -> std::result::Result<String, String> {
        self.native_receipts.complete(completion)
    }

    pub(super) fn fail_host_call(&self, index: usize, reason: &str) {
        self.native_receipts.fail(index, reason);
    }

    pub(super) async fn dispatch(
        &mut self,
        tool: &super::EvalTool,
        name: &str,
        input: Value,
    ) -> std::result::Result<String, String> {
        if name == TOOL_CATALOG_BRIDGE_NAME {
            self.discover_tools(input).await
        } else if let Some(operation) = background::Operation::for_bridge(name) {
            self.start_background(tool, operation, input).await
        } else if name == BRIDGE_NAME {
            self.evaluate(&tool.cwd, input).await
        } else if name == batch::BRIDGE_NAME {
            self.evaluate_batch(&tool.cwd, input).await
        } else if name == completion::BRIDGE_NAME {
            self.complete(&tool.cwd, input).await
        } else if let Some(host) = self.host {
            self.call_host(host, name, input).await
        } else {
            // Check the raw operation before structured-result unwrapping.
            // Nested tool.result calls cannot expand the normal tool whitelist.
            tool.run_bridge_call_parts(name, input).await
        }
    }

    /// Metadata-only registry lookup. This reserved bridge operation is not a
    /// native tool call: it creates no invocation receipt and cannot execute a
    /// registered tool.
    async fn discover_tools(&self, input: Value) -> std::result::Result<String, String> {
        if input.get("action").and_then(Value::as_str) == Some("list")
            && ["query", "limit", "after"].into_iter().any(|field| {
                input
                    .as_object()
                    .is_some_and(|object| object.get(field).is_some_and(Value::is_null))
            })
        {
            return Err(
                "EVAL_TOOL_CATALOG_INPUT: optional list fields must be omitted or have valid values"
                    .to_string(),
            );
        }
        let request: crate::tools::ToolDiscoveryRequest =
            serde_json::from_value(input).map_err(|_| {
                "EVAL_TOOL_CATALOG_INPUT: expected a list or describe request".to_string()
            })?;
        let request = match request {
            crate::tools::ToolDiscoveryRequest::List {
                query,
                limit,
                after,
            } => {
                for (field, value) in [("query", query.as_deref()), ("after", after.as_deref())] {
                    if value
                        .is_some_and(|text| text.len() > 128 || text.chars().any(char::is_control))
                    {
                        return Err(format!(
                            "EVAL_TOOL_CATALOG_INPUT: {field} must be a control-free string of at most 128 UTF-8 bytes"
                        ));
                    }
                }
                if limit == Some(0) {
                    return Err(
                        "EVAL_TOOL_CATALOG_INPUT: limit must be a positive integer".to_string()
                    );
                }
                crate::tools::ToolDiscoveryRequest::List {
                    query,
                    limit: limit.map(|value| value.min(32)),
                    after,
                }
            }
            crate::tools::ToolDiscoveryRequest::Describe { name } => {
                if name.is_empty() || name.len() > 128 || name.chars().any(char::is_control) {
                    return Err("EVAL_TOOL_CATALOG_INPUT: name must be a nonempty control-free string of at most 128 UTF-8 bytes".to_string());
                }
                crate::tools::ToolDiscoveryRequest::Describe { name }
            }
        };
        let host = self.host.ok_or_else(|| {
            "EVAL_TOOL_CATALOG_UNAVAILABLE: metadata lookup requires an Agent host".to_string()
        })?;
        let session = self.host_session.as_deref().ok_or_else(|| {
            "EVAL_SESSION_UNAVAILABLE: native cell owner was not captured".to_string()
        })?;
        let result = host
            .discover_tools(session, request)
            .await
            .map_err(|error| error.to_string())?;
        match crate::tools::discovery_json_size(&result, 16 * 1024) {
            Ok(Some(_)) => {}
            Ok(None) => {
                return Err("EVAL_TOOL_CATALOG_LIMIT: metadata response exceeds 16 KiB".to_string());
            }
            Err(_) => {
                return Err("EVAL_TOOL_CATALOG_RESPONSE: could not encode metadata".to_string());
            }
        }
        let encoded = serde_json::to_string(&result)
            .map_err(|_| "EVAL_TOOL_CATALOG_RESPONSE: could not encode metadata".to_string())?;
        if encoded.len() > 16 * 1024 {
            return Err("EVAL_TOOL_CATALOG_LIMIT: metadata response exceeds 16 KiB".to_string());
        }
        Ok(encoded)
    }

    async fn call_host(
        &mut self,
        host: &dyn ToolInvocationHost,
        name: &str,
        input: Value,
    ) -> std::result::Result<String, String> {
        let request = super::bridge_result::Request::parse(name, input)?;
        let output = self
            .call_host_output(host, request.name, request.args)
            .await?;
        if request.structured {
            super::bridge_result::structured(&output)
        } else {
            super::bridge_result::text(&output)
        }
    }

    /// The same dispatch and receipt path serves guest calls and image reads.
    /// Image preparation consumes native content directly, so encoded image
    /// bytes need not make a redundant round trip through guest JSON framing.
    async fn call_host_output(
        &mut self,
        host: &dyn ToolInvocationHost,
        name: String,
        args: Value,
    ) -> std::result::Result<ToolOutput, String> {
        let reserved =
            self.native_receipts
                .reserve(name, args, false, self.host_session.clone())?;
        let ReservedHostCall {
            index,
            call,
            session,
            ..
        } = reserved;
        let outcome = match session.as_deref() {
            Some(session) => host.call_tool(call, session).await,
            None => Err(Error::tool(
                "eval",
                "EVAL_SESSION_UNAVAILABLE: native cell owner was not captured",
            )),
        };
        self.native_receipts.finish_output(index, &outcome);
        outcome.map_err(|error| error.to_string())
    }

    pub(super) async fn evaluate(
        &mut self,
        cwd: &Path,
        input: Value,
    ) -> std::result::Result<String, String> {
        let (request, images) = images::parse_request(input).map_err(public_error)?;
        if self.judge.is_none() && self.selection.is_none() {
            return Err(
                "PI_JUDGE_UNBOUND: supply this cell's judge_model or bind a Judge in the host"
                    .into(),
            );
        }
        if self.receipts.len() >= MAX_CALLS {
            return Err("PI_JUDGE_LIMIT: at most 16 judgment attempts per eval cell".into());
        }
        let index = self.receipts.len();
        // Install before the first await so a cell watchdog can report an
        // incomplete attempt. A caller dropping the entire eval future still
        // cannot receive a result; this is not a durable billing journal.
        self.receipts.push(json!({
            "attempt": index + 1,
            "selectedModel": self.selection,
            "status": "incomplete",
            "usage": null,
            "usageKnown": false,
        }));
        let outcome = self.evaluate_one(cwd, request, images).await;
        match outcome {
            Ok(verdict) => {
                self.receipts[index] = json!({
                    "attempt": index + 1,
                    "status": "completed",
                    "provider": verdict["provider"],
                    "modelId": verdict["modelId"],
                    "api": verdict["api"],
                    "usage": verdict["usage"],
                    "usageKnown": !verdict["usage"].is_null(),
                });
                serde_json::to_string(&verdict)
                    .map_err(|_| "PI_JUDGE_RESPONSE: could not encode verdict".to_string())
            }
            Err(error) => {
                let error = public_error(error);
                self.receipts[index]["status"] = json!("failed");
                self.receipts[index]["error"] = json!(error);
                Err(error)
            }
        }
    }

    async fn evaluate_one(
        &mut self,
        cwd: &Path,
        request: JudgmentRequest,
        images: images::Sources,
    ) -> Result<Value> {
        let judge = self.bound_judge(cwd).await?;
        judge.check_image_support(!images.is_empty())?;
        self.check_image_reads(images.path_count())?;
        let request = self.attach_images(request, images).await?;
        judge.evaluate_protected(request, self.protect).await
    }

    // Resolve once per invocation, not once per batch item. Cloning a Judge
    // shares the existing provider, never credentials or privacy with a guest.
    async fn bound_judge(&mut self, cwd: &Path) -> Result<Judge> {
        let owner = AgentCx::for_current_or_request();
        owner
            .checkpoint()
            .map_err(|_| Error::tool("judge", "PI_JUDGE_CANCELLED"))?;
        if !owner.capabilities().io || !owner.capabilities().time {
            return Err(Error::tool("judge", "PI_JUDGE_PERMISSION"));
        }
        if self.judge.is_none() {
            if !owner.capabilities().spawn {
                return Err(Error::tool("judge", "PI_JUDGE_PERMISSION"));
            }
            // Credential/configuration resolution may use disk or a configured
            // key command. Do not occupy the executor or pass it the payload.
            // Dropping the wait may finish local resolution, never generation.
            let cwd = cwd.to_path_buf();
            let selection = self.selection.clone().ok_or_else(binding_error)?;
            let resolver_owner = owner.clone();
            let judge = asupersync::runtime::spawn_blocking(move || {
                let _current = resolver_owner.cx().clone().set_current_restricted();
                resolver_owner.checkpoint().map_err(|_| binding_error())?;
                resolve(&cwd, &selection)
            })
            .await?;
            owner
                .checkpoint()
                .map_err(|_| Error::tool("judge", "PI_JUDGE_CANCELLED"))?;
            self.judge = Some(judge);
        }
        self.judge.clone().ok_or_else(binding_error)
    }

    /// Keep receipts outside guest stdout. A cell may discard a verdict or
    /// catch its error; neither should conceal the auxiliary request. Failed
    /// and cancelled calls have unknown usage, never an invented zero bill.
    pub(super) fn finish(&self, outcome: Result<ToolOutput>) -> Result<ToolOutput> {
        let tool_receipts = self.native_receipts.snapshot();
        if self.receipts.is_empty() && tool_receipts.is_empty() {
            return outcome;
        }
        let receipts = json!({"schema":"pi.eval.judgments.v1", "attempts":self.receipts});
        let has_tool_receipts = !tool_receipts.is_empty();
        let tool_receipts_json = json!({"schema":"pi.eval.tool_calls.v1", "calls":tool_receipts});
        match outcome {
            Ok(mut output) => {
                let details = output.details.get_or_insert_with(|| json!({}));
                let details = details.as_object_mut().ok_or_else(|| {
                    Error::tool(
                        "eval",
                        "EVAL_JUDGE_RECEIPT: result details are not an object",
                    )
                })?;
                if !self.receipts.is_empty() {
                    details.insert("judgments".into(), receipts);
                }
                if has_tool_receipts {
                    details.insert("toolCalls".into(), tool_receipts_json);
                }
                Ok(output)
            }
            Err(error) => {
                let mut message = error.to_string();
                if !self.receipts.is_empty() {
                    message.push_str(&format!("; EVAL_JUDGMENTS: {receipts}"));
                }
                if has_tool_receipts {
                    let _ = write!(message, "; EVAL_TOOL_CALLS: {tool_receipts_json}");
                }
                Err(Error::tool("eval", message))
            }
        }
    }
}

// Foreign callback/provider/configuration errors are not authority to echo
// request state, prompt fragments, authentication headers or command output.
fn public_error(error: Error) -> String {
    let text = error.to_string();
    for code in [
        "PI_SECRET_BLOCK",
        "PI_AUXILIARY_INPUT_LIMIT",
        "PI_AUXILIARY_KEY_COLLISION",
        "PI_JUDGE_INPUT",
        "PI_JUDGE_BINDING",
        "PI_JUDGE_PRIVACY",
        "PI_JUDGE_PERMISSION",
        "PI_JUDGE_CANCELLED",
        "PI_JUDGE_TIMEOUT",
        "PI_JUDGE_RESPONSE",
        "PI_JUDGE_PROVIDER",
        "PI_JUDGE_IMAGE_UNSUPPORTED",
        "PI_JUDGE_IMAGE_INPUT",
        "PI_JUDGE_IMAGE_LIMIT",
        "PI_JUDGE_IMAGE_READ",
        "PI_JUDGE_IMAGE_HOST",
        "PI_JUDGE_IMAGE_CALL_LIMIT",
    ] {
        if text.contains(code) {
            return format!("{code}: judgment failed; no verdict");
        }
    }
    "PI_JUDGE_FAILED: judgment failed; no verdict".into()
}

#[cfg(test)]
mod tests;
