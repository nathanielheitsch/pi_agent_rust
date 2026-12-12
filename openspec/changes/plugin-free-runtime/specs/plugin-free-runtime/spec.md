# plugin-free-runtime Specification

## Purpose

Specify the normal Rust Pi executable's boundary around third-party Pi extensions while preserving independent native and declarative product surfaces.

## ADDED Requirements

### Requirement: Normal binary does not discover or execute extensions

The normal Rust Pi binary MUST NOT discover, resolve, parse for loading, prewarm, or execute a third-party Pi extension from project-local, user-global, package, environment-selected, or other ambient configuration, in any supported launch mode.

#### Scenario: Project extension fixture is inert in every launch mode

- **WHEN** a temporary project contains a third-party extension source with a top-level sentinel write and project settings or an extension discovery directory referring to it
- **AND** the normal binary is launched through interactive startup, text/print startup, RPC, and ACP entrypoints where supported by the binary
- **THEN** the sentinel is absent after each launch
- **AND** no extension runtime, extension provider, extension command, or extension-contributed tool is mounted
- **AND** launch does not require an extension-disable switch

#### Scenario: Global or installed package extension fixture is inert

- **WHEN** user-global settings, package metadata, or an environment-selected config/package root refers to an installed extension with the same inert sentinel behavior
- **AND** any normal binary launch mode is used
- **THEN** no extension source is resolved or executed and the sentinel remains absent
- **AND** package-backed skills, prompts, and themes remain independently discoverable.

### Requirement: Normal binary has no supported explicit extension loader

The normal binary MUST NOT expose a supported option, subcommand, forwarded extension-specific argument, or configuration route that loads third-party Pi extensions. Former explicit loader options MUST fail clearly as unsupported usage rather than being silently ignored or routed to another parser.

#### Scenario: Former explicit loader options are rejected

- **WHEN** a user invokes the binary with `-e` or `--extension`, or supplies extension-only policy/loader switches that are removed from the CLI contract
- **THEN** argument parsing reports a usage error identifying the unsupported option
- **AND** no extension discovery, package resolution, marker write, or runtime startup occurs.

#### Scenario: Unknown extension arguments do not reach a loader

- **WHEN** the command line contains an argument that the legacy pre-parser would have forwarded as an extension flag
- **THEN** normal CLI parsing reports the argument as unknown (unless it is a documented native option)
- **AND** no extension source is loaded or executed.

### Requirement: Native and declarative Pi behavior remains available

Removing executable extensions MUST NOT disable native tools, MCP, declarative resources, native providers, session persistence, or supported launch modes.

#### Scenario: Native tools and fold behavior remain available

- **WHEN** a normal session is created without extensions
- **THEN** native `read` and `hashline_edit` remain usable
- **AND** the native fold policy and fold/unfold session workflow remain available
- **AND** no extension-provided replacement is required.

#### Scenario: MCP and declarative resources remain available

- **WHEN** a project/global MCP configuration and declarative skill, prompt-template, or theme resources are present
- **THEN** normal MCP discovery/server tool mounting and declarative resource loading continue to work
- **AND** these surfaces do not depend on extension discovery or extension-contributed MCP declarations.

#### Scenario: Providers and sessions remain available

- **WHEN** a user selects a built-in provider/model and creates, saves, or resumes a normal session
- **THEN** provider selection and session persistence behave as before, without starting an extension runtime.

### Requirement: Package commands do not manage executable extension packages

The normal binary MUST NOT invoke a generic package installer, updater, or
uninstaller. Installed declarative resources remain available through configured
local sources without executing package lifecycle operations. Independent library
APIs are outside this executable requirement.

#### Scenario: Generic package lifecycle commands are rejected without side effects

- **WHEN** a user invokes the retired generic `install`, `update`, or `remove` command
- **THEN** parsing reports unsupported usage before workspace trust, extension
  index lookup, package discovery, config writes, or npm/Git subprocesses.

#### Scenario: Retained package inventory is native-only

- **WHEN** a user lists configured declarative sources
- **THEN** only settings-backed sources and filters are shown, distinguished by
  scope, with project data available only after native workspace trust
- **AND** no installed-path, package metadata, or extension scan is performed.

Operators can edit the selected settings file directly to remove a source
without uninstalling its files.

### Requirement: Separate eval and runtime decisions

The plugin-free binary change MUST NOT imply that all QuickJS usage is removed. The separate `eval` concern remains independently scoped; this change makes no claim about deleting QuickJS or extension-related library files.

#### Scenario: Eval stays outside the extension guarantee

- **WHEN** the separately enabled native product `eval` capability is used
- **THEN** its behavior is governed by its own implementation and policy
- **AND** it does not restore an explicit third-party Pi extension loader in the normal binary.
