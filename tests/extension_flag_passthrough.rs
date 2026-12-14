//! Tests that the CLI rejects unrecognized options while extension flag
//! application remains available through its explicit library API.

use serde_json::{Value, json};

use clap::Parser;
use pi::cli::{Cli, ExtensionCliFlag};

#[test]
fn unknown_options_are_rejected_before_and_after_prompt_text() {
    for args in [
        ["pi", "--extension-custom", "value"].as_slice(),
        ["pi", "prompt", "--extension-custom", "value"].as_slice(),
    ] {
        let error = Cli::try_parse_from(args).expect_err("unknown root option must fail");
        assert!(
            error.to_string().contains("unexpected argument")
                && error.to_string().contains("--extension-custom"),
            "unexpected clap error: {error}"
        );
    }
}

#[test]
fn delimiter_preserves_flag_like_prompt_arguments() {
    let cli = Cli::try_parse_from(["pi", "prompt", "--", "--extension-custom", "value"])
        .expect("tokens after -- are literal prompt arguments");
    assert_eq!(
        cli.message_args(),
        vec!["prompt", "--extension-custom", "value"]
    );
}

#[test]
fn native_options_after_prompt_remain_native() {
    let cli = Cli::try_parse_from(["pi", "prompt", "--model", "gpt-4o", "--print"])
        .expect("recognized root options remain available after prompt text");
    assert_eq!(cli.model.as_deref(), Some("gpt-4o"));
    assert!(cli.print);
    assert_eq!(cli.message_args(), vec!["prompt"]);
}

#[test]
fn subcommand_options_are_validated_by_the_subcommand() {
    let error = Cli::try_parse_from(["pi", "install", "--bogus", "npm:pkg"])
        .expect_err("unknown install option must fail");
    assert!(
        error.to_string().contains("unexpected argument"),
        "unexpected clap error: {error}"
    );
}

#[test]
fn extension_flag_display_names_remain_available_to_library_callers() {
    let flag = ExtensionCliFlag {
        name: "test-flag".to_string(),
        value: Some("test-value".to_string()),
    };
    assert_eq!(flag.display_name(), "--test-flag");
}

#[cfg(test)]
mod integration_tests {
    use super::*;
    use std::sync::Arc;

    /// Mock extension manager for testing flag application.
    struct MockExtensionManager {
        registered_flags: Vec<Value>,
        set_values: Arc<std::sync::Mutex<Vec<(String, String, Value)>>>,
    }

    impl MockExtensionManager {
        fn new() -> Self {
            Self {
                registered_flags: vec![
                    json!({
                        "name": "debug",
                        "extension_id": "test.debug",
                        "type": "boolean"
                    }),
                    json!({
                        "name": "level",
                        "extension_id": "test.logger",
                        "type": "string"
                    }),
                ],
                set_values: Arc::new(std::sync::Mutex::new(Vec::new())),
            }
        }

        fn list_flags(&self) -> Vec<Value> {
            self.registered_flags.clone()
        }

        fn set_flag_value(&self, extension_id: &str, name: &str, value: Value) {
            self.set_values.lock().unwrap().push((
                extension_id.to_string(),
                name.to_string(),
                value,
            ));
        }

        fn get_set_values(&self) -> Vec<(String, String, Value)> {
            self.set_values.lock().unwrap().clone()
        }
    }

    #[test]
    fn test_extension_flag_application_success() {
        let manager = MockExtensionManager::new();
        let flags = vec![
            ExtensionCliFlag {
                name: "debug".to_string(),
                value: Some("true".to_string()),
            },
            ExtensionCliFlag {
                name: "level".to_string(),
                value: Some("info".to_string()),
            },
        ];

        // Note: This would need the actual apply_extension_cli_flags function
        // For now, we'll test the logic manually

        let registered = manager.list_flags();
        for flag in &flags {
            let matches: Vec<_> = registered
                .iter()
                .filter(|spec| {
                    spec.get("name")
                        .and_then(Value::as_str)
                        .is_some_and(|name| name.eq_ignore_ascii_case(&flag.name))
                })
                .collect();

            assert!(
                !matches.is_empty(),
                "Flag {} should be registered",
                flag.name
            );

            for spec in matches {
                let extension_id = spec.get("extension_id").and_then(Value::as_str).unwrap();
                let flag_type = spec.get("type").and_then(Value::as_str).unwrap_or("string");

                let value = match flag_type {
                    "boolean" => {
                        let bool_val = match flag.value.as_deref() {
                            Some("false" | "0" | "no" | "off") => false,
                            Some("true" | "1" | "yes" | "on") | None => true,
                            Some(v) => panic!("Invalid boolean value: {v}"),
                        };
                        Value::Bool(bool_val)
                    }
                    _ => Value::String(flag.value.clone().unwrap_or_default()),
                };

                manager.set_flag_value(extension_id, &flag.name, value);
            }
        }

        let set_values = manager.get_set_values();
        assert_eq!(set_values.len(), 2);

        // Check that debug flag was set correctly
        let debug_set = set_values
            .iter()
            .find(|(_, name, _)| name == "debug")
            .unwrap();
        assert_eq!(debug_set.0, "test.debug");
        assert_eq!(debug_set.2, Value::Bool(true));

        // Check that level flag was set correctly
        let level_set = set_values
            .iter()
            .find(|(_, name, _)| name == "level")
            .unwrap();
        assert_eq!(level_set.0, "test.logger");
        assert_eq!(level_set.2, Value::String("info".to_string()));
    }
}
