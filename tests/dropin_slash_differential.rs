//! Offline Rust slash-command checks. The Cargo target keeps its historical name
//! for test selection; it does not run or certify a second implementation.
#![forbid(unsafe_code)]

#[path = "dropin_slash_differential/mod.rs"]
mod dropin_slash_differential;
use dropin_slash_differential::canonicalize_response;
use serde_json::json;

#[cfg(feature = "tui")]
mod slash {
    use super::dropin_slash_differential::{Observation, observation};
    use pi::interactive::SlashCommand;
    use serde_json::json;

    #[test]
    fn test_slash_command_parsing() {
        for (aliases, expected) in [
            ("/help /h /?", SlashCommand::Help),
            ("/clear /cls", SlashCommand::Clear),
            ("/model /m", SlashCommand::Model),
            ("/thinking /think /t", SlashCommand::Thinking),
            ("/exit /quit /q", SlashCommand::Exit),
            ("/session /info", SlashCommand::Session),
            ("/tree", SlashCommand::Tree),
            ("/compact", SlashCommand::Compact),
            ("/theme", SlashCommand::Theme),
            ("/history /hist", SlashCommand::History),
        ] {
            for alias in aliases.split_whitespace() {
                assert_eq!(SlashCommand::parse(alias), Some((expected, "")), "{alias}");
            }
        }
        assert_eq!(
            SlashCommand::parse("  /T  medium  "),
            Some((SlashCommand::Thinking, "medium"))
        );
    }

    #[test]
    fn rpc_mapping_covers_supported_slash_commands() {
        for (aliases, expected) in [
            ("/help /h /?", "get_state get_commands"),
            ("/clear /cls", "new_session"),
            ("/model /m", "get_available_models"),
            ("/thinking /think /t", "get_state"),
            ("/session /info", "get_state get_session_stats"),
            ("/tree", "get_fork_messages"),
        ] {
            let steps = Observation::Rpc(
                expected
                    .split_whitespace()
                    .map(|kind| json!({"type": kind}))
                    .collect(),
            );
            for alias in aliases.split_whitespace() {
                assert_eq!(observation(alias), steps, "{alias}");
            }
        }
    }

    #[test]
    fn thinking_updates_include_the_requested_level_before_reading_state() {
        for (input, level) in [
            ("/thinking off", "off"),
            ("/think high", "high"),
            ("/t medium", "medium"),
        ] {
            assert_eq!(
                observation(input),
                Observation::Rpc(vec![
                    json!({"type": "set_thinking_level", "level": level}),
                    json!({"type": "get_state"}),
                ])
            );
        }
    }

    #[test]
    fn test_slash_command_scenarios_have_observability_policy() {
        for input in ["/theme", "/history", "/hist", "/model custom"] {
            assert_eq!(observation(input), Observation::Interactive, "{input}");
        }
        for input in ["/exit", "/quit", "/q"] {
            assert_eq!(observation(input), Observation::ExitsProcess, "{input}");
        }
        for input in ["/compact", "/compact notes", "hello world", "test message"] {
            assert_eq!(observation(input), Observation::RequiresModel, "{input}");
        }
    }

    #[test]
    fn test_invalid_slash_command_handling() {
        for input in ["/nonexistent", "/", "/unknown"] {
            assert_eq!(SlashCommand::parse(input), None);
            assert_eq!(observation(input), Observation::UnknownCommand);
        }
        for input in ["/thinking invalid_level", "/t high extra"] {
            assert_eq!(observation(input), Observation::InvalidLevel);
        }
    }
}

#[test]
fn test_response_canonicalization() {
    let mut response = json!({
        "status": "success", "timestamp": "now", "id": "req", "duration": 150,
        "runner": "rust", "path": concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"),
        "data": {
            "message": "Command executed", "nested_timestamp": "then", "tokens": 42,
            "sessionFile": "session.jsonl", "autoRetryEnabled": true, "durabilityMode": "fsync",
            "pendingMessageCount": 3, "persistenceStatus": {"event": "backlog"},
            "uxEventMarkers": [{"event": "backlog"}]
        }
    });
    canonicalize_response(&mut response);
    assert_eq!(
        response,
        json!({"status": "success", "path": "Cargo.toml",
            "data": {"message": "Command executed", "tokens": 42}})
    );
}

#[test]
fn model_inventory_is_filtered_and_sorted_before_ids_are_removed() {
    let mut response = json!({
        "command": "get_available_models",
        "data": {"value": 42.0, "models": [
            {"provider": "other", "id": "unrelated"},
            {"providerId": "slash-differential-fixture", "modelId": "z"},
            {"provider": "slash-differential-fixture", "id": "a", "cost": {"input": 0.0}},
            {"provider_id": "other", "model_id": "credential-free-fixture"}
        ]}
    });
    canonicalize_response(&mut response);
    assert_eq!(
        response["data"],
        json!({"value": 42, "models": [
            {"provider_id": "other", "model_id": "credential-free-fixture"},
            {"provider": "slash-differential-fixture", "cost": {"input": 0}},
            {"providerId": "slash-differential-fixture", "modelId": "z"}
        ]})
    );
}

#[test]
fn normalization_preserves_fractional_and_large_numbers() {
    let mut values = json!([42.0, 0.5, 9_007_199_254_740_993_u64]);
    canonicalize_response(&mut values);
    let expected = json!([42, 0.5, 9_007_199_254_740_993_u64]);
    assert_eq!(values, expected);
}
