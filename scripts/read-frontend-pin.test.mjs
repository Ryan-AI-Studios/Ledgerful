// Tests for scripts/read-frontend-pin.mjs. Run: node --test scripts/read-frontend-pin.test.mjs
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const script = path.join(here, 'read-frontend-pin.mjs');
const repoPin = path.join(here, '..', '.github', 'frontend-pin.sha');
const SHA = '7e14d3ece89533dac87138360ab0fc19673cf0d1';

function run(file) {
  return spawnSync(process.execPath, [script, file], { encoding: 'utf8' });
}

function runWith(content) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'pin-'));
  const file = path.join(dir, 'frontend-pin.sha');
  fs.writeFileSync(file, content);
  try {
    return run(file);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
}

function assertRejected(result) {
  assert.equal(result.status, 2, `stdout=${result.stdout} stderr=${result.stderr}`);
  assert.equal(result.stdout, '');
  assert.match(result.stderr, /^error: /);
}

test('valid sha with trailing LF prints the sha', () => {
  const r = runWith(`${SHA}\n`);
  assert.equal(r.status, 0, r.stderr);
  assert.equal(r.stdout, `${SHA}\n`);
});

test('valid sha without trailing LF prints the sha', () => {
  const r = runWith(SHA);
  assert.equal(r.status, 0, r.stderr);
  assert.equal(r.stdout, `${SHA}\n`);
});

test('short sha is rejected', () => assertRejected(runWith('7e14d3e\n')));
test('branch name is rejected', () => assertRejected(runWith('main\n')));
test('uppercase hex is rejected', () => assertRejected(runWith(`${SHA.toUpperCase()}\n`)));
test('CRLF line ending is rejected', () => assertRejected(runWith(`${SHA}\r\n`)));
test('two lines are rejected', () => assertRejected(runWith(`${SHA}\n${SHA}\n`)));
test('empty file is rejected', () => assertRejected(runWith('')));
test('39 hex characters are rejected', () => assertRejected(runWith(`${SHA.slice(0, 39)}\n`)));
test('41 hex characters are rejected', () => assertRejected(runWith(`${SHA}0\n`)));
test('leading space is rejected', () => assertRejected(runWith(` ${SHA}\n`)));
test('trailing space is rejected', () => assertRejected(runWith(`${SHA} \n`)));

test('missing file is rejected', () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'pin-'));
  try {
    assertRejected(run(path.join(dir, 'absent.sha')));
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test('the repository pin file is valid', () => {
  const r = run(repoPin);
  assert.equal(r.status, 0, r.stderr);
  assert.match(r.stdout, /^[0-9a-f]{40}\n$/);
});

test('default path is the repository pin file, independent of cwd', () => {
  const r = spawnSync(process.execPath, [script], { encoding: 'utf8', cwd: os.tmpdir() });
  assert.equal(r.status, 0, r.stderr);
  assert.equal(r.stdout, fs.readFileSync(repoPin, 'utf8').replace(/\n$/, '') + '\n');
});
