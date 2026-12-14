//! CLI argument parsing using Clap.

use clap::{CommandFactory, Parser, Subcommand, error::ErrorKind};
use std::collections::HashSet;
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtensionCliFlag {
    pub name: String,
    pub value: Option<String>,
}

impl ExtensionCliFlag {
    pub fn display_name(&self) -> String {
        format!("--{}", self.name)
    }
}

/// Parse executable argv, rejecting retired package commands before a prompt can
/// consume them as positional text.
pub fn parse_args(raw_args: Vec<String>) -> Result<Cli, clap::Error> {
    const RETIRED_COMMANDS: &[&str] = &[
        "install",
        "search",
        "info",
        "update",
        "update-index",
        "remove",
    ];

    if let Some(command) = raw_args.get(1).map(String::as_str)
        && RETIRED_COMMANDS.contains(&command)
    {
        return Err(Cli::command().error(
            ErrorKind::InvalidSubcommand,
            format!("unsupported command '{command}'"),
        ));
    }

    Cli::try_parse_from(raw_args)
}

fn reject_extension_doctor_categories(value: &str) -> Result<String, String> {
    if value.split(',').any(|category| {
        matches!(
            category.trim().to_ascii_lowercase().as_str(),
            "extensions" | "ext"
        )
    }) {
        return Err(
            "the executable `pi doctor` supports native categories only; extension preflight is not available"
                .to_string(),
        );
    }
    Ok(value.to_string())
}

fn recovery_entry_id(value: &str) -> Result<String, String> {
    if value.trim().is_empty() || value.len() > 1024 {
        return Err(
            "branch ID must be nonempty and at most 1024 UTF-8 bytes; use --root for a new path"
                .to_string(),
        );
    }
    Ok(value.to_string())
}

/// Pi - AI coding agent CLI
#[derive(Parser, Debug)]
#[allow(clippy::struct_excessive_bools)] // CLI flags are naturally boolean
#[command(name = "pi")]
#[command(version, about, long_about = None, disable_version_flag = true)]
#[command(after_help = "Examples:
  pi \"explain this code\"              Start new session with message
  pi @file.rs \"review this\"           Include file in context
  pi -c                                Continue previous session
  pi -r                                Resume from session picker
  pi -p \"what is 2+2\"                 Print mode (non-interactive)
  pi --model claude-opus-4 \"help\"     Use specific model
")]
pub struct Cli {
    // === Help & Version ===
    /// Print version information
    #[arg(short = 'v', long)]
    pub version: bool,

    // === Model Configuration ===
    /// LLM provider (e.g., anthropic, openai, google).
    /// Run --list-providers for canonical IDs + aliases.
    #[arg(long, env = "PI_PROVIDER")]
    pub provider: Option<String>,

    /// Model ID (e.g., claude-opus-4, gpt-4o)
    #[arg(long, env = "PI_MODEL")]
    pub model: Option<String>,

    /// API key (overrides environment variable)
    #[arg(long)]
    pub api_key: Option<String>,

    /// Model patterns for Ctrl+P cycling (comma-separated, supports globs)
    #[arg(long)]
    pub models: Option<String>,

    /// Model spec for the `smol` role (cheap/fast work, e.g. subagent fan-out).
    /// Format: provider/model with optional :thinking suffix (bd-cv653.3.1).
    #[arg(long, value_name = "PROVIDER/MODEL")]
    pub smol: Option<String>,

    /// Model spec for the `slow` role (deep reasoning).
    #[arg(long, value_name = "PROVIDER/MODEL")]
    pub slow: Option<String>,

    /// Model spec for the `plan` role (plan mode).
    #[arg(long, value_name = "PROVIDER/MODEL")]
    pub plan: Option<String>,

    /// Model spec for the `advisor` role (turn-review second model).
    #[arg(long, value_name = "PROVIDER/MODEL")]
    pub advisor: Option<String>,

    /// Plan with the initial model, then hand off to @smol after the first edit.
    #[arg(long, conflicts_with = "no_prewalk")]
    pub prewalk: bool,

    /// Prewalk destination: provider/model[:thinking] or an explicit @role.
    #[arg(long, value_name = "MODEL_OR_ROLE", conflicts_with = "no_prewalk")]
    pub prewalk_into: Option<String>,

    /// Disable prewalk for this launch, overriding prewalk.enabled in settings.
    #[arg(long, conflicts_with_all = ["prewalk", "prewalk_into"])]
    pub no_prewalk: bool,

    /// Start in plan mode: read-only planning until a plan is approved
    /// (bd-cv653.3.5).
    #[arg(long)]
    pub plan_mode: bool,

    /// Auto-approve submitted plans without review (unattended runs).
    #[arg(long)]
    pub plan_yolo: bool,

    /// Tool approval mode: always-ask (default), write, or yolo (bd-cv653.3.19).
    #[arg(long, value_parser = ["always-ask", "write", "yolo"])]
    pub approval_mode: Option<String>,

    /// Shorthand alias for --approval-mode yolo (bd-cv653.3.19).
    #[arg(long, alias = "auto-approve")]
    pub yolo: bool,

    /// HTTP request timeout in seconds for provider API calls.
    ///
    /// Bounds connect + request + first-response-header latency for each
    /// provider request. `0` disables the timeout entirely (unbounded).
    ///
    /// When unset, the default is provider-aware: 60s for cloud providers and
    /// 600s (10 minutes) for local providers (Ollama, LM Studio) where the
    /// first request can block while the model loads into memory. Raise this if
    /// a local model's cold start exceeds the default. Equivalent to the
    /// `PI_HTTP_REQUEST_TIMEOUT_SECS` env var and the `requestTimeoutSecs`
    /// setting. See pi_agent_rust#90.
    #[arg(long, value_name = "SECONDS", env = "PI_HTTP_REQUEST_TIMEOUT_SECS")]
    pub request_timeout: Option<u64>,

    // === Thinking/Reasoning ===
    /// Extended thinking level
    #[arg(long, value_parser = ["off", "minimal", "low", "medium", "high", "xhigh", "max"])]
    pub thinking: Option<String>,

    // === System Prompt ===
    /// Override system prompt
    #[arg(long)]
    pub system_prompt: Option<String>,

    /// Append to system prompt (text or file path)
    #[arg(long)]
    pub append_system_prompt: Option<String>,

    // === Session Management ===
    /// Continue previous session
    #[arg(short = 'c', long)]
    pub r#continue: bool,

    /// Select session from picker UI
    #[arg(short = 'r', long)]
    pub resume: bool,

    /// Use specific session file path
    #[arg(long)]
    pub session: Option<String>,

