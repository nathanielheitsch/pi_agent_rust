# Installed Local Declarative Resources

At startup, Pi resolves declarative resources from package directories that are already present on
local disk and declared in `settings.json`. Startup discovery is local-only: it does not run npm or
git, fetch remote sources, or install/update package contents. Executable `pi install` and `pi update`
commands are unavailable; provision resources outside Pi, then declare their local paths.

`pi list` shows configured declarative package sources and filters, not verified installed files.
There is no `pi remove` command. To stop using a resource, manually remove its entry from the
appropriate `settings.json` `packages` array.
This only changes configuration: it does not uninstall or delete package files. Remove those files
separately with your normal file-management tools if desired; no uninstall operation is provided.

## Local Configuration

Use a local directory path in the `packages` array. Paths are interpreted relative to the settings
file's scope:

```json
{
  "packages": [
    "./packages/research-resources",
    {
      "source": "./packages/team-resources",
      "skills": ["review"],
      "prompts": ["welcome.md"],
      "themes": []
    }
  ]
}
```

A configured path must already exist locally. Pi does not use npm or git to provision a missing
package at startup.

## Resource Discovery

For each existing local package root, Pi discovers declarative resources from its `package.json`
`pi` section or conventional directories:

- `skills/`
- `prompts/`
- `themes/`

A `pi` manifest may list those resource paths explicitly. Filters in a package object can select
resources by relative path; an omitted field leaves that resource type unfiltered, while an empty
array enables none of that type.

## Filter Patterns

Filter values can be strings or arrays with optional prefixes:

- `pattern` → include matches (if any include patterns exist)
- `!pattern` → exclude matches
- `+pattern` → force include (exact path match)
- `-pattern` → force exclude (exact path match)

For example, `"skills": ["review/*", "!review/experimental/*"]` selects a subset of a local
package's resources.

## Deterministic Lockfile and Provenance Verification (Library API)

Package-manager library consumers can write a deterministic lockfile after explicit verification:

- Project scope: `.pi/packages.lock.json`
- User scope: `~/.pi/agent/packages.lock.json`

Lock entries are sorted deterministically and include the identity, source and source kind, resolved
provenance, content digest, and trust state. Verification is fail-closed when trusted provenance or
digest does not match; pinned npm versions and git refs must match their recorded provenance.

Unpinned update operations through the library may accept provenance or digest rotation and record it
as a trusted update. These are library semantics, not executable `pi install` or `pi update` commands.

### Trust Transition Audit Artifact

Library consumers append trust-state transitions as JSONL audit events:

- Project scope: `.pi/package-trust-audit.jsonl`
- User scope: `~/.pi/agent/package-trust-audit.jsonl`

Each event records action (`install`, `update`, `remove`), scope, identity, source,
`from_state`, `to_state`, deterministic reason codes, and optional remediation guidance.
