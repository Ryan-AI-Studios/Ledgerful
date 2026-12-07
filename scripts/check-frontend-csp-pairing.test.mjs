// Tests for scripts/check-frontend-csp-pairing.mjs.
// Run: node --test scripts/check-frontend-csp-pairing.test.mjs
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import crypto from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const script = path.join(here, 'check-frontend-csp-pairing.mjs');
const B64 = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/';

function tok(label) {
  return `sha256-${crypto.createHash('sha256').update(label).digest('base64')}`;
}

// A token whose last data character carries non-zero trailing bits (non-canonical base64).
function nonCanonical(label) {
  const t = tok(label);
  const last = t[t.length - 2];
  const bumped = B64[B64.indexOf(last) + 1];
  return `${t.slice(0, -2)}${bumped}=`;
}

function manifest(routes, union) {
  const u = union ?? [...new Set(Object.values(routes).flat())];
  return { routes, union: u };
}

const A = tok('a');
const B = tok('b');
const C = tok('c');
const D = tok('d');
const BASE = { '/': [A, B], '/changes': [C] };

// engine and frontend are objects (serialised as JSON), strings (written verbatim) or null (absent).
function runPair(engine, frontend, { crlf = false } = {}) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'csp-pair-'));
  try {
    const feDir = path.join(dir, 'frontend');
    fs.mkdirSync(path.join(feDir, '.csp'), { recursive: true });
    const enginePath = path.join(dir, 'engine.json');
    const write = (file, value) => {
      if (value === null) return;
      let text = typeof value === 'string' ? value : `${JSON.stringify(value, null, 2)}\n`;
      if (crlf && file !== enginePath) text = text.replace(/\n/g, '\r\n');
      fs.writeFileSync(file, text);
    };
    write(enginePath, engine);
    write(path.join(feDir, '.csp', 'csp-script-hashes.json'), frontend);
    const r = spawnSync(process.execPath, [script, feDir, enginePath], { encoding: 'utf8' });
    return { status: r.status, out: `${r.stdout}${r.stderr}` };
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
}

function expectExit(r, code, pattern) {
  assert.equal(r.status, code, r.out);
  if (pattern) assert.match(r.out, pattern);
}

// exit 0
test('equal manifests pass and print the counts', () => {
  const r = runPair(manifest(BASE), manifest(BASE));
  expectExit(r, 0, /ok: frontend CSP manifest matches the engine manifest \(2 routes, 3 union hashes\)/);
});

test('reordered route keys and hash lists are equal', () => {
  const fe = { union: [C, B, A], routes: { '/changes': [C], '/': [B, A] } };
  expectExit(runPair(manifest(BASE), fe), 0);
});

test('a CRLF-encoded frontend file is equal', () => {
  expectExit(runPair(manifest(BASE), manifest(BASE), { crlf: true }), 0);
});

test('a route with an empty hash list is valid and equal', () => {
  const m = manifest({ ...BASE, '/empty': [] });
  expectExit(runPair(m, m), 0, /3 routes, 3 union hashes/);
});

// exit 1: both inputs valid and consistent
test('one changed route hash fails and names the route', () => {
  const fe = manifest({ '/': [A, D], '/changes': [C] });
  const r = runPair(manifest(BASE), fe);
  expectExit(r, 1, /1 route\(s\) differ/);
  assert.match(r.out, /^ {2}\/: engine \[/m);
  assert.match(r.out, /union: 1 only in engine, 1 only in frontend/);
  assert.match(r.out, /docs\/package-distribution\.md/);
});

test('a route missing on the frontend side fails', () => {
  const r = runPair(manifest(BASE), manifest({ '/': [A, B] }));
  expectExit(r, 1, /1 route\(s\) differ/);
  assert.match(r.out, /\/changes: engine \[.*\] frontend <absent>/);
});

test('a route missing on the engine side fails', () => {
  const r = runPair(manifest({ '/': [A, B] }), manifest(BASE));
  expectExit(r, 1, /\/changes: engine <absent> frontend \[/);
});

test('one extra hash on a route fails', () => {
  const r = runPair(manifest(BASE), manifest({ '/': [A, B], '/changes': [C, D] }));
  expectExit(r, 1, /union: 0 only in engine, 1 only in frontend/);
});

// exit 2: one input bad, and the message names the side
test('an empty union fails closed', () => {
  const bad = manifest({ '/': [] }, []);
  expectExit(runPair(bad, manifest(BASE)), 2, /error: engine manifest: .*union/);
});

test('zero routes fail closed', () => {
  expectExit(runPair(manifest(BASE), { routes: {}, union: [A] }), 2, /error: frontend manifest: .*route/);
});

test('absent routes fail closed', () => {
  expectExit(runPair({ union: [A] }, manifest(BASE)), 2, /error: engine manifest: .*routes/);
});

test('absent union fails closed', () => {
  expectExit(runPair(manifest(BASE), { routes: BASE }), 2, /error: frontend manifest: .*union/);
});

test('unparsable JSON fails closed', () => {
  expectExit(runPair(manifest(BASE), '{ "routes": '), 2, /error: frontend manifest: .*JSON/);
});

test('a missing file fails closed', () => {
  expectExit(runPair(manifest(BASE), null), 2, /error: frontend manifest: cannot read/);
});

test('a missing engine file fails closed', () => {
  expectExit(runPair(null, manifest(BASE)), 2, /error: engine manifest: cannot read/);
});

test('a non-object root fails closed', () => {
  expectExit(runPair([], manifest(BASE)), 2, /error: engine manifest: .*object/);
});

// exit 2: both inputs share the same defect (a pure set comparison would call them equal)
const shared = {
  'a route value that is not an array': manifest({ '/': A }, [A]),
  'an array entry that is not a string': manifest({ '/': [1] }, [A]),
  'a token without the sha256- prefix': manifest({ '/': [A.slice(7)] }),
  'a token that does not decode to 32 bytes': manifest({ '/': ['sha256-abc'] }),
  'a token with non-zero trailing bits': manifest({ '/': [nonCanonical('a')] }),
  'a token wrapped in single quotes': manifest({ '/': [`'${A}'`] }),
  'a union that omits a route hash': manifest(BASE, [A, B]),
  'a union that holds a hash absent from every route': manifest(BASE, [A, B, C, D]),
  'a non-array union': manifest(BASE, A),
};
for (const [name, m] of Object.entries(shared)) {
  test(`both inputs with ${name} fail closed`, () => {
    expectExit(runPair(m, m), 2, /^error: engine manifest: /m);
  });
}
