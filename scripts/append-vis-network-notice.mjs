#!/usr/bin/env node
// Track 0625: insert the hand-maintained vis-network notice section into the
// cargo-about output, as the last step of the THIRD_PARTY_NOTICES recipe in
// about.toml:
//
//   node scripts/append-vis-network-notice.mjs [notices-path]
//
// The fragment third_party/vis-network/NOTICES-SECTION.html is inserted, as
// bytes, at the start of the single line holding `</main>`. CRLF pairs (some
// crates ship CRLF licence files, which cargo-about copies verbatim) become LF,
// so the result equals what git stores under `* text=auto eol=lf`. The script
// refuses (exit 1, file unchanged) when the fragment is malformed, when the
// notices file already holds the section, or when it does not hold exactly one
// `</main>`.

import { readFileSync, writeFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const MARKER = "<!-- vis-network notice (0625)";
const repoRoot = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const noticesPath = resolve(process.argv[2] ?? resolve(repoRoot, "THIRD_PARTY_NOTICES"));
const fragmentPath = resolve(repoRoot, "third_party", "vis-network", "NOTICES-SECTION.html");

function fail(msg) {
  console.error(`ERROR (vis-network notice): ${msg}`);
  process.exit(1);
}

function count(haystack, needle) {
  let n = 0;
  for (let i = haystack.indexOf(needle); i !== -1; i = haystack.indexOf(needle, i + needle.length)) n++;
  return n;
}

const fragment = readFileSync(fragmentPath);
const notices = readFileSync(noticesPath);
const marker = Buffer.from(MARKER, "utf8");
const mainClose = Buffer.from("</main>", "utf8");

if (fragment.length === 0 || fragment[fragment.length - 1] !== 0x0a) fail(`${fragmentPath} must end with a newline`);
if (count(fragment, marker) !== 1) fail(`${fragmentPath} must hold the marker "${MARKER}" once`);
if (count(notices, marker) !== 0) fail(`${noticesPath} already holds the vis-network section`);
const closes = count(notices, mainClose);
if (closes !== 1) fail(`${noticesPath} must hold exactly one </main>, found ${closes}`);

function crlfToLf(buf) {
  const out = Buffer.alloc(buf.length);
  let n = 0;
  for (let i = 0; i < buf.length; i++) {
    if (buf[i] === 0x0d && buf[i + 1] === 0x0a) continue;
    out[n++] = buf[i];
  }
  return out.subarray(0, n);
}

const at = notices.indexOf(mainClose);
const lineStart = notices.lastIndexOf(0x0a, at) + 1;
const spliced = Buffer.concat([notices.subarray(0, lineStart), fragment, notices.subarray(lineStart)]);
writeFileSync(noticesPath, crlfToLf(spliced));
console.log(`vis-network notice inserted into ${noticesPath}`);