    /// Explicitly attach an existing --session to this workspace before resuming
    #[arg(
        long,
        value_name = "PATH",
        requires = "session",
        conflicts_with_all = [
            "no_session", "export", "acp", "list_models", "list_providers",
            "fetch_models"
        ]
    )]
    pub session_workdir: Option<PathBuf>,

    /// Directory for session storage/lookup
    #[arg(long)]
    pub session_dir: Option<String>,

    /// Don't save session (ephemeral)
    #[arg(long)]
    pub no_session: bool,

    /// Launch the FrankenTUI interactive stack (default when built with `ftui`).
    ///
    /// Conflicts with `--classic`: the two select opposite stacks, and until
    /// this conflict was declared, nothing read this flag at all — `--ftui`
    /// appeared to work only because it names the default, and
    /// `pi --classic --ftui` silently gave you classic.
    #[cfg(feature = "ftui")]
    #[arg(long, conflicts_with = "classic")]
    pub ftui: bool,

    /// Force the classic charmed_rust TUI stack instead of the default ftui stack.
    #[arg(long, aliases = ["classic-tui", "charmed", "bubbletea"])]
    pub classic: bool,

    /// With ftui: run inline (UI at the bottom, shell scrollback
    /// preserved) instead of the alternate screen.
    #[cfg(feature = "ftui")]
    #[arg(long)]
    pub inline: bool,

    /// Session durability mode: strict, balanced, or throughput
    #[arg(
        long,
        value_parser = ["strict", "balanced", "throughput"]
    )]
    pub session_durability: Option<String>,

    /// Skip startup migrations for legacy config/session/layout paths
    #[arg(long)]
    pub no_migrations: bool,

    /// Disable terminal mouse capture in the interactive TUI.
    ///
    /// Pi normally captures all mouse motion to enable in-app wheel scrolling.
    /// On Windows / CMD.exe / Windows Terminal that capture blocks the
    /// terminal-native click-to-select / right-click-paste / Shift-Insert
    /// behaviour, making it effectively impossible to copy out the OAuth
    /// authorization URL (which is ~600 characters). Setting this flag (or
    /// `disable_mouse_capture: true` in settings, or `PI_NO_MOUSE_CAPTURE=1`)
    /// turns the capture off so terminal-native copy/paste keeps working.
    /// In-app mouse wheel scrolling is sacrificed; users can still scroll
    /// with Page Up/Down or arrow keys.
    ///
    /// Note: the env-var path is intentionally read in `run_interactive`
    /// (not via `#[arg(env = "...")]` here) so the truthiness semantics
    /// stay "only `=1` is truthy", matching how `PI_HARDWARE_CURSOR`
    /// behaves and avoiding clap's bool-env ambiguity where `=0` /
    /// `=false` may otherwise set the flag to true.
    #[arg(long)]
    pub no_mouse_capture: bool,

    // === Mode & Output ===
    /// Output mode for print mode (text, json, rpc)
    #[arg(long, value_parser = ["text", "json", "rpc"])]
    pub mode: Option<String>,

    /// Non-interactive mode (process & exit)
    #[arg(short = 'p', long)]
    pub print: bool,

    /// Start in RPC mode (alias for --mode rpc)
    #[arg(long, conflicts_with_all = ["mode", "print"])]
    pub rpc: bool,

    /// Start in ACP (Agent Client Protocol) mode for Zed editor integration.
    /// Reads JSON-RPC 2.0 requests from stdin and writes responses to stdout.
    #[arg(long)]
    pub acp: bool,

    /// Force verbose startup
    #[arg(long)]
    pub verbose: bool,

    // === Tools ===
    /// Disable all built-in tools
    #[arg(long)]
    pub no_tools: bool,

    /// Specific tools to enable (comma-separated). Default: the essential
    /// set plus discoverable tools behind the xdev dispatcher (bd-cv653.1.6);
    /// `subagent` stays opt-in only.
    #[arg(
        long,
        value_name = "TOOLS",
        default_value = "read,bash,edit,write,grep,find,ls,hashline_edit,web_search,ast_grep,ast_edit,lsp,debug,ask,todo,submit_plan,jobs,hub,current_time"
    )]
    pub tools: String,

    /// Extra MCP server config file (can be repeated; highest precedence
    /// over .pi/mcp.json, .agents/mcp.json, ~/.pi/agent/mcp.json, and
    /// discovered foreign configs)
    #[arg(long, value_name = "PATH", action = clap::ArgAction::Append)]
    pub mcp_config: Vec<PathBuf>,

    /// Disable MCP discovery, server startup and tool mounting for this run.
    /// ACP clients cannot attach MCP servers while this flag is set.
    #[arg(long)]
    pub no_mcp: bool,

    /// Trust this workspace: allow native project settings and MCP configuration
    /// to be used (persisted for the current trust-surface digest; changes re-prompt)
    #[arg(long)]
    pub trust: bool,

    // === Skills ===
    /// Load skill file/directory (can use multiple times)
    #[arg(long, action = clap::ArgAction::Append)]
    pub skill: Vec<String>,

    /// Disable skill discovery and configured skills (explicit --skill paths still load)
    #[arg(long)]
    pub no_skills: bool,

    // === Context files ===
    /// Disable AGENTS.md / CLAUDE.md discovery and loading (the global
    /// agent-dir file, the cwd, and every ancestor directory), plus the
    /// foreign-format workspace rules import. Use it when a host composes the
    /// whole system prompt itself (`--system-prompt`) and must not pick up
    /// ambient project instructions. Separate from `--no-skills` (gh #216).
    #[arg(long, env = "PI_NO_CONTEXT_FILES")]
    pub no_context_files: bool,

    // === Prompt Templates ===
    /// Load prompt template file/directory (can use multiple times)
    #[arg(long, action = clap::ArgAction::Append)]
    pub prompt_template: Vec<String>,

    /// Disable prompt template discovery
    #[arg(long)]
    pub no_prompt_templates: bool,

    // === Themes ===
    /// Select active theme (built-in name, discovered theme name, or theme JSON path)
    #[arg(long)]
    pub theme: Option<String>,

    /// Add theme file/directory to discovery (can use multiple times)
    #[arg(long = "theme-path", action = clap::ArgAction::Append)]
    pub theme_path: Vec<String>,

    /// Disable theme discovery
    #[arg(long)]
    pub no_themes: bool,

    // === System prompt modifiers ===
    /// Hide the current working directory from the system prompt.
    #[arg(long, env = "PI_HIDE_CWD_IN_PROMPT")]
    pub hide_cwd_in_prompt: bool,

    /// Maximum tool-call iterations per agent turn before stopping.
    /// Default: 50. Clamped to [1, 1000]; values outside the range fall back
    /// to 50 with a warning. Pairs with the iteration-aware-handoff protocol —
    /// at 80% of the cap, a one-shot steering message is injected so the agent
    /// can begin a graceful handoff rather than being silently killed at the
    /// ceiling. Override per-invocation via this flag, or globally via the
    /// `PI_MAX_TOOL_ITERATIONS` env var (read at agent start; invalid values
    /// fall back to the default with a warning, never abort startup).
    //
    // NOTE: `env =` is intentionally NOT set here. Clap's env wiring is strict
    // (an unparseable value aborts startup with a clap error), which would
    // defeat the lenient resolver semantics expected for this knob. The env
    // var is read inside `resolve_max_tool_iterations` instead, where bad
    // values warn-and-fall-back rather than fail the run.
    #[arg(long, value_name = "N")]
    pub max_tool_iterations: Option<usize>,

    /// Wall-clock cap for a run in seconds (bd-cv653.3.7): the agent pauses
    /// politely at the NEXT TURN BOUNDARY with a 'time cap reached' marker
    /// (never mid-tool-call), flushes session state, and exits 0 in print
    /// mode. Distinct from --request-timeout (per-request) and
    /// --max-tool-iterations (per-turn count).
    #[arg(long, value_name = "SECONDS")]
    pub max_time: Option<u64>,

    /// Additional workspace roots (bd-cv653.3.12): grant the agent access to
    /// extra directories beyond the primary cwd. Repeatable. Tools and the
    /// extension filesystem connector can then touch paths under ANY root;
    /// paths outside all roots stay fail-closed.
    #[arg(long = "add-dir", value_name = "DIR")]
    pub add_dir: Vec<std::path::PathBuf>,
    // === Export & Listing ===
    /// Export session file to HTML

    /// Inject an intentional panic to verify the crash-bundle pipeline
    /// (bd-cv653.7.12). Hidden smoke hook.
    #[arg(long, hide = true)]
    pub crash_test: bool,
    /// Start the sampling profiler for this run and write folded stacks
    /// under <agent-dir>/profiles/ (bd-cv653.7.12.1). Requires the
    /// `profiler` feature.
    #[arg(long)]
    pub profile: bool,

    // === Export & Listing ===
    /// Export session file to HTML
    #[arg(long)]
    pub export: Option<String>,

    /// List available models (optional fuzzy search pattern)
    #[arg(long)]
    #[allow(clippy::option_option)]
    // This is intentional: None = not set, Some(None) = set without value, Some(Some(x)) = set with value
    pub list_models: Option<Option<String>>,

    /// List all supported providers with aliases and auth env keys
    #[arg(long)]
    pub list_providers: bool,

    /// Fetch the live model catalog from a provider's `/v1/models` endpoint
    /// (OpenAI-compatible providers only). Falls back to the static registry
    /// when the live call fails. Long-lived library callers reuse successful
    /// results in-process for 5 minutes; separate CLI invocations do not share
    /// that cache. Set `PI_DISABLE_MODEL_CACHE=1` to bypass it.
    #[arg(long, value_name = "PROVIDER")]
    pub fetch_models: Option<String>,

    /// When used with `--fetch-models`, ignore any cached entry and require a
    /// successful fresh network call. Live-refresh failures are reported
    /// instead of being disguised as static-registry results.
    #[arg(long, requires = "fetch_models")]
    pub refresh_models: bool,

    /// Persist a verified live or same-process cached `--fetch-models` catalog
    /// to `models.fetched.json`. Static fallback results are never persisted.
    #[arg(long, requires = "fetch_models")]
    pub persist_models: bool,

    // === Subcommands ===
    #[command(subcommand)]
    pub command: Option<Commands>,

    // === Positional Arguments ===
    /// Messages and @file references
    pub args: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::{Cli, Commands};
    use clap::{Parser, error::ErrorKind};
    use std::path::PathBuf;

    #[test]
    fn retired_leading_commands_are_rejected_but_prompt_text_is_preserved() {
        for name in [
            "install",
            "search",
            "info",
            "update",
            "update-index",
            "remove",
        ] {
            let error = super::parse_args(vec!["pi".into(), name.into()])
                .expect_err("retired leading command must be rejected");
            assert_eq!(error.kind(), ErrorKind::InvalidSubcommand);
            assert!(
                error
                    .to_string()
                    .contains(&format!("unsupported command '{name}'"))
            );
        }

        let prompt = super::parse_args(vec!["pi".into(), "--".into(), "install".into()])
            .expect("word after -- remains prompt text");
        assert_eq!(prompt.message_args(), ["install"]);

        let prompt = super::parse_args(vec!["pi".into(), "-p".into(), "install".into()])
            .expect("word after native mode option remains prompt text");
        assert_eq!(prompt.message_args(), ["install"]);
    }

    // ── 1. Basic flag parsing ────────────────────────────────────────

    #[test]
    fn parse_resource_flags_and_mode() {
        let cli = Cli::parse_from([
            "pi",
            "--mode",
            "rpc",
            "--models",
            "gpt-4*,claude*",
            "--skill",
            "skill.md",
            "--prompt-template",
            "prompt.md",
            "--theme",
            "dark",
            "--theme-path",
            "dark.ini",
            "--no-themes",
        ]);

        assert_eq!(cli.mode.as_deref(), Some("rpc"));
        assert_eq!(cli.models.as_deref(), Some("gpt-4*,claude*"));
        assert_eq!(cli.skill, vec!["skill.md".to_string()]);
        assert_eq!(cli.prompt_template, vec!["prompt.md".to_string()]);
        assert_eq!(cli.theme.as_deref(), Some("dark"));
        assert_eq!(cli.theme_path, vec!["dark.ini".to_string()]);
        assert!(cli.no_themes);
    }

    #[test]
    fn parse_continue_short_flag() {
        let cli = Cli::parse_from(["pi", "-c"]);
        assert!(cli.r#continue);
        assert!(!cli.resume);
        assert!(!cli.print);
    }

    #[test]
    fn parse_continue_long_flag() {
        let cli = Cli::parse_from(["pi", "--continue"]);
        assert!(cli.r#continue);
    }

    #[test]
    fn parse_resume_short_flag() {
        let cli = Cli::parse_from(["pi", "-r"]);
        assert!(cli.resume);
        assert!(!cli.r#continue);
    }

    #[test]
    fn parse_session_path() {
        let cli = Cli::parse_from(["pi", "--session", "/tmp/session.jsonl"]);
        assert_eq!(cli.session.as_deref(), Some("/tmp/session.jsonl"));
    }

    #[test]
    fn session_workdir_is_explicit_and_rejects_unknown_options() {
        let cli = Cli::parse_from([
            "pi",
            "--session",
            "saved.jsonl",
            "--session-workdir",
            "../moved project",
        ]);
        assert_eq!(cli.session.as_deref(), Some("saved.jsonl"));
        assert_eq!(
            cli.session_workdir.as_deref(),
            Some(std::path::Path::new("../moved project"))
        );
        assert!(Cli::try_parse_from(["pi", "--session-workdir", "/new/project"]).is_err());
        assert!(
            Cli::try_parse_from([
                "pi",
                "--session",
                "saved.jsonl",
                "--session-workdir",
                "/new/project",
                "--custom-feature",
            ])
            .is_err()
        );
    }

    #[test]
    fn parse_session_dir() {
        let cli = Cli::parse_from(["pi", "--session-dir", "/tmp/sessions"]);
        assert_eq!(cli.session_dir.as_deref(), Some("/tmp/sessions"));
    }

    /// bd-print-session-path-persists-nothing: the exact print-mode argv, since
    /// `parse_session_path` above proves only the two-token form.
    ///
    /// Positional prompts follow native options; root option parsing remains strict
    /// even when a prompt token appears before an unknown option.
    /// `--ftui` and `--classic` pick opposite stacks, so asking for both is a
    /// mistake worth reporting rather than resolving silently. Before this,
    /// `pi --classic --ftui` ran classic and said nothing.
    #[cfg(feature = "ftui")]
    #[test]
    fn ftui_and_classic_cannot_both_be_requested() {
        let cli = Cli::parse_from(["pi", "--ftui"]);
        assert!(cli.ftui);
        assert!(!cli.classic);

        let cli = Cli::parse_from(["pi", "--classic"]);
        assert!(!cli.ftui);
        assert!(cli.classic);

        assert!(
            Cli::try_parse_from(["pi", "--classic", "--ftui"]).is_err(),
            "two stack selectors at once must be refused, not silently ordered"
        );
        assert!(
            Cli::try_parse_from(["pi", "--ftui", "--classic"]).is_err(),
            "and in the other order too"
        );
        // The documented aliases for --classic conflict as well.
        assert!(Cli::try_parse_from(["pi", "--ftui", "--classic-tui"]).is_err());
    }

    #[test]
    fn parse_session_path_in_a_full_print_mode_argv() {
        let cli = Cli::parse_from([
            "pi",
            "--print",
            "--mode",
            "json",
            "--session",
            "/tmp/session.jsonl",
            "--provider",
            "e2eprimary",
            "--model",
            "primary-model",
            "hello",
        ]);
        assert_eq!(cli.session.as_deref(), Some("/tmp/session.jsonl"));
        assert!(cli.print);
        assert_eq!(cli.mode.as_deref(), Some("json"));
        assert_eq!(cli.message_args(), vec!["hello".to_string()]);
    }

    /// The same argv without the trailing message, which is the shape that
    /// showed `--session` having no effect at runtime.
    #[test]
    fn parse_session_path_without_a_message() {
        let cli = Cli::parse_from([
            "pi",
            "--print",
            "--mode",
            "json",
            "--session",
            "/tmp/s.jsonl",
        ]);
        assert_eq!(cli.session.as_deref(), Some("/tmp/s.jsonl"));
        assert!(cli.message_args().is_empty());
    }

    #[test]
    fn parse_no_session() {
        let cli = Cli::parse_from(["pi", "--no-session"]);
        assert!(cli.no_session);
    }

    #[test]
    fn parse_session_durability() {
        let cli = Cli::parse_from(["pi", "--session-durability", "throughput"]);
        assert_eq!(cli.session_durability.as_deref(), Some("throughput"));
    }

    #[test]
    fn parse_no_migrations() {
        let cli = Cli::parse_from(["pi", "--no-migrations"]);
        assert!(cli.no_migrations);
    }

    #[test]
    fn parse_print_short_flag() {
        let cli = Cli::parse_from(["pi", "-p", "what is 2+2"]);
        assert!(cli.print);
        assert_eq!(cli.message_args(), vec!["what is 2+2"]);
    }

    #[test]
    fn parse_print_long_flag() {
        let cli = Cli::parse_from(["pi", "--print", "question"]);
        assert!(cli.print);
    }

    #[test]
    fn parse_rpc_alias_sets_rpc_flag() {
        let cli = Cli::parse_from(["pi", "--rpc"]);
        assert!(cli.rpc);
    }

    #[test]
    fn parse_rpc_alias_conflicts_with_print() {
        let result = Cli::try_parse_from(["pi", "--rpc", "--print", "question"]);
        assert!(result.is_err());
    }

    #[test]
    fn parse_model_flag() {
        let cli = Cli::parse_from(["pi", "--model", "claude-opus-4"]);
        assert_eq!(cli.model.as_deref(), Some("claude-opus-4"));
    }

    /// bd-cv653.3.1: role model flags parse independently and together.
    #[test]
    fn parse_role_model_flags() {
        let cli = Cli::parse_from(["pi", "--smol", "openai/gpt-5-mini"]);
        assert_eq!(cli.smol.as_deref(), Some("openai/gpt-5-mini"));
        assert!(cli.slow.is_none());
        assert!(cli.plan.is_none());

        let cli = Cli::parse_from([
            "pi",
            "--smol",
            "openai/gpt-5-mini",
            "--slow",
            "anthropic/claude-opus-4-7:max",
            "--plan",
            "google/gemini-3-pro",
        ]);
        assert_eq!(cli.smol.as_deref(), Some("openai/gpt-5-mini"));
        assert_eq!(cli.slow.as_deref(), Some("anthropic/claude-opus-4-7:max"));
        assert_eq!(cli.plan.as_deref(), Some("google/gemini-3-pro"));
    }

    /// bd-cv653.3.1: role flags compose with the classic model flags.
    #[test]
    fn parse_role_flags_compose_with_model_flag() {
        let cli = Cli::parse_from(["pi", "--model", "gpt-5.5", "--smol", "openai/gpt-5-mini"]);
        assert_eq!(cli.model.as_deref(), Some("gpt-5.5"));
        assert_eq!(cli.smol.as_deref(), Some("openai/gpt-5-mini"));
    }

    #[test]
    fn parse_provider_flag() {
        let cli = Cli::parse_from(["pi", "--provider", "openai"]);
        assert_eq!(cli.provider.as_deref(), Some("openai"));
    }

    #[test]
    fn parse_api_key_flag() {
        let cli = Cli::parse_from(["pi", "--api-key", "sk-ant-test123"]);
        assert_eq!(cli.api_key.as_deref(), Some("sk-ant-test123"));
    }

    #[test]
    fn parse_version_short_flag() {
        let cli = Cli::parse_from(["pi", "-v"]);
        assert!(cli.version);
    }

    #[test]
    fn parse_version_long_flag() {
        let cli = Cli::parse_from(["pi", "--version"]);
        assert!(cli.version);
    }

    #[test]
    fn clap_preserves_help_error() {
        let err = Cli::try_parse_from(["pi", "--help"])
            .expect_err("`--help` should stay a clap help path");
        assert!(matches!(err.kind(), clap::error::ErrorKind::DisplayHelp));
    }

    #[test]
    fn parse_verbose_flag() {
        let cli = Cli::parse_from(["pi", "--verbose"]);
        assert!(cli.verbose);
    }

    #[test]
    fn parse_system_prompt_flags() {
        let cli = Cli::parse_from([
            "pi",
            "--system-prompt",
            "You are a helper",
            "--append-system-prompt",
            "Be concise",
        ]);
        assert_eq!(cli.system_prompt.as_deref(), Some("You are a helper"));
        assert_eq!(cli.append_system_prompt.as_deref(), Some("Be concise"));
    }

    #[test]
    fn parse_export_flag() {
        let cli = Cli::parse_from(["pi", "--export", "output.html"]);
        assert_eq!(cli.export.as_deref(), Some("output.html"));
    }

    // ── 2. Thinking level parsing ────────────────────────────────────

    #[test]
    fn parse_all_thinking_levels() {
        for level in &["off", "minimal", "low", "medium", "high", "xhigh", "max"] {
            let cli = Cli::parse_from(["pi", "--thinking", level]);
            assert_eq!(cli.thinking.as_deref(), Some(*level));
        }
    }

    #[test]
    fn invalid_thinking_level_rejected() {
        let result = Cli::try_parse_from(["pi", "--thinking", "ultra"]);
        assert!(result.is_err());
    }

    // ── 3. @file expansion ───────────────────────────────────────────

    #[test]
    fn file_and_message_args_split() {
        let cli = Cli::parse_from(["pi", "@a.txt", "hello", "@b.md", "world"]);
        assert_eq!(cli.file_args(), vec!["a.txt", "b.md"]);
        assert_eq!(cli.message_args(), vec!["hello", "world"]);
    }

    #[test]
    fn file_args_empty_when_none() {
        let cli = Cli::parse_from(["pi", "hello", "world"]);
        assert!(cli.file_args().is_empty());
        assert_eq!(cli.message_args(), vec!["hello", "world"]);
    }

    #[test]
    fn message_args_empty_when_only_files() {
        let cli = Cli::parse_from(["pi", "@src/main.rs", "@Cargo.toml"]);
        assert_eq!(cli.file_args(), vec!["src/main.rs", "Cargo.toml"]);
        assert!(cli.message_args().is_empty());
    }

    #[test]
    fn no_positional_args_yields_empty() {
        let cli = Cli::parse_from(["pi"]);
        assert!(cli.file_args().is_empty());
        assert!(cli.message_args().is_empty());
    }

    #[test]
    fn at_prefix_stripped_from_file_paths() {
        let cli = Cli::parse_from(["pi", "@/absolute/path.rs"]);
        assert_eq!(cli.file_args(), vec!["/absolute/path.rs"]);
    }

    // ── 4. Subcommand parsing ────────────────────────────────────────

    #[test]
    fn install_subcommand_is_rejected_as_unsupported_usage() {
        for args in [
            ["pi", "install", "npm:@org/pkg"].as_slice(),
            ["pi", "install", "--local", "./local-package"].as_slice(),
        ] {
            let error = super::parse_args(args.iter().map(|arg| (*arg).to_owned()).collect())
                .expect_err("install is retired");
            assert_eq!(error.kind(), clap::error::ErrorKind::InvalidSubcommand);
            assert!(
                error.to_string().contains("unsupported command 'install'"),
                "{error}"
            );
        }
    }

    #[test]
    fn update_subcommand_is_rejected_for_all_and_explicit_sources() {
        for args in [
            ["pi", "update"].as_slice(),
            ["pi", "update", "npm:pkg"].as_slice(),
        ] {
            let error = super::parse_args(args.iter().map(|arg| (*arg).to_owned()).collect())
                .expect_err("update is retired");
            assert_eq!(error.kind(), clap::error::ErrorKind::InvalidSubcommand);
            assert!(
                error.to_string().contains("unsupported command 'update'"),
                "{error}"
            );
        }
    }

    #[test]
    fn parse_list_subcommand() {
        let cli = Cli::parse_from(["pi", "list"]);
        assert!(matches!(cli.command, Some(Commands::List)));
    }

    #[test]
    fn parse_config_subcommand() -> Result<(), String> {
        let cli = Cli::parse_from(["pi", "config"]);
        let Some(Commands::Config { show, paths, json }) = cli.command else {
            return Err(format!("unexpected command: {:?}", cli.command));
        };
        assert!(!show);
        assert!(!paths);
        assert!(!json);
        Ok(())
    }

    #[test]
    fn parse_config_show_flag() -> Result<(), String> {
        let cli = Cli::parse_from(["pi", "config", "--show"]);
        let Some(Commands::Config { show, paths, json }) = cli.command else {
            return Err(format!("unexpected command: {:?}", cli.command));
        };
        assert!(show);
        assert!(!paths);
        assert!(!json);
        Ok(())
    }

    #[test]
    fn parse_config_paths_flag() -> Result<(), String> {
        let cli = Cli::parse_from(["pi", "config", "--paths"]);
        let Some(Commands::Config { show, paths, json }) = cli.command else {
            return Err(format!("unexpected command: {:?}", cli.command));
        };
        assert!(!show);
        assert!(paths);
        assert!(!json);
        Ok(())
    }

    #[test]
    fn parse_config_json_flag() -> Result<(), String> {
        let cli = Cli::parse_from(["pi", "config", "--json"]);
        let Some(Commands::Config { show, paths, json }) = cli.command else {
            return Err(format!("unexpected command: {:?}", cli.command));
        };
        assert!(!show);
        assert!(!paths);
        assert!(json);
        Ok(())
    }

    #[test]
    fn marketplace_commands_are_unknown_and_native_command_remains_available() {
        for command in ["search", "info", "update-index"] {
            let error = super::parse_args(vec!["pi".to_owned(), command.to_owned()])
                .expect_err("retired marketplace command should be rejected");
            assert_eq!(error.kind(), clap::error::ErrorKind::InvalidSubcommand);
            assert!(
                error
                    .to_string()
                    .contains(&format!("unsupported command '{command}'")),
                "unexpected parser error for {command}: {error}"
            );
        }

        let cli = super::parse_args(vec!["pi".to_owned(), "doctor".to_owned()])
            .expect("native command parses");
        assert!(matches!(cli.command, Some(Commands::Doctor { .. })));
    }

    #[test]
    fn parse_validation_broker_plan_subcommand() -> Result<(), String> {
        let cli = Cli::parse_from([
            "pi",
            "validation-broker",
            "plan",
            "--request",
            "request.json",
            "--inputs",
            "inputs.json",
            "--store",
            "slots.jsonl",
            "--format",
            "json",
        ]);
        let Some(Commands::ValidationBroker {
            command:
                super::ValidationBrokerCommand::Plan {
                    request,
                    inputs,
                    store,
                    format,
                    ..
                },
        }) = cli.command
        else {
            return Err(format!("unexpected command: {:?}", cli.command));
        };
        assert_eq!(request, "request.json");
        assert_eq!(inputs, "inputs.json");
        assert_eq!(store, "slots.jsonl");
        assert_eq!(format, "json");
        Ok(())
    }

    #[test]
    fn parse_swarm_progress_subcommand() -> Result<(), String> {
        let cli = Cli::parse_from([
            "pi",
            "swarm-progress",
            "--input",
            "progress-input.json",
            "--since",
            "HEAD~1",
            "--format",
            "json",
            "--out-json",
            "progress.json",
        ]);
        let Some(Commands::SwarmProgress {
            input,
            since,
            format,
            out_json,
            out_text,
        }) = cli.command
        else {
            return Err(format!("unexpected command: {:?}", cli.command));
        };
        assert_eq!(input, "progress-input.json");
        assert_eq!(since.as_deref(), Some("HEAD~1"));
        assert_eq!(format, "json");
        assert_eq!(out_json.as_deref(), Some("progress.json"));
        assert!(out_text.is_none());
        Ok(())
    }

    #[test]
    fn parse_recover_inspection_and_session_copy_modes() -> Result<(), String> {
        let cli = Cli::parse_from(["pi", "recover", "saved.jsonl", "--active"]);
        let Some(Commands::Recover {
            source,
            output,
            session_output,
            json,
            active,
            branch,
            root,
        }) = cli.command
        else {
            return Err(format!("unexpected command: {:?}", cli.command));
        };
        assert_eq!(source, PathBuf::from("saved.jsonl"));
        assert!(output.is_none() && session_output.is_none() && !json && active);
        assert!(branch.is_none() && !root);

        let cli = Cli::parse_from([
            "pi",
            "recover",
            "saved.jsonl",
            "--session-output",
            "copy.jsonl",
            "--branch",
            "answer",
        ]);
        let Some(Commands::Recover {
            session_output,
            branch,
            ..
        }) = cli.command
        else {
            return Err(format!("unexpected command: {:?}", cli.command));
        };
        assert_eq!(session_output, Some(PathBuf::from("copy.jsonl")));
        assert_eq!(branch.as_deref(), Some("answer"));
        Ok(())
    }

    #[test]
    fn recover_rejects_ambiguous_or_destructive_mode_combinations() {
        for argv in [
            vec!["pi", "recover", "saved.jsonl", "--root"],
            vec!["pi", "recover", "saved.jsonl", "--branch", ""],
            vec!["pi", "recover", "saved.jsonl", "--active", "--branch", "id"],
            vec!["pi", "recover", "saved.jsonl", "--json", "--branch", "id"],
            vec![
                "pi",
                "recover",
                "saved.jsonl",
                "--session-output",
                "copy.jsonl",
                "--output",
                "report.txt",
            ],
            vec![
                "pi",
                "recover",
                "saved.jsonl",
                "--session-output",
                "copy.jsonl",
                "--root",
                "--branch",
                "id",
            ],
        ] {
            assert!(Cli::try_parse_from(argv).is_err());
        }
    }

    #[test]
    fn recover_subcommand_parses_natively() {
        let cli = Cli::parse_from(["pi", "recover", "saved.jsonl", "--json"]);
        assert!(matches!(
            cli.command,
            Some(Commands::Recover { json: true, .. })
        ));
    }

    #[test]
    fn no_subcommand_when_only_message() {
        let cli = Cli::parse_from(["pi", "hello"]);
        assert!(cli.command.is_none());
        assert_eq!(cli.message_args(), vec!["hello"]);
    }

    // ── 5. --list-models (Option<Option<String>>) ────────────────────

    #[test]
    fn list_models_not_set() {
        let cli = Cli::parse_from(["pi"]);
        assert!(cli.list_models.is_none());
    }

    #[test]
    fn list_models_without_pattern() {
        let cli = Cli::parse_from(["pi", "--list-models"]);
        assert!(matches!(cli.list_models, Some(None)));
    }

    #[test]
    fn list_models_with_pattern() -> Result<(), String> {
        let cli = Cli::parse_from(["pi", "--list-models", "claude*"]);
        let Some(Some(ref pat)) = cli.list_models else {
            return Err(format!("unexpected list_models: {:?}", cli.list_models));
        };
        assert_eq!(pat, "claude*");
        Ok(())
    }

    #[test]
    fn fetch_models_flags_parse_natively() {
        let cli = Cli::parse_from([
            "pi",
            "--fetch-models",
            "openrouter",
            "--refresh-models",
            "--persist-models",
            "--request-timeout",
            "17",
        ]);

        assert_eq!(cli.fetch_models.as_deref(), Some("openrouter"));
        assert!(cli.refresh_models);
        assert!(cli.persist_models);
        assert_eq!(cli.request_timeout, Some(17));
    }

    #[test]
    fn native_flags_parse_after_prompt_text() {
        let cli = Cli::parse_from([
            "pi",
            "hello",
            "--smol",
            "openai/smol",
            "--plan-mode",
            "--mcp-config",
            "project.mcp.json",
        ]);

        assert_eq!(cli.message_args(), vec!["hello"]);
        assert_eq!(cli.smol.as_deref(), Some("openai/smol"));
        assert!(cli.plan_mode);
        assert_eq!(cli.mcp_config, vec![PathBuf::from("project.mcp.json")]);
        assert!(Cli::try_parse_from(["pi", "hello", "--not-a-native-option"]).is_err());
    }

    #[test]
    fn persist_models_requires_fetch_models() {
        let error = Cli::try_parse_from(["pi", "--persist-models"])
            .expect_err("persist-models without fetch-models must be rejected");
        assert_eq!(error.kind(), ErrorKind::MissingRequiredArgument);
    }

    // ── 5b. --list-providers (bool) ────────────────────────────────────

    #[test]
    fn list_providers_not_set() {
        let cli = Cli::parse_from(["pi"]);
        assert!(!cli.list_providers);
    }

    #[test]
    fn list_providers_set() {
        let cli = Cli::parse_from(["pi", "--list-providers"]);
        assert!(cli.list_providers);
    }

    // ── 6. enabled_tools() method ────────────────────────────────────

    #[test]
    fn default_tools() {
        let cli = Cli::parse_from(["pi"]);
        assert_eq!(
            cli.enabled_tools(),
            vec![
                "read",
                "bash",
                "edit",
                "write",
                "grep",
                "find",
                "ls",
                "hashline_edit",
                "web_search",
                "ast_grep",
                "ast_edit",
                "lsp",
                "debug",
                "ask",
                "todo",
                "submit_plan",
                "jobs",
                "hub",
                "current_time",
            ]
        );
    }

    #[test]
    fn custom_tools_list() {
        let cli = Cli::parse_from(["pi", "--tools", "read,grep,find,ls"]);
        assert_eq!(cli.enabled_tools(), vec!["read", "grep", "find", "ls"]);
    }

    #[test]
    fn no_tools_flag_returns_empty() {
        let cli = Cli::parse_from(["pi", "--no-tools"]);
        assert!(cli.enabled_tools().is_empty());
    }

    #[test]
    fn tools_with_spaces_trimmed() {
        let cli = Cli::parse_from(["pi", "--tools", "read, bash, edit"]);
        assert_eq!(cli.enabled_tools(), vec!["read", "bash", "edit"]);
    }

    #[test]
    fn tools_ignore_empty_entries_and_duplicates() {
        let cli = Cli::parse_from(["pi", "--tools", "read,, bash,read, ,grep,bash"]);
        assert_eq!(cli.enabled_tools(), vec!["read", "bash", "grep"]);
    }

    // ── 7. Invalid inputs ────────────────────────────────────────────

    #[test]
    fn unknown_flag_rejected() {
        let result = Cli::try_parse_from(["pi", "--nonexistent"]);
        assert!(result.is_err());
    }

    #[test]
    fn invalid_mode_rejected() {
        let result = Cli::try_parse_from(["pi", "--mode", "xml"]);
        assert!(result.is_err());
    }

    #[test]
    fn install_without_source_rejected() {
        let error = super::parse_args(vec!["pi".to_owned(), "install".to_owned()])
            .expect_err("retired install must be rejected");
        assert_eq!(error.kind(), clap::error::ErrorKind::InvalidSubcommand);
        assert!(error.to_string().contains("unsupported command 'install'"));
    }

    #[test]
    fn remove_without_source_rejected() {
        let error = super::parse_args(vec!["pi".to_owned(), "remove".to_owned()])
            .expect_err("retired remove must be rejected");
        assert_eq!(error.kind(), clap::error::ErrorKind::InvalidSubcommand);
        assert!(error.to_string().contains("unsupported command 'remove'"));
    }

    #[test]
    fn invalid_subcommand_option_rejected() {
        let result = Cli::try_parse_from(["pi", "install", "--bogus", "npm:pkg"]);
        assert!(result.is_err());
    }

    #[test]
    fn unknown_options_are_rejected_after_prompt_text() {
        assert!(Cli::try_parse_from(["pi", "hello", "--unknown-option"]).is_err());
        assert!(Cli::try_parse_from(["pi", "--unknown-option", "hello"]).is_err());
    }

    #[test]
    fn arguments_after_separator_remain_literal_prompt_content() {
        let cli = Cli::parse_from(["pi", "hello", "--", "--unknown-option"]);
        assert_eq!(cli.message_args(), vec!["hello", "--unknown-option"]);
    }

    #[test]
    fn retired_install_is_rejected_as_an_unknown_subcommand() {
        let error = super::parse_args(vec![
            "pi".to_owned(),
            "install".to_owned(),
            "--bogus".to_owned(),
            "npm:pkg".to_owned(),
        ])
        .expect_err("retired install must not parse");
        assert_eq!(error.kind(), clap::error::ErrorKind::InvalidSubcommand);
        assert!(error.to_string().contains("unsupported command 'install'"));
    }

    #[test]
    fn multiple_skills() {
        let cli = Cli::parse_from(["pi", "--skill", "a.md", "--skill", "b.md"]);
        assert_eq!(
            cli.skill,
            vec!["a.md", "b.md"]
                .into_iter()
                .map(String::from)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn multiple_theme_paths() {
        let cli = Cli::parse_from(["pi", "--theme-path", "a/", "--theme-path", "b/"]);
        assert_eq!(
            cli.theme_path,
            vec!["a/", "b/"]
                .into_iter()
                .map(String::from)
                .collect::<Vec<_>>()
        );
    }

    // ── 9. Disable-discovery flags ───────────────────────────────────

    #[test]
    fn no_mcp_and_native_tool_options_parse_together() {
        let cli = Cli::parse_from([
            "pi",
            "--no-mcp",
            "--mcp-config",
            "ignored.json",
            "-p",
            "hello",
        ]);
        assert!(cli.no_mcp);
        assert!(!cli.no_tools);
        assert!(!Cli::parse_from(["pi"]).no_mcp);
    }

    #[test]
    fn trust_flag() {
        let cli = Cli::parse_from(["pi", "--trust"]);
        assert!(cli.trust);
        let cli = Cli::parse_from(["pi"]);
        assert!(!cli.trust);
    }

    #[test]
    fn trust_flag_with_print_mode() {
        let cli = Cli::parse_from(["pi", "--trust", "-p", "hello"]);
        assert!(cli.trust);
        assert!(cli.print);
    }

    #[test]
    fn no_skills_flag() {
        let cli = Cli::parse_from(["pi", "--no-skills"]);
        assert!(cli.no_skills);
        // gh #216: skills and context files are independent switches.
        assert!(!cli.no_context_files);
    }

    #[test]
    fn no_context_files_flag() {
        let cli = Cli::parse_from(["pi", "--no-context-files"]);
        assert!(cli.no_context_files);
        assert!(!cli.no_skills);
    }

    #[test]
    fn no_prompt_templates_flag() {
        let cli = Cli::parse_from(["pi", "--no-prompt-templates"]);
        assert!(cli.no_prompt_templates);
    }

    // ── 10. Defaults ─────────────────────────────────────────────────

    #[test]
    fn bare_invocation_defaults() {
        let cli = Cli::parse_from(["pi"]);
        assert!(!cli.version);
        assert!(!cli.r#continue);
        assert!(!cli.resume);
        assert!(!cli.print);
        assert!(!cli.verbose);
        assert!(!cli.no_session);
        assert!(!cli.no_migrations);
        assert!(!cli.no_tools);
        assert!(!cli.no_skills);
        assert!(!cli.no_context_files);
        assert!(!cli.no_prompt_templates);
        assert!(!cli.no_themes);
        assert!(cli.provider.is_none());
        assert!(cli.model.is_none());
        assert!(cli.api_key.is_none());
        assert!(cli.thinking.is_none());
        assert!(cli.session.is_none());
        assert!(cli.session_dir.is_none());
        assert!(cli.mode.is_none());
        assert!(cli.export.is_none());
        assert!(cli.system_prompt.is_none());
        assert!(cli.append_system_prompt.is_none());
        assert!(cli.list_models.is_none());
        assert!(cli.command.is_none());
        assert!(cli.args.is_empty());
        // The bare-invocation default must stay in lockstep with the
        // canonical default-enabled tool list.
        assert_eq!(cli.tools, crate::xdev::default_enabled_tools().join(","));
    }

    // ── 11. Combined flags ───────────────────────────────────────────

    #[test]
    fn print_mode_with_model_and_thinking() {
        let cli = Cli::parse_from([
            "pi",
            "-p",
            "--model",
            "gpt-4o",
            "--thinking",
            "high",
            "solve this problem",
        ]);
        assert!(cli.print);
        assert_eq!(cli.model.as_deref(), Some("gpt-4o"));
        assert_eq!(cli.thinking.as_deref(), Some("high"));
        assert_eq!(cli.message_args(), vec!["solve this problem"]);
    }

    // ── 12. CLI surface ─────────────────────────────────────────────

    #[test]
    fn retired_extension_and_policy_flags_are_unknown_arguments() {
        for args in [
            vec!["pi", "-e", "extension.js"],
            vec!["pi", "--extension", "extension.js"],
            vec!["pi", "--extension-policy", "safe"],
            vec!["pi", "--repair-policy", "off"],
            vec!["pi", "--explain-extension-policy"],
            vec!["pi", "--explain-repair-policy"],
            vec!["pi", "--no-extensions"],
        ] {
            let error = Cli::try_parse_from(args).expect_err("retired flag must be rejected");
            assert_eq!(error.kind(), ErrorKind::UnknownArgument);
        }
    }

    // ── 13. CLI parity: every TS flag is parseable ──────────────────
    //
    // Reference: legacy_pi_mono_code/.../cli/args.ts
    // This test validates that all flags from the TypeScript CLI are
    // accepted by the Rust CLI parser (DROPIN-141 / bd-3meug).

    #[test]
    fn ts_parity_all_shared_flags_parse() {
        // Every flag from the TS args.ts that Rust must support.
        let cli = Cli::parse_from([
            "pi",
            "--provider",
            "anthropic",
            "--model",
            "claude-sonnet-4-5",
            "--api-key",
            "sk-test",
            "--system-prompt",
            "You are helpful.",
            "--append-system-prompt",
            "Extra context.",
            "--continue",
            "--session",
            "/tmp/sess",
            "--session-dir",
            "/tmp/sessdir",
            "--no-session",
            "--mode",
            "json",
            "--print",
            "--verbose",
            "--no-tools",
            "--tools",
            "read,bash",
            "--thinking",
            "high",
            "--skill",
            "skill.md",
            "--no-skills",
            "--prompt-template",
            "tmpl.md",
            "--no-prompt-templates",
            "--theme",
            "dark",
            "--no-themes",
            "--export",
            "/tmp/out.html",
            "--models",
            "claude*,gpt*",
        ]);

        assert_eq!(cli.provider.as_deref(), Some("anthropic"));
        assert_eq!(cli.model.as_deref(), Some("claude-sonnet-4-5"));
        assert_eq!(cli.api_key.as_deref(), Some("sk-test"));
        assert_eq!(cli.system_prompt.as_deref(), Some("You are helpful."));
        assert_eq!(cli.append_system_prompt.as_deref(), Some("Extra context."));
        assert!(cli.r#continue);
        assert_eq!(cli.session.as_deref(), Some("/tmp/sess"));
        assert_eq!(cli.session_dir.as_deref(), Some("/tmp/sessdir"));
        assert!(cli.no_session);
        assert_eq!(cli.mode.as_deref(), Some("json"));
        assert!(cli.print);
        assert!(cli.verbose);
        assert!(cli.no_tools);
        assert_eq!(cli.tools, "read,bash");
        assert_eq!(cli.thinking.as_deref(), Some("high"));
        assert_eq!(cli.skill, vec!["skill.md"]);
        assert!(cli.no_skills);
        assert_eq!(cli.prompt_template, vec!["tmpl.md"]);
        assert!(cli.no_prompt_templates);
        assert_eq!(cli.theme.as_deref(), Some("dark"));
        assert!(cli.no_themes);
        assert_eq!(cli.export.as_deref(), Some("/tmp/out.html"));
        assert_eq!(cli.models.as_deref(), Some("claude*,gpt*"));
    }

    #[test]
    fn ts_parity_short_flags_match() {
        // TS short flags: -c (continue), -r (resume), -p (print), -v (version), -h (help)
        let cli = Cli::parse_from(["pi", "-c", "-p"]);
        assert!(cli.r#continue);
        assert!(cli.print);

        let cli2 = Cli::parse_from(["pi", "-r"]);
        assert!(cli2.resume);
    }

    #[test]
    fn ts_parity_subcommands() {
        // Retained package-scope commands are native.

        let cli = Cli::parse_from(["pi", "list"]);
        assert!(matches!(cli.command, Some(Commands::List)));

        let cli = Cli::parse_from(["pi", "config"]);
        assert!(matches!(cli.command, Some(Commands::Config { .. })));
    }

    #[test]
    fn ts_parity_at_file_expansion() {
        let cli = Cli::parse_from(["pi", "-p", "@readme.md", "summarize this"]);
        assert_eq!(cli.file_args(), vec!["readme.md"]);
        assert_eq!(cli.message_args(), vec!["summarize this"]);
    }

    #[test]
    fn ts_parity_list_models_optional_search() {
        // --list-models with optional search term (TS parity)
        let cli = Cli::parse_from(["pi", "--list-models"]);
        assert_eq!(cli.list_models, Some(None));

        let cli = Cli::parse_from(["pi", "--list-models", "sonnet"]);
        assert_eq!(cli.list_models, Some(Some("sonnet".to_string())));
    }

    // ── Property tests ──────────────────────────────────────────────────
}

/// Package management subcommands
#[derive(Subcommand, Debug)]
pub enum Commands {
    /// Manage pi-iso agent worktrees (bd-cv653.5.2)
    #[command(name = "worktree")]
    Worktree {
        /// `list` live agent worktrees or `clean` stale ones
        #[arg(value_parser = ["list", "clean"])]
        action: String,
        /// Reap worktrees older than this many days (clean only, default 1)
        #[arg(long, default_value = "1")]
        older_than_days: u64,
    },

    /// Print shell completion script from the live CLI graph (bd-cv653.7.2)
    #[command(name = "completions")]
    Completions {
        /// bash | zsh | fish
        #[arg(value_parser = ["bash", "zsh", "fish"])]
        shell: String,
    },

    /// Dynamic completion protocol (bd-cv653.7.2): answer candidates for a
    /// value-taking flag from the live registry/session index.
    #[command(name = "__complete", hide = true)]
    Complete {
        /// The flag being completed (`--model`, `--session`, ...). Hyphen
        /// values are allowed because the completed token IS a flag.
        #[arg(allow_hyphen_values = true)]
        flag: String,
        /// Prefix typed so far (may be empty)
        #[arg(default_value = "", allow_hyphen_values = true)]
        prefix: String,
    },

    /// Count tokens in text (or @file) against the active counter
    /// (bd-cv653.7.1) — price a prompt before sending it.
    #[command(name = "token")]
    Token {
        /// Text to count, or @file to read from disk
        input: String,
    },

    /// Render folded profiler stacks (bd-cv653.7.12.1): top functions by
    /// inclusive samples from a `.folded` snapshot.
    #[command(name = "profile")]
    Profile {
        /// Path to a `.folded` snapshot (defaults to the newest under
        /// <agent-dir>/profiles/)
        #[arg(long)]
        input: Option<PathBuf>,
        /// How many top rows to print
        #[arg(long, default_value_t = 25)]
        top: usize,
    },

    /// Aggregate local session usage: tokens/cost by provider, model, day;
    /// tool-call frequency; compactions (bd-cv653.7.7). All local — no
    /// network.
    #[command(name = "stats")]
    Stats {
        /// Only entries at/after this RFC 3339 timestamp (day prefixes work)
        #[arg(long)]
        since: Option<String>,
        /// Only entries at/before this RFC 3339 timestamp (day prefixes work)
        #[arg(long)]
        until: Option<String>,
        /// Only sessions under project dirs whose name contains this text
        #[arg(long)]
        project: Option<String>,
        /// Only assistant messages from this provider
        #[arg(long)]
        provider: Option<String>,
        /// Only assistant messages from this model
        #[arg(long)]
        model: Option<String>,
        /// Output format: text | json | markdown
        #[arg(long, default_value = "text")]
        format: String,
    },

    /// Import a foreign session into a native continuable pi session
    /// (bd-cv653.6.4): Claude Code or Codex JSONL.
    #[command(name = "import")]
    Import {
        /// Import from Claude Code (~/.claude/projects/**/*.jsonl)
        #[arg(long, conflicts_with = "from_codex")]
        from_claude: Option<String>,
        /// Import from Codex (~/.codex/sessions/**/*.jsonl)
        #[arg(long, conflicts_with = "from_claude")]
        from_codex: Option<String>,
    },

    /// Recover readable text from a v3 JSONL session without opening media sidecars.
    ///
    /// Inspection is read-only by default. --session-output explicitly creates a
    /// separate text-only native session with a new identity; it never repairs or
    /// overwrites the source.
    #[command(name = "recover")]
    Recover {
        /// Authoritative version-3 JSONL source.
        source: PathBuf,
        /// Create a new report file. Existing destinations are never replaced.
        #[arg(long, conflicts_with = "session_output")]
        output: Option<PathBuf>,
        /// Create a NEW resumable text-only .jsonl session. Existing files and sidecars are refused.
        #[arg(long, conflicts_with_all = ["output", "json"])]
        session_output: Option<PathBuf>,
        /// Emit the complete machine-readable recovery report.
        #[arg(long, conflicts_with_all = ["active", "branch", "root", "session_output"])]
        json: bool,
        /// Inspect only the source's saved active path. Default inspection shows all records.
        #[arg(long, conflicts_with_all = ["branch", "root", "session_output"])]
        active: bool,
        /// Inspect this exact root-to-entry path, or select it in a new session copy.
        #[arg(long, conflicts_with = "root", value_parser = recovery_entry_id)]
        branch: Option<String>,
        /// Start a new session copy at the root while preserving source history off-path.
        #[arg(
            long,
            requires = "session_output",
            conflicts_with_all = ["active", "branch", "json"]
        )]
        root: bool,
    },

    /// Generate structured cross-session/cross-agent handoff brief (bd-cv653.3.17)
    #[command(name = "handoff")]
    Handoff {
        /// Delivery target: human | bead:<id> | agent:<thread_id>
        #[arg(long, default_value = "human")]
        to: String,
        /// Output file path for markdown brief (sidecar .json written alongside)
        #[arg(short, long)]
        out: Option<PathBuf>,
        /// Session ID or session file path (defaults to latest active session)
        #[arg(short, long)]
        session: Option<String>,
        /// Print generated handoff markdown directly to stdout
        #[arg(long)]
        print: bool,
    },

    /// Manage time-traveling stream rules (TTSR) (bd-cv653.3.4)
    #[command(name = "rules")]
    Rules {
        #[command(subcommand)]
        command: RulesCommands,
    },

    /// Manage per-project grievances ledger (bd-cv653.3.4)
    #[command(name = "grievances")]
    Grievances {
        #[command(subcommand)]
        command: GrievancesCommands,
    },

    /// Create dependency-ordered atomic commits from working tree changes (bd-cv653.3.14)
    #[command(name = "commit")]
    Commit {
        /// Dry-run mode: plan and preview atomic commits without writing to git
        #[arg(short = 'n', long)]
        dry_run: bool,
        /// Include lockfiles (Cargo.lock, etc.) in commit planning (excluded by default)
        #[arg(long)]
        include_lockfiles: bool,
        /// Automatically stage all untracked files
        #[arg(short = 'a', long)]
        all: bool,
        /// Optional bead / issue reference to annotate conventional commit messages
        #[arg(short = 'b', long)]
        bead: Option<String>,
        /// Optional custom commit message prefix
        #[arg(short = 'm', long)]
        message: Option<String>,
    },

    /// Report how to upgrade this build (this fork publishes no release feed,
    /// so in-place self-update is disabled; upgrades come from Homebrew)
    #[command(name = "self-update")]
    SelfUpdate {
        /// Unused in this fork: no release feed exists to select a version from
        #[arg(long)]
        version: Option<String>,
        /// Unused in this fork: accepted for compatibility with upstream usage
        #[arg(long)]
        check: bool,
    },

    /// Parallel model code review with prioritized findings and a ship verdict
    #[command(name = "review")]
    Review {
        /// Target: uncommitted (default), staged, commit:REF, branch:REF, or a commit range
        #[arg(value_name = "TARGET")]
        target: Option<String>,
        /// Run only local heuristics; do not send code to a model
        #[arg(long)]
        offline: bool,
        /// Fail with non-zero exit code if findings meet or exceed severity (P0, P1, P2)
        #[arg(long, value_name = "SEVERITY")]
        fail_on: Option<String>,
        /// Output format: text (default), json, or markdown
        #[arg(long, default_value = "text", value_parser = ["text", "json", "markdown"])]
        format: String,
        /// Minimum confidence threshold for findings (0.0 to 1.0)
        #[arg(long, default_value_t = 0.70)]
        confidence_threshold: f64,
        /// Maximum number of findings to report
        #[arg(long, default_value_t = 50)]
        max_findings: usize,
        /// Optional path to write output report to
        #[arg(short, long)]
        out: Option<PathBuf>,
    },

    /// Prune stale sessions, artifacts, and caches per retention policy (bd-cv653.7.11)
    #[command(name = "gc")]
    Gc {
        /// Retention window (e.g. 30d, 7d, 24h, or integer days; default: 30d)
        #[arg(long, default_value = "30d")]
        older_than: String,
        /// Number of most recent prunable sessions to preserve per project; named/pinned sessions are always kept and do not consume a slot (default: 5)
        #[arg(long, default_value_t = 5)]
        keep_last: usize,
        /// Include extension transpile caches and temporary runtime caches
        #[arg(long, default_value_t = true)]
        caches: bool,
        /// Perform dry run: analyze and print the reclamation plan without modifying disk (default: true)
        #[arg(long)]
        dry_run: bool,
        /// Confirm destructive sweep and move pruned items to trash
        #[arg(long, short = 'y')]
        yes: bool,
        /// Empty the trash directory permanently
        #[arg(long)]
        empty_trash: bool,
        /// Restore a previously trashed session by filename or ID
        #[arg(long)]
        restore: Option<String>,
        /// Output format: text (default) or json
        #[arg(long, default_value = "text", value_parser = ["text", "json"])]
        format: String,
    },

    /// Preview the semantic context bundle Pi would use for a task
    #[command(name = "context-preview")]
    ContextPreview {
        /// Output format: text (default) or json
        #[arg(long, default_value = "text", value_parser = ["text", "json"])]
        format: String,
        /// Bead ID to anchor the preview around
        #[arg(long)]
        bead: Option<String>,
        /// Changed path to anchor related context; repeatable
        #[arg(long = "changed-path", action = clap::ArgAction::Append)]
        changed_paths: Vec<String>,
        /// Failing command to match validation context
        #[arg(long = "failing-command")]
        failing_command: Option<String>,
        /// Maximum selected bundle items
        #[arg(long, default_value_t = 24)]
        max_items: usize,
        /// Maximum selected bundle bytes
        #[arg(long, default_value_t = 32 * 1024)]
        max_bytes: u64,
        /// Task query text used to score candidate context
        #[arg(trailing_var_arg = true)]
        query: Vec<String>,
    },

    /// Evaluate a normalized swarm progress SLO snapshot without live mutations
    #[command(name = "swarm-progress")]
    SwarmProgress {
        /// Normalized ProgressSloEvaluationInput JSON to evaluate
        #[arg(long)]
        input: String,
        /// Optional operator baseline; must match input.time_window.comparison_baseline
        #[arg(long)]
        since: Option<String>,
        /// Output format for stdout when no output path is supplied
        #[arg(long, default_value = "text", value_parser = ["text", "json"])]
        format: String,
        /// Write schema-governed progress SLO JSON; refuses to overwrite
        #[arg(long = "out-json")]
        out_json: Option<String>,
        /// Write concise progress SLO text; refuses to overwrite
        #[arg(long = "out-text")]
        out_text: Option<String>,
    },

    /// Preview an offline swarm replay trace and policy comparison
    #[command(name = "swarm-replay-preview")]
    SwarmReplayPreview {
        /// Normalized pi.swarm.replay_trace.v1 JSON to replay
        #[arg(long)]
        trace: String,
        /// Baseline policy to compare; repeatable, defaults to all built-in policies
        #[arg(long = "policy", action = clap::ArgAction::Append)]
        policies: Vec<String>,
        /// Output format for stdout when no output path is supplied
        #[arg(long, default_value = "text", value_parser = ["text", "json"])]
        format: String,
        /// Write schema-governed preview JSON; refuses to overwrite
        #[arg(long = "out-json")]
        out_json: Option<String>,
        /// Write concise preview text; refuses to overwrite
        #[arg(long = "out-text")]
        out_text: Option<String>,
        /// Override generation timestamp for deterministic fixtures
        #[arg(long = "generated-at")]
        generated_at: Option<String>,
    },

    /// Inspect and mutate validation-broker slot leases
    #[command(name = "validation-broker")]
    ValidationBroker {
        #[command(subcommand)]
        command: ValidationBrokerCommand,
    },

    /// List installed packages
    List,

    /// Open configuration UI
    Config {
        /// Print configuration summary as text (non-interactive)
        #[arg(long)]
        show: bool,
        /// Print path and precedence details only
        #[arg(long)]
        paths: bool,
        /// Print configuration details as JSON
        #[arg(long)]
        json: bool,
    },

    /// Diagnose native environment health
    Doctor {
        /// Output format: text (default), json, markdown
        #[arg(long, default_value = "text")]
        format: String,
        /// Automatically fix safe issues (missing dirs, permissions)
        #[arg(long)]
        fix: bool,
        /// Run native categories: config,dirs,auth,shell,sessions,swarm (swarm is opt-in)
        #[arg(long, value_parser = reject_extension_doctor_categories)]
        only: Option<String>,
    },

    /// Migrate session files from JSONL v1 to v2 segment format
    /// Show provider usage/quota state (bd-cv653.7.4)
    Usage {
        /// Output format: text (default) or json
        #[arg(long, default_value = "text", value_parser = ["text", "json"])]
        format: String,
        /// Force live reads (skip the 60s cache)
        #[arg(long)]
        refresh: bool,
    },

    /// Serve the agent session over a Web interface via WebSocket frame diffs (bd-cv653.10.1)
    Web {
        /// Port to bind web server (default: 8080)
        #[arg(long, default_value_t = 8080)]
        port: u16,
        /// Network interface binding mode: loopback (default), tailscale, lan
        #[arg(long, default_value = "loopback", value_parser = ["loopback", "tailscale", "lan"])]
        bind: String,
        /// Connect in view-only mode (disallows input from web clients)
        #[arg(long)]
        view_only: bool,
        /// Maximum concurrent connected web viewers (default: 4)
        #[arg(long, default_value_t = 4)]
        max_viewers: usize,
    },

    /// Visual component gallery harness (bd-cv653.9.10)
    Gallery {
        /// Output format: text (default) or json
        #[arg(long, default_value = "text", value_parser = ["text", "json"])]
        format: String,
    },

    Migrate {
        /// Path to specific session JSONL file (or directory to migrate all)
        path: String,
        /// Dry-run: validate migration without persisting changes
        #[arg(long)]
        dry_run: bool,
    },
}

#[derive(Subcommand, Debug)]
pub enum ValidationBrokerCommand {
    /// Print current slot-store status without mutating it
    Status {
        /// Append-only validation slot JSONL store
        #[arg(long)]
        store: String,
        /// Output format when no output path is supplied
        #[arg(long, default_value = "text", value_parser = ["text", "json"])]
        format: String,
        /// Write schema-governed JSON; refuses to overwrite
        #[arg(long = "out-json")]
        out_json: Option<String>,
        /// Write concise text; refuses to overwrite
        #[arg(long = "out-text")]
        out_text: Option<String>,
        /// Override report timestamp for deterministic fixtures
        #[arg(long = "generated-at")]
        generated_at: Option<String>,
    },

    /// Plan whether to run, narrow, wait, coalesce, or surface a blocker
    Plan {
        /// ValidationAdmissionRequestContext JSON
        #[arg(long)]
        request: String,
        /// ValidationBrokerInputSnapshot JSON
        #[arg(long)]
        inputs: String,
        /// Append-only validation slot JSONL store to inspect
        #[arg(long)]
        store: String,
        /// Optional ValidationAdmissionPolicy JSON
        #[arg(long)]
        policy: Option<String>,
        /// Output format when no output path is supplied
        #[arg(long, default_value = "text", value_parser = ["text", "json"])]
        format: String,
        /// Write schema-governed JSON; refuses to overwrite
        #[arg(long = "out-json")]
        out_json: Option<String>,
        /// Write concise text; refuses to overwrite
        #[arg(long = "out-text")]
        out_text: Option<String>,
        /// Override report timestamp for deterministic fixtures
        #[arg(long = "generated-at")]
        generated_at: Option<String>,
    },

    /// Acquire a slot by appending an active lease record
    Acquire {
        /// ValidationSlotRequest JSON
        #[arg(long)]
        request: String,
        /// Append-only validation slot JSONL store
        #[arg(long)]
        store: String,
        /// Lease start timestamp in UTC RFC3339
        #[arg(long = "started-at")]
        started_at: String,
        /// Lease expiry timestamp in UTC RFC3339
        #[arg(long = "expires-at")]
        expires_at: String,
        /// Output format when no output path is supplied
        #[arg(long, default_value = "text", value_parser = ["text", "json"])]
        format: String,
        /// Write schema-governed JSON; refuses to overwrite
        #[arg(long = "out-json")]
        out_json: Option<String>,
        /// Write concise text; refuses to overwrite
        #[arg(long = "out-text")]
        out_text: Option<String>,
    },

    /// Renew a slot owned by the caller
    Renew {
        /// Append-only validation slot JSONL store
        #[arg(long)]
        store: String,
        /// Slot ID to renew
        #[arg(long = "slot-id")]
        slot_id: String,
        /// Owning agent name
        #[arg(long)]
        owner: String,
        /// New heartbeat timestamp in UTC RFC3339
        #[arg(long = "heartbeat-at")]
        heartbeat_at: String,
        /// New expiry timestamp in UTC RFC3339
        #[arg(long = "expires-at")]
        expires_at: String,
        /// Output format when no output path is supplied
        #[arg(long, default_value = "text", value_parser = ["text", "json"])]
        format: String,
        /// Write schema-governed JSON; refuses to overwrite
        #[arg(long = "out-json")]
        out_json: Option<String>,
        /// Write concise text; refuses to overwrite
        #[arg(long = "out-text")]
        out_text: Option<String>,
    },

    /// Release a slot owned by the caller
    Release {
        /// Append-only validation slot JSONL store
        #[arg(long)]
        store: String,
        /// Slot ID to release
        #[arg(long = "slot-id")]
        slot_id: String,
        /// Owning agent name
        #[arg(long)]
        owner: String,
        /// Release timestamp in UTC RFC3339
        #[arg(long)]
        at: String,
        /// Release reason
        #[arg(long)]
        reason: String,
        /// Output format when no output path is supplied
        #[arg(long, default_value = "text", value_parser = ["text", "json"])]
        format: String,
        /// Write schema-governed JSON; refuses to overwrite
        #[arg(long = "out-json")]
        out_json: Option<String>,
        /// Write concise text; refuses to overwrite
        #[arg(long = "out-text")]
        out_text: Option<String>,
    },
}

#[derive(Subcommand, Debug, Clone, PartialEq, Eq)]
pub enum RulesCommands {
    /// List configured stream rules
    List {
        /// Show global rules in addition to project rules
        #[arg(long)]
        global: bool,
    },
    /// Add a new stream rule
    Add {
        /// Rule identifier (e.g. no-box-leak)
        #[arg(short, long)]
        id: String,
        /// Rule display name
        #[arg(short, long)]
        name: String,
        /// Matching regex pattern
        #[arg(short, long)]
        pattern: String,
        /// Reminder directive body injected on match
        #[arg(short, long)]
        body: String,
        /// Save to global settings (~/.pi/agent/stream-rules.json) instead of project
        #[arg(long)]
        global: bool,
        /// Optional turn cooldown in turns
        #[arg(long)]
        cooldown: Option<usize>,
    },
    /// Remove a stream rule by ID
    Remove {
        /// Rule ID
        id: String,
    },
    /// Test a regex pattern or existing rule against sample text
    Test {
        /// Regex pattern or rule ID
        pattern: String,
        /// Sample text to test against
        sample: String,
    },
    /// Export stream rules as JSON
    Export,
    /// Import stream rules from JSON file or stdin
    Import {
        /// File path or "-" for stdin
        path: String,
        /// Import to global rules
        #[arg(long)]
        global: bool,
    },
}

#[derive(Subcommand, Debug, Clone, PartialEq, Eq)]
pub enum GrievancesCommands {
    /// List recorded grievances
    List,
    /// Record a user complaint / grievance
    Add {
        /// Complaint description
        complaint: String,
    },
    /// Forge a stream rule from a grievance
    ForgeRule {
        /// Grievance ID
        id: String,
    },
}

impl Cli {
    /// Get file arguments (prefixed with @)
    pub fn file_args(&self) -> Vec<&str> {
        self.args
            .iter()
            .filter(|a| a.starts_with('@'))
            .map(|a| a.strip_prefix('@').unwrap_or(a))
            .collect()
    }

    /// Get message arguments (not prefixed with @)
    pub fn message_args(&self) -> Vec<&str> {
        self.args
            .iter()
            .filter(|a| !a.starts_with('@'))
            .map(String::as_str)
            .collect()
    }

    /// Get enabled tools as a list
    pub fn enabled_tools(&self) -> Vec<&str> {
        if self.no_tools {
            vec![]
        } else {
            let mut seen = HashSet::new();
            self.tools
                .split(',')
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .filter(|name| seen.insert(*name))
                .collect()
        }
    }
}
