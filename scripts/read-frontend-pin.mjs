#!/usr/bin/env node
// Read and validate the embedded dashboard frontend pin.
//
// Usage: node scripts/read-frontend-pin.mjs [<pin-file>]
// Default pin file: .github/frontend-pin.sha, resolved from this script's location.
//
// The pin must be exactly 40 lowercase hex characters, optionally followed by one LF.
// A branch name, tag, short SHA, uppercase hex, CRLF or any extra content is rejected,
// so no workflow can embed a floating frontend ref. On success the SHA is printed on
// stdout and the exit code is 0; on any failure one `error:` line goes to stderr and
// the exit code is 2.
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const defaultPin = path.join(here, '..', '.github', 'frontend-pin.sha');
const PIN_RE = /^[0-9a-f]{40}\n?$/;

function fail(reason) {
  process.stderr.write(`error: ${reason}\n`);
  process.exit(2);
}

const file = process.argv[2] ?? defaultPin;
let text;
try {
  text = fs.readFileSync(file, 'utf8');
} catch (err) {
  fail(`cannot read frontend pin ${file}: ${err.code ?? err.message}`);
}
if (!PIN_RE.test(text)) {
  fail(`frontend pin ${file} must be exactly 40 lowercase hex characters and an optional LF`);
}
process.stdout.write(`${text.slice(0, 40)}\n`);
