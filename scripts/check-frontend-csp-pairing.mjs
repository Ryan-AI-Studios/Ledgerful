#!/usr/bin/env node
// Check that the frontend's committed CSP script-hash manifest equals the engine's vendored copy.
//
// Usage: node scripts/check-frontend-csp-pairing.mjs <frontend-checkout-dir> [<engine-manifest-path>]
//   frontend file: <frontend-checkout-dir>/.csp/csp-script-hashes.json
//   engine file (default): src/commands/web/server/csp_script_hashes.json, resolved from this script.
//
// Both manifests are validated before they are compared: the root is an object, `routes` is a
// non-empty object whose values are arrays of canonical `sha256-<base64 of 32 bytes>` tokens, and
// `union` is a non-empty array of such tokens equal, as a set, to every route hash. The comparison
// is on parsed data (route keys as a set, each hash list and the union as sorted sets), so key
// order, list order and CRLF line endings do not matter.
//
// Exit 0: equal. Exit 1: both valid, they differ. Exit 2: a file is missing, unreadable, unparsable,
// malformed or internally inconsistent (on either side, including both sides malformed alike).
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const defaultEngine = path.join(here, '..', 'src', 'commands', 'web', 'server', 'csp_script_hashes.json');
// Standard base64 of exactly 32 bytes: 43 data characters (the last one with zero trailing bits) and one '='.
const TOKEN_RE = /^sha256-[A-Za-z0-9+/]{42}[AEIMQUYcgkosw048]=$/;
const MAX_LISTED = 8;

class ManifestError extends Error {}

function load(side, file) {
  let text;
  try {
    text = fs.readFileSync(file, 'utf8');
  } catch (err) {
    throw new ManifestError(`${side} manifest: cannot read ${file}: ${err.code ?? err.message}`);
  }
  let doc;
  try {
    doc = JSON.parse(text);
  } catch (err) {
    throw new ManifestError(`${side} manifest: invalid JSON in ${file}: ${err.message}`);
  }
  return validate(side, doc);
}

function checkTokens(side, where, list) {
  if (!Array.isArray(list)) {
    throw new ManifestError(`${side} manifest: ${where} must be an array`);
  }
  for (const item of list) {
    if (typeof item !== 'string') {
      throw new ManifestError(`${side} manifest: ${where} holds a non-string entry`);
    }
    if (!TOKEN_RE.test(item)) {
      throw new ManifestError(`${side} manifest: ${where} holds a non-canonical sha256 token ${JSON.stringify(item)}`);
    }
  }
  return new Set(list);
}

function validate(side, doc) {
  if (doc === null || typeof doc !== 'object' || Array.isArray(doc)) {
    throw new ManifestError(`${side} manifest: root must be a JSON object`);
  }
  const { routes, union } = doc;
  if (routes === undefined) {
    throw new ManifestError(`${side} manifest: missing routes`);
  }
  if (routes === null || typeof routes !== 'object' || Array.isArray(routes)) {
    throw new ManifestError(`${side} manifest: routes must be an object`);
  }
  const names = Object.keys(routes);
  if (names.length === 0) {
    throw new ManifestError(`${side} manifest: routes has zero route entries`);
  }
  const routeSets = new Map();
  const all = new Set();
  for (const name of names) {
    const set = checkTokens(side, `route ${JSON.stringify(name)}`, routes[name]);
    routeSets.set(name, set);
    for (const h of set) all.add(h);
  }
  if (union === undefined) {
    throw new ManifestError(`${side} manifest: missing union`);
  }
  const unionSet = checkTokens(side, 'union', union);
  if (unionSet.size === 0) {
    throw new ManifestError(`${side} manifest: union is empty`);
  }
  const missing = [...all].filter((h) => !unionSet.has(h));
  const extra = [...unionSet].filter((h) => !all.has(h));
  if (missing.length || extra.length) {
    throw new ManifestError(
      `${side} manifest: union is not the set of route hashes (${missing.length} route hash(es) missing from union, ${extra.length} union hash(es) in no route)`,
    );
  }
  return { routes: routeSets, union: unionSet };
}

const sorted = (set) => [...set].sort();
const sameSet = (a, b) => a.size === b.size && [...a].every((x) => b.has(x));
const show = (set) => (set ? `[${sorted(set).join(', ')}]` : '<absent>');

function main(argv) {
  const [frontendDir, enginePath = defaultEngine] = argv;
  if (!frontendDir) {
    process.stderr.write('usage: node scripts/check-frontend-csp-pairing.mjs <frontend-checkout-dir> [<engine-manifest-path>]\n');
    return 2;
  }
  const frontendPath = path.join(frontendDir, '.csp', 'csp-script-hashes.json');
  let engine;
  let frontend;
  try {
    engine = load('engine', enginePath);
    frontend = load('frontend', frontendPath);
  } catch (err) {
    if (err instanceof ManifestError) {
      process.stderr.write(`error: ${err.message}\n`);
      return 2;
    }
    throw err;
  }

  const names = [...new Set([...engine.routes.keys(), ...frontend.routes.keys()])].sort();
  const differ = names.filter((n) => {
    const a = engine.routes.get(n);
    const b = frontend.routes.get(n);
    return !a || !b || !sameSet(a, b);
  });
  const onlyEngine = sorted(engine.union).filter((h) => !frontend.union.has(h));
  const onlyFrontend = sorted(frontend.union).filter((h) => !engine.union.has(h));

  if (differ.length === 0 && onlyEngine.length === 0 && onlyFrontend.length === 0) {
    process.stdout.write(
      `ok: frontend CSP manifest matches the engine manifest (${engine.routes.size} routes, ${engine.union.size} union hashes)\n`,
    );
    return 0;
  }
  const lines = [`error: frontend CSP manifest differs from the engine manifest: ${differ.length} route(s) differ`];
  for (const n of differ.slice(0, MAX_LISTED)) {
    lines.push(`  ${n}: engine ${show(engine.routes.get(n))} frontend ${show(frontend.routes.get(n))}`);
  }
  if (differ.length > MAX_LISTED) {
    lines.push(`  ... and ${differ.length - MAX_LISTED} more route(s)`);
  }
  lines.push(`  union: ${onlyEngine.length} only in engine, ${onlyFrontend.length} only in frontend`);
  lines.push(
    'Refresh the pair by the recipe in docs/package-distribution.md ("Embedded dashboard pairing"): edit the pin file, rebuild, copy the manifest, run this guard.',
  );
  process.stderr.write(`${lines.join('\n')}\n`);
  return 1;
}

process.exitCode = main(process.argv.slice(2));
