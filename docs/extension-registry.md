# Extension Registry and Local Index

This document describes the extension-index library's offline-first discovery data and local on-disk index.

Historical commands `pi search`, `pi info`, `pi update-index`, `pi install`, and `pi update` are retired
or unavailable. Do not use them as working alternatives. The extension-index library retains search
and refresh APIs, and package-manager library consumers may resolve index aliases; the executable CLI
does not expose package install or update commands.

Key goals:
- No central server: data comes from public backends (npm + GitHub) plus curated seed data shipped
  with the Pi binary.
- Offline-first: discovery must work on first run with zero network access.
- Fail-open: library search uses the seed or cached data when remote refresh fails.

## Concepts

### Index

The **index** is a single JSON file containing a list of extension descriptors + metadata, suitable
for local (client-side) search.

Default location:
- `~/.pi/agent/extension-index.json`
- Override via `PI_EXTENSION_INDEX_PATH`

### Seed Index (Bundled)

Pi ships a **seed index** embedded in the binary at compile time. It provides:
- Immediate results on first run (no "please wait")
- A useful offline experience
- A stable fallback if a refresh fails or cache becomes corrupt

The seed index is updated with each Pi release.

### Cache (User Machine)

Pi writes a cached index to disk after refreshing from remote sources. Pi prefers the cache when it
is valid, but will transparently fall back to seed on errors.

## Data Sources

Pi merges multiple sources into a single index:

1. **npm registry search**
   - Find packages with keywords like `pi-extension` / `pi-agent-extension`.
   - Populate: package name, version, description, repository URL, last publish date.

2. **GitHub search**
   - Search repositories by topic (e.g. `topic:pi-extension`) and/or query terms.
   - Populate: repo name, description, stars, last updated, repo URL.

3. **Curated manifest (Pi-maintained)**
   - A static list of known-good extensions (high-signal, tested, pinned).
   - This is the primary content for the seed index shipped in the binary.

## Schema: `pi.ext.index.v1`

`extension-index.json` uses a versioned schema so future changes are explicit and migratable.

Example:

```json
{
  "schema": "pi.ext.index.v1",
  "version": 1,
  "generatedAt": "2026-02-06T08:00:00Z",
  "lastRefreshedAt": "2026-02-06T08:00:00Z",
  "entries": [
    {
      "id": "npm/checkpoint-pi",
      "name": "checkpoint-pi",
      "description": "Checkpoint and restore your Pi sessions",
      "tags": ["npm", "extension"],
      "license": "MIT",
      "source": {
        "type": "npm",
        "package": "checkpoint-pi",
        "version": "1.2.3",
        "url": "https://www.npmjs.com/package/checkpoint-pi"
      },
      "installSource": "npm:checkpoint-pi@1.2.3"
    }
  ]
}
```

Field notes:
- `id`: globally unique identifier within the index (stable key).
- `name`: primary display identifier (often npm package name or repo name).
- `installSource`: optional source identifier retained for package-manager library consumers (e.g.
  `npm:pkg@ver` or `git:https://github.com/org/repo@ref`). It does not imply an available CLI install
  command.

## Refresh Strategy

### When To Refresh

- Library consumers may refresh a missing or stale cache; the former `pi update-index` CLI command is
  retired and unavailable.

### Failure Semantics (Critical)

Refreshing is best-effort for library consumers:
- Network errors do not fail local index searches.
- If refresh fails, consumers continue using the cached index (if present) or seed data.

## Corruption Handling
- Warn (non-fatal).
- Fall back to seed index.
- Overwrite cache on next successful refresh.

## Search Algorithm (Client-Side)

Search is computed locally over cached data:
- Tokenize the user query on whitespace.
- Weighted scoring:
  - Name matches: highest weight
  - Tag matches: medium
  - Description matches: lower
- Tie-breakers:
  - Prefer entries with `installSource`
  - Prefer higher-quality signals (future: conformance tier, stars, downloads, recency)

The goal is "good enough" relevance without pulling in a heavy fuzzy-matching dependency.

## Index Source Resolution

The index library resolves a unique id/name to its `installSource` for consumers that use the
package-manager APIs. The executable CLI does not expose `pi install` or `pi update`.

Resolution rules:
1. Exact match (case-insensitive) on `name`
2. Exact match (case-insensitive) on `id`
3. Provider-specific aliases (e.g. `npm/<name>`)

If multiple entries match, library consumers should use an explicit `npm:` or `git:` source string.

## Current Runtime Wiring

- `src/extension_index.rs` implements the local schema, bundled seed loading, cache staleness checks,
  search scoring, id/name source resolution, and remote refresh adapters for npm + GitHub.
- `src/config.rs` provides `Config::extension_index_path()` with `PI_EXTENSION_INDEX_PATH` override.
- The former `pi update-index` command performed a best-effort remote refresh and wrote the merged
  cache to the local extension-index path; that CLI entry point is retired.
