//! CLI contract tests: native options and literal delimiter arguments are accepted,
//! while unregistered root options are rejected rather than forwarded to extensions.

use clap::Parser;
use pi::cli::Cli;

#[test]
fn native_options_and_subcommands_remain_supported() {
    let cli = Cli::try_parse_from([
        "pi",
        "--model",
        "claude-sonnet-4",
        "--print",
        "--thinking",
        "medium",
        "hello",
    ])
    .expect("native options should parse");
    assert_eq!(cli.model.as_deref(), Some("claude-sonnet-4"));
    assert!(cli.print);
    assert_eq!(cli.thinking.as_deref(), Some("medium"));
    assert_eq!(cli.message_args(), ["hello"]);
    let subcommand = Cli::try_parse_from(["pi", "doctor"]).expect("native subcommand should parse");
    assert!(matches!(
        subcommand.command,
        Some(pi::cli::Commands::Doctor { .. })
    ));
}

#[test]
fn delimiter_keeps_option_looking_values_literal() {
    let cli = Cli::try_parse_from(["pi", "--print", "--", "--not-a-native-option", "message"])
        .expect("arguments after -- are positional");
    assert!(cli.print);
    assert_eq!(cli.message_args(), ["--not-a-native-option", "message"]);
}

#[test]
fn unknown_root_options_are_rejected_with_clap_error() {
    for option in ["--custom-flag", "--unknown-flag=value", "--ext-debug"] {
        let error = Cli::try_parse_from(["pi", option]).expect_err("unknown option must fail");
        let message = error.to_string();
        assert!(
            message.contains("unexpected argument")
                && message.contains(option.split('=').next().unwrap()),
            "expected a named unknown-option error for {option}, got: {message}"
        );
    }
}
