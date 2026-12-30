//! Offline helpers for the slash tests. These describe comparable RPC requests;
//! they never execute a command or treat a missing runner as a successful check.

use serde_json::{Value, json};

#[cfg(feature = "tui")]
#[derive(Debug, PartialEq, Eq)]
pub enum Observation {
    Rpc(Vec<Value>),
    Interactive,
    RequiresModel,
    ExitsProcess,
    InvalidLevel,
    UnknownCommand,
}

#[cfg(feature = "tui")]
pub fn observation(input: &str) -> Observation {
    use pi::interactive::SlashCommand;
    use pi::model::ThinkingLevel;

    let Some((command, args)) = SlashCommand::parse(input) else {
        return if input.trim_start().starts_with('/') {
            Observation::UnknownCommand
        } else {
            Observation::RequiresModel
        };
    };
    let state = || json!({"type": "get_state"});
    Observation::Rpc(match command {
        SlashCommand::Help => vec![state(), json!({"type": "get_commands"})],
        SlashCommand::Clear => vec![json!({"type": "new_session"})],
        SlashCommand::Model if args.is_empty() => vec![json!({"type": "get_available_models"})],
        SlashCommand::Thinking if args.is_empty() => vec![state()],
        SlashCommand::Thinking => {
            let Ok(level) = args.parse::<ThinkingLevel>() else {
                return Observation::InvalidLevel;
            };
            vec![
                json!({"type": "set_thinking_level", "level": level.to_string()}),
                state(),
            ]
        }
        SlashCommand::Session => vec![state(), json!({"type": "get_session_stats"})],
        SlashCommand::Tree => vec![json!({"type": "get_fork_messages"})],
        SlashCommand::Compact => return Observation::RequiresModel,
        SlashCommand::Exit => return Observation::ExitsProcess,
        _ => return Observation::Interactive,
    })
}

const PROVIDER_KEYS: [&str; 3] = ["provider", "providerId", "provider_id"];
const MODEL_KEYS: [&str; 4] = ["id", "model", "modelId", "model_id"];

fn model_inventory_sort_key(model: &Value) -> (&str, &str, &str) {
    let first = |keys: &[&str]| {
        keys.iter()
            .find_map(|key| model.get(*key).and_then(Value::as_str))
            .unwrap_or_default()
    };
    (first(&PROVIDER_KEYS), first(&MODEL_KEYS), first(&["name"]))
}

fn is_nondeterministic_response_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    lower.contains("timestamp")
        || matches!(
            lower.as_str(),
            "id" | "duration"
                | "runner"
                | "sessionfile"
                | "sessionid"
                | "sessionname"
                | "previoussessionfile"
                | "pendingmessagecount"
                | "persistencestatus"
                | "autoretryenabled"
                | "durabilitymode"
                | "uxeventmarkers"
        )
}

pub fn canonicalize_response(value: &mut Value) {
    const MAX_EXACT_F64_INTEGER: f64 = 9_007_199_254_740_991.0;

    match value {
        Value::Number(number) => {
            if let Some(float) = number.as_f64()
                && float.fract() == 0.0
                && float.abs() <= MAX_EXACT_F64_INTEGER
                && let Ok(integer) = format!("{float:.0}").parse::<i64>()
            {
                *value = json!(integer);
            }
        }
        Value::Object(object) => {
            object.retain(|key, _| !is_nondeterministic_response_key(key));
            // Select and sort before recursively removing transient IDs.
            if object.get("command").and_then(Value::as_str) == Some("get_available_models")
                && let Some(models) = object
                    .get_mut("data")
                    .and_then(|data| data.get_mut("models"))
                    .and_then(Value::as_array_mut)
            {
                models.retain(|model| {
                    let matches = |keys: &[&str], expected: &str| {
                        keys.iter()
                            .any(|key| model.get(*key).and_then(Value::as_str) == Some(expected))
                    };
                    matches(&PROVIDER_KEYS, "slash-differential-fixture")
                        || matches(&MODEL_KEYS, "credential-free-fixture")
                });
                models
                    .sort_by(|a, b| model_inventory_sort_key(a).cmp(&model_inventory_sort_key(b)));
            }
            if let Some(path) = object.get_mut("path")
                && let Some(path_str) = path.as_str()
                && let Ok(canonical) = std::path::Path::new(path_str).canonicalize()
                && let Some(file_name) = canonical.file_name().and_then(std::ffi::OsStr::to_str)
            {
                *path = json!(file_name);
            }
            object.values_mut().for_each(canonicalize_response);
        }
        Value::Array(array) => array.iter_mut().for_each(canonicalize_response),
        _ => {}
    }
}
