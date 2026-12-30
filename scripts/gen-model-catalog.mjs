#!/usr/bin/env node

// Optional upgrade candidate only. The Rust build and runtime consume the
// checked-in vendor/pi-models/models.json without running this tool.
// The pinned upstream MODELS artifact is newer than the vendored snapshot;
// expect drift. Review all changes separately from format migrations.
//
// LOCAL OVERLAY (never regress pi-local entries)
//   pi-local-only entries and pi-curated overrides of upstream entries live in
//   scripts/models.local.json and are layered on top with LOCAL PRECEDENCE, so
//   a regenerate can never drop or mangle them. Today that overlay holds:
//     - the gh #115 z.ai GLM-5.1 / GLM-5.2 entries (curated cost + coding
//       endpoint; upstream ships them at 0 cost) and minimax / minimax-cn
//       MiniMax-M3 (curated cost + 1M context; upstream ships 512k @ different
//       cost), and
//     - the pi-only google-antigravity / google-gemini-cli native-adapter
//       providers, which upstream does not carry at all.
//
// USAGE
//   node scripts/gen-model-catalog.mjs              # JSON candidate on stdout
//   node scripts/gen-model-catalog.mjs --out FILE   # create a new candidate file
//   node scripts/gen-model-catalog.mjs --check FILE # compare catalog data, ignoring key order

import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, resolve as resolvePath } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const HERE = dirname(fileURLToPath(import.meta.url));
const require = createRequire(import.meta.url);

const UPSTREAM_PKG = "@earendil-works/pi-ai";
const LOCAL_OVERLAY = resolvePath(HERE, "models.local.json");

function parseArgs(argv) {
  const args = { out: null, check: null };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (a === "--out") args.out = argv[++i];
    else if (a === "--check") args.check = argv[++i];
    else if (a === "-h" || a === "--help") args.help = true;
    else throw new Error(`Unknown argument: ${a}`);
  }
  return args;
}

function isPlainObject(v) {
  return v !== null && typeof v === "object" && !Array.isArray(v);
}

// Deep merge with `over` (local) winning over `base` (upstream).
function deepMerge(base, over) {
  if (!isPlainObject(base) || !isPlainObject(over)) return structuredClone(over);
  const out = structuredClone(base);
  for (const [k, v] of Object.entries(over)) {
    out[k] = isPlainObject(v) && isPlainObject(out[k]) ? deepMerge(out[k], v) : structuredClone(v);
  }
  return out;
}

function resolveDistDir() {
  // Standard module resolution (real Node honors the "." export -> dist/index.js).
  try {
    return dirname(require.resolve(UPSTREAM_PKG));
  } catch {
    /* fall through */
  }
  // Fallback: the local node_modules layout (portable across Node/Bun even when
  // the package's `exports` map blocks bare specifier resolution).
  const guess = resolvePath(HERE, "node_modules", ...UPSTREAM_PKG.split("/"), "dist");
  if (existsSync(guess)) return guess;
  throw new Error(`Cannot locate ${UPSTREAM_PKG}; run 'npm --prefix scripts ci' first`);
}

async function loadUpstreamCatalog() {
  // The catalog ships as a baked artifact. The package's runtime API
  // (createModels()/getModels()) is instance-based and needs provider
  // registration; the baked `MODELS` export is the deterministic source.
  const distDir = resolveDistDir();
  const artifact = resolvePath(distDir, "models.generated.js");
  const mod = await import(pathToFileURL(artifact).href);
  if (!mod.MODELS) throw new Error(`${UPSTREAM_PKG} did not export MODELS from ${artifact}`);
  let version = "unknown";
  try {
    version = JSON.parse(readFileSync(resolvePath(distDir, "..", "package.json"), "utf8")).version;
  } catch {
    /* best effort */
  }
  return { models: mod.MODELS, version };
}

function loadLocalOverlay() {
  const parsed = JSON.parse(readFileSync(LOCAL_OVERLAY, "utf8"));
  // Accept either { providers: {...} } or a bare { provider: {...} } map.
  const providers = parsed.providers ?? parsed;
  const out = {};
  for (const [k, v] of Object.entries(providers)) {
    if (k.startsWith("_")) continue; // skip _README / _comment keys
    out[k] = v;
  }
  return out;
}

function mergeCatalogs(upstream, local) {
  const out = structuredClone(upstream);
  for (const [provider, models] of Object.entries(local)) {
    out[provider] ??= {};
    for (const [id, model] of Object.entries(models)) {
      out[provider][id] = deepMerge(out[provider][id] ?? {}, model);
    }
  }
  return out;
}

// Keep all metadata, including fields the Rust registry does not yet read.
function emitCatalog(merged) {
  return JSON.stringify(merged, (_, value) => {
    if (!isPlainObject(value)) return value;
    return Object.fromEntries(Object.keys(value).sort().map((key) => [key, value[key]]));
  }, 2) + "\n";
}

async function main() {
  const args = parseArgs(process.argv.slice(2));
  if (args.help) {
    process.stdout.write(
      readFileSync(fileURLToPath(import.meta.url), "utf8")
        .split("\n")
        .filter((l) => l.startsWith("//"))
        .join("\n") + "\n",
    );
    return;
  }

  const { models: upstream, version } = await loadUpstreamCatalog();
  const local = loadLocalOverlay();
  const merged = mergeCatalogs(upstream, local);

  const upstreamProviders = Object.keys(upstream).length;
  const upstreamModels = Object.values(upstream).reduce((n, m) => n + Object.keys(m).length, 0);
  const localProviders = Object.keys(local).length;
  const localModels = Object.values(local).reduce((n, m) => n + Object.keys(m).length, 0);
  const mergedProviders = Object.keys(merged).length;
  const mergedModels = Object.values(merged).reduce((n, m) => n + Object.keys(m).length, 0);

  const json = emitCatalog(merged);

  process.stderr.write(
    `[gen-model-catalog] upstream ${UPSTREAM_PKG}@${version}: ${upstreamProviders} providers / ${upstreamModels} models\n` +
      `[gen-model-catalog] local overlay: ${localProviders} providers / ${localModels} models\n` +
      `[gen-model-catalog] merged (upstream u local): ${mergedProviders} providers / ${mergedModels} models\n`,
  );

  if (args.check !== null) {
    let current = "";
    try {
      current = readFileSync(args.check, "utf8");
    } catch {
      process.stderr.write(`[gen-model-catalog] --check target not found: ${args.check}\n`);
      process.exit(1);
    }
    if (emitCatalog(JSON.parse(current)) === json) {
      process.stderr.write(`[gen-model-catalog] in sync: ${args.check}\n`);
      process.exit(0);
    }
    process.stderr.write(
      `[gen-model-catalog] DRIFT: ${args.check} differs from generated output\n`,
    );
    process.exit(1);
  }

  if (args.out) {
    writeFileSync(args.out, json, { flag: "wx" });
    process.stderr.write(`[gen-model-catalog] wrote ${args.out}\n`);
  } else {
    process.stdout.write(json);
  }
}

main().catch((err) => {
  process.stderr.write(`[gen-model-catalog] ERROR: ${err?.stack || err}\n`);
  process.exit(1);
});
