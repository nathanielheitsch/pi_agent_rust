//! Advanced CLI argument parsing edge cases tests.
//!
//! Maintained coverage for native options, @file references, positional argv,
//! literal delimiter tokens, and rejection of unrecognized root options.

use std::fs;
use tempfile::TempDir;

use clap::Parser;
use pi::cli::{self, Cli};

fn reject(args: &[&str], option: &str) {
    let error = cli::parse_args(args.iter().map(|arg| (*arg).to_string()).collect())
        .expect_err("unrecognized option must fail");
    let message = error.to_string();
    let expected = option.split('=').next().unwrap_or(option);
    assert!(
        message.contains("unexpected argument") && message.contains(expected),
        "{message}"
    );
}

#[test]
fn test_quoted_arguments_with_spaces() {
    let cli = Cli::try_parse_from([
        "pi",
        "--provider",
        "custom provider",
        "hello world",
        "another message",
    ])
    .unwrap();
    assert_eq!(cli.provider.as_deref(), Some("custom provider"));
    assert_eq!(cli.message_args(), ["hello world", "another message"]);
}

#[test]
fn test_nested_quotes() {
    let cli = Cli::try_parse_from([
        "pi",
        "--system-prompt",
        r#"You are a "helpful" assistant"#,
        r#"Process the file "data.txt""#,
    ])
    .unwrap();
    assert_eq!(
        cli.system_prompt.as_deref(),
        Some(r#"You are a "helpful" assistant"#)
    );
    assert_eq!(cli.message_args(), [r#"Process the file "data.txt""#]);
}

#[test]
fn test_escaped_quotes() {
    let cli = Cli::try_parse_from([
        "pi",
        "--system-prompt",
        r#"Say \"hello\" to the user"#,
        r#"The file is \"important.txt\""#,
    ])
    .unwrap();
    assert_eq!(
        cli.system_prompt.as_deref(),
        Some(r#"Say \"hello\" to the user"#)
    );
    assert_eq!(cli.message_args(), [r#"The file is \"important.txt\""#]);
}

#[test]
fn test_environment_variable_expansion() {
    let cli = Cli::try_parse_from([
        "pi",
        "--provider",
        r"${TEST_PROVIDER}",
        "--model",
        "$TEST_MODEL",
        r"Check ${TEST_PATH}/file.txt",
    ])
    .unwrap();
    assert_eq!(cli.provider.as_deref(), Some(r"${TEST_PROVIDER}"));
    assert_eq!(cli.model.as_deref(), Some("$TEST_MODEL"));
    assert_eq!(cli.message_args(), [r"Check ${TEST_PATH}/file.txt"]);
}

#[test]
fn test_file_reference_edge_cases() -> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new()?;
    let simple = dir.path().join("simple.txt");
    let spaced = dir.path().join("file with spaces.txt");
    let nested_dir = dir.path().join("nested");
    fs::create_dir(&nested_dir)?;
    let nested = nested_dir.join("deep.txt");
    for file in [&simple, &spaced, &nested] {
        fs::write(file, "content")?;
    }
    let argv = [
        format!("@{}", simple.display()),
        format!("@{}", spaced.display()),
        format!("@{}", nested.display()),
    ];
    let cli = Cli::try_parse_from([
        "pi",
        argv[0].as_str(),
        argv[1].as_str(),
        argv[2].as_str(),
        "analyze these",
    ])
    .unwrap();
    let expected = [
        simple.to_string_lossy().into_owned(),
        spaced.to_string_lossy().into_owned(),
        nested.to_string_lossy().into_owned(),
    ];
    assert_eq!(
        cli.file_args(),
        expected.iter().map(String::as_str).collect::<Vec<_>>()
    );
    assert_eq!(cli.message_args(), ["analyze these"]);
    Ok(())
}

#[test]
fn test_nonexistent_file_references() {
    let cli = Cli::try_parse_from([
        "pi",
        "@/nonexistent/file.txt",
        "@missing.txt",
        "process anyway",
    ])
    .unwrap();
    assert_eq!(cli.file_args(), ["/nonexistent/file.txt", "missing.txt"]);
    assert_eq!(cli.message_args(), ["process anyway"]);
}

#[test]
fn test_positional_precedence() {
    let cli =
        Cli::try_parse_from(["pi", "--model", "claude", "--verbose", "hello", "world"]).unwrap();
    assert_eq!(cli.model.as_deref(), Some("claude"));
    assert!(cli.verbose);
    assert_eq!(cli.message_args(), ["hello", "world"]);
    let interleaved = Cli::try_parse_from([
        "pi",
        "first",
        "--model",
        "claude",
        "second",
        "--verbose",
        "third",
    ])
    .unwrap();
    assert_eq!(interleaved.model.as_deref(), Some("claude"));
    assert!(interleaved.verbose);
    assert_eq!(interleaved.message_args(), ["first", "second", "third"]);
}

#[test]
fn test_double_dash_separator() {
    let cli = Cli::try_parse_from([
        "pi",
        "--model",
        "claude",
        "--",
        "--not-a-flag",
        "regular",
        "args",
    ])
    .unwrap();
    assert_eq!(cli.model.as_deref(), Some("claude"));
    assert_eq!(cli.message_args(), ["--not-a-flag", "regular", "args"]);
}

#[test]
fn test_extension_flags_edge_cases() {
    for option in [
        "--debug-level=high",
        "--dry-run",
        "--output-dir",
        "--flag-with-dashes",
    ] {
        reject(&["pi", option], option);
    }
}

#[test]
fn test_complex_mixed_scenarios() -> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new()?;
    let file = dir.path().join("test.txt");
    fs::write(&file, "content")?;
    let file_arg = format!("@{}", file.display());
    let cli = Cli::try_parse_from([
        "pi",
        "--model=claude-opus",
        file_arg.as_str(),
        "Analyze this file",
        "--",
        "--not-parsed-as-option",
    ])
    .unwrap();
    assert_eq!(cli.model.as_deref(), Some("claude-opus"));
    assert_eq!(cli.file_args().len(), 1);
    assert!(cli.file_args()[0].ends_with("test.txt"));
    assert_eq!(
        cli.message_args(),
        ["Analyze this file", "--not-parsed-as-option"]
    );
    Ok(())
}

#[test]
fn test_unicode_and_special_chars() {
    let cli = Cli::try_parse_from([
        "pi",
        "--system-prompt",
        "Respond in 中文 and emoji 🚀",
        "café-naïve",
        "Message with émojis 🎉 and ñice chars",
    ])
    .unwrap();
    assert_eq!(
        cli.system_prompt.as_deref(),
        Some("Respond in 中文 and emoji 🚀")
    );
    assert_eq!(
        cli.message_args(),
        ["café-naïve", "Message with émojis 🎉 and ñice chars"]
    );
}

#[test]
fn test_long_arguments() {
    let value = "x".repeat(10_000);
    let message = "word ".repeat(1_000);
    let cli =
        Cli::try_parse_from(["pi", "--system-prompt", value.as_str(), message.trim()]).unwrap();
    assert_eq!(cli.system_prompt.as_ref().map(String::len), Some(10_000));
    assert_eq!(cli.message_args(), [message.trim()]);
}

#[test]
fn test_repeated_extension_flags_are_rejected() {
    let error = Cli::try_parse_from([
        "pi",
        "--extension",
        "first",
        "--extension",
        "second",
        "message",
    ])
    .expect_err("retired extension arguments must be rejected by clap");
    assert_eq!(error.kind(), clap::error::ErrorKind::UnknownArgument);

    let cli = Cli::parse_from(["pi", "message"]);
    assert_eq!(cli.message_args(), ["message"]);
}

#[test]
fn test_flag_aliases() {
    let cli =
        Cli::try_parse_from(["pi", "-v", "--model", "claude", "--verbose", "message"]).unwrap();
    assert!(cli.version && cli.verbose);
    assert_eq!(cli.model.as_deref(), Some("claude"));
    assert_eq!(cli.message_args(), ["message"]);
}

#[test]
fn test_empty_string_arguments() {
    let cli = Cli::try_parse_from(["pi", "--system-prompt", "", "", "real message"]).unwrap();
    assert_eq!(cli.system_prompt.as_deref(), Some(""));
    assert_eq!(cli.message_args(), ["", "real message"]);
    reject(&["pi", "--custom-flag", ""], "--custom-flag");
}

#[test]
fn test_numeric_arguments() {
    let cli = Cli::try_parse_from([
        "pi",
        "--max-tool-iterations",
        "1000",
        "--",
        "-42",
        "Process -1 items",
        "-999",
    ])
    .unwrap();
    assert_eq!(cli.max_tool_iterations, Some(1000));
    assert_eq!(cli.message_args(), ["-42", "Process -1 items", "-999"]);
}

#[test]
fn test_special_characters_in_flags() {
    reject(&["pi", "--debug_mode", "true"], "--debug_mode");
    reject(
        &["pi", "--config-file", "./path/to/file.json"],
        "--config-file",
    );
    reject(
        &["pi", "--url=https://example.com:8080/path?param=value"],
        "--url",
    );
}

#[test]
fn test_whitespace_handling() {
    let cli = Cli::try_parse_from([
        "pi",
        "--system-prompt",
        "  leading and trailing spaces  ",
        "   message   with   spaces   ",
        "\t\ttab\tdelimited\t\t",
    ])
    .unwrap();
    assert_eq!(
        cli.system_prompt.as_deref(),
        Some("  leading and trailing spaces  ")
    );
    assert_eq!(
        cli.message_args(),
        ["   message   with   spaces   ", "\t\ttab\tdelimited\t\t"]
    );
}

#[test]
fn test_shell_metacharacters() {
    let cli = Cli::try_parse_from([
        "pi",
        "echo $HOME && ls -la | grep test",
        "*.rs",
        "input | output",
        "Process files: *.txt $(date) `pwd`",
    ])
    .unwrap();
    assert_eq!(
        cli.message_args(),
        [
            "echo $HOME && ls -la | grep test",
            "*.rs",
            "input | output",
            "Process files: *.txt $(date) `pwd`"
        ]
    );
}

#[test]
fn test_multiple_file_references() -> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new()?;
    let files = ["file1.txt", "file2.txt", "file3.txt"].map(|name| dir.path().join(name));
    for file in &files {
        fs::write(file, "content")?;
    }
    let refs = files
        .iter()
        .map(|file| format!("@{}", file.display()))
        .collect::<Vec<_>>();
    let mut argv = vec!["pi", "--model", "claude"];
    argv.extend(refs.iter().map(String::as_str));
    argv.extend(["analyze", "these files"]);
    let cli = Cli::try_parse_from(argv).unwrap();
    let expected = files
        .iter()
        .map(|file| file.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    assert_eq!(
        cli.file_args(),
        expected.iter().map(String::as_str).collect::<Vec<_>>()
    );
    assert_eq!(cli.model.as_deref(), Some("claude"));
    assert_eq!(cli.message_args(), ["analyze", "these files"]);
    Ok(())
}

#[test]
fn test_equals_in_values() {
    let cli = Cli::try_parse_from(["pi", "--system-prompt=a=b=c", "x=y=z"]).unwrap();
    assert_eq!(cli.system_prompt.as_deref(), Some("a=b=c"));
    assert_eq!(cli.message_args(), ["x=y=z"]);
}

#[test]
fn test_single_character_values() {
    let cli = Cli::try_parse_from(["pi", "--model", "x", "y"]).unwrap();
    assert_eq!(cli.model.as_deref(), Some("x"));
    assert_eq!(cli.message_args(), ["y"]);
}

#[test]
fn test_dash_boundary_cases() {
    let cli = Cli::try_parse_from(["pi", "--", "-", "--", "---"]).unwrap();
    assert_eq!(cli.message_args(), ["-", "--", "---"]);
    reject(&["pi", "--not-native"], "--not-native");
}

#[test]
fn test_numeric_flag_names() {
    reject(&["pi", "--123"], "--123");
    reject(&["pi", "--42flag"], "--42flag");
    reject(&["pi", "--flag99"], "--flag99");
}

#[test]
fn test_extreme_flag_name_lengths() {
    let short = format!("--{}", "a");
    let long = format!("--{}", "a".repeat(100));
    reject(&["pi", short.as_str()], short.as_str());
    reject(&["pi", long.as_str()], long.as_str());
}

#[test]
fn test_mixed_quote_types() {
    let cli = Cli::try_parse_from([
        "pi",
        "--system-prompt",
        r#"Say 'hello' and "goodbye""#,
        r#"'quoted' and "double" and `backtick`"#,
        r#"Handle 'nested "quotes" inside' strings"#,
    ])
    .unwrap();
    assert_eq!(
        cli.system_prompt.as_deref(),
        Some(r#"Say 'hello' and "goodbye""#)
    );
    assert_eq!(
        cli.message_args(),
        [
            r#"'quoted' and "double" and `backtick`"#,
            r#"Handle 'nested "quotes" inside' strings"#
        ]
    );
}

#[test]
fn test_json_in_arguments() {
    let json = r#"{"name":"test","values":[1,2,3],"nested":{"key":"value"}}"#;
    let cli = Cli::try_parse_from(["pi", "--system-prompt", json, "Parse this JSON"]).unwrap();
    assert_eq!(cli.system_prompt.as_deref(), Some(json));
    assert_eq!(cli.message_args(), ["Parse this JSON"]);
}

#[test]
fn test_flag_collision_scenarios() {
    let cli = Cli::try_parse_from(["pi", "--verbose", "--model", "claude", "message"]).unwrap();
    assert!(cli.verbose);
    assert_eq!(cli.model.as_deref(), Some("claude"));
    reject(&["pi", "--custom-verbose"], "--custom-verbose");
    reject(&["pi", "--model-version"], "--model-version");
}

#[test]
fn test_pathological_inputs() {
    assert!(Cli::try_parse_from(["pi", "--=value"]).is_err());
    assert!(Cli::try_parse_from(["pi", "--", "", "   ", "\n\t\r"]).is_ok());
}

#[test]
fn test_file_reference_path_edge_cases() -> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new()?;
    let nested = dir.path().join("nested").join("deep");
    fs::create_dir_all(&nested)?;
    let dots = nested.join("..").join("file.txt");
    let absolute = dir.path().join("absolute.txt");
    fs::write(&absolute, "content")?;
    let dots_arg = format!("@{}", dots.display());
    let absolute_arg = format!("@{}", absolute.display());
    let cli = Cli::try_parse_from([
        "pi",
        dots_arg.as_str(),
        absolute_arg.as_str(),
        "@./relative.txt",
        "@~/home/file.txt",
        "analyze",
    ])
    .unwrap();
    let files = cli.file_args();
    assert_eq!(files.len(), 4);
    assert!(files.iter().any(|file| file.contains("..")));
    assert!(files.iter().any(|file| file.contains("absolute.txt")));
    assert!(files.iter().any(|file| file.contains("./relative.txt")));
    assert!(files.iter().any(|file| file.contains("~/home/file.txt")));
    Ok(())
}

#[test]
fn test_extension_flag_precedence() {
    reject(
        &[
            "pi", "--debug", "level1", "--model", "claude", "--debug", "level2",
        ],
        "--debug",
    );
    let cli = Cli::try_parse_from(["pi", "--model", "claude", "--verbose"]).unwrap();
    assert_eq!(cli.model.as_deref(), Some("claude"));
    assert!(cli.verbose);
}

#[test]
fn test_boolean_flag_variations() {
    let cli = Cli::try_parse_from(["pi", "--print", "--no-tools", "message"]).unwrap();
    assert!(cli.print && cli.no_tools);
    reject(&["pi", "--no-extensions"], "--no-extensions");
    reject(&["pi", "--disable-cache=false"], "--disable-cache");
}

#[test]
fn test_complex_file_flag_interleaving() -> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new()?;
    let files = [dir.path().join("input1.txt"), dir.path().join("input2.txt")];
    for file in &files {
        fs::write(file, "content")?;
    }
    let first = format!("@{}", files[0].display());
    let second = format!("@{}", files[1].display());
    let cli = Cli::try_parse_from([
        "pi",
        "--model",
        "claude",
        first.as_str(),
        second.as_str(),
        "@nonexistent.txt",
        "--verbose",
        "Analyze both files",
    ])
    .unwrap();
    let expected = [
        files[0].to_string_lossy().into_owned(),
        files[1].to_string_lossy().into_owned(),
        "nonexistent.txt".to_string(),
    ];
    assert_eq!(
        cli.file_args(),
        expected.iter().map(String::as_str).collect::<Vec<_>>()
    );
    assert_eq!(cli.model.as_deref(), Some("claude"));
    assert!(cli.verbose);
    assert_eq!(cli.message_args(), ["Analyze both files"]);
    Ok(())
}

#[test]
fn test_unusual_flag_characters() {
    for option in [
        "--flag.with.dots",
        "--flag:with:colons",
        "--flag/with/slashes",
        "--CamelCaseFlag",
        "--flag@with@ats",
    ] {
        reject(&["pi", option], option);
    }
}

#[test]
fn test_massive_argument_list() {
    let messages = (0..100).map(|i| format!("value{i}")).collect::<Vec<_>>();
    let mut argv = vec!["pi", "--model", "claude"];
    argv.extend(messages.iter().map(String::as_str));
    let cli = Cli::try_parse_from(argv).unwrap();
    assert_eq!(cli.model.as_deref(), Some("claude"));
    assert_eq!(cli.message_args().len(), 100);
    assert_eq!(cli.message_args()[99], "value99");
}

#[test]
fn test_flag_value_detection_edge_cases() {
    let cli = Cli::try_parse_from([
        "pi",
        "--print",
        "--",
        "--flag-with-dash-value",
        "--not-a-value",
        "--flag-with-equals=--also-not-flag",
        "--last-flag",
    ])
    .unwrap();
    assert!(cli.print);
    assert_eq!(
        cli.message_args(),
        [
            "--flag-with-dash-value",
            "--not-a-value",
            "--flag-with-equals=--also-not-flag",
            "--last-flag"
        ]
    );
}

#[test]
fn test_mixed_short_long_flags() {
    let cli = Cli::try_parse_from(["pi", "-v", "--model", "claude", "message"]).unwrap();
    assert!(cli.version);
    assert_eq!(cli.model.as_deref(), Some("claude"));
    assert_eq!(cli.message_args(), ["message"]);
    let error =
        Cli::try_parse_from(["pi", "-e", "gpt"]).expect_err("retired -e alias must be rejected");
    assert_eq!(error.kind(), clap::error::ErrorKind::UnknownArgument);
    reject(&["pi", "--verbose-level", "high"], "--verbose-level");
}

#[test]
fn test_binary_data_arguments() {
    let binary = "\x00\x01\x02\x03";
    let ansi = "Message with \x1b[31mANSI\x1b[0m codes";
    let cli = Cli::try_parse_from(["pi", binary, ansi]).unwrap();
    assert_eq!(cli.message_args(), [binary, ansi]);
}

#[test]
fn test_comprehensive_flag_ordering_scenarios() {
    let cli = Cli::try_parse_from([
        "pi",
        "--model",
        "claude",
        "--verbose",
        "@file1.txt",
        "first message",
        "second message",
    ])
    .unwrap();
    assert_eq!(cli.model.as_deref(), Some("claude"));
    assert!(cli.verbose);
    assert_eq!(cli.file_args(), ["file1.txt"]);
    assert_eq!(cli.message_args(), ["first message", "second message"]);
    reject(&["pi", "--ext-before", "before_value"], "--ext-before");
}
