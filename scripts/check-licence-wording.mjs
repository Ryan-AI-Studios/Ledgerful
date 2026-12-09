#!/usr/bin/env node
//! Licence-wording guard (track 0618): Ledgerful is source-available, not
//! open source. This is the classifier the `fmt` CI job runs, because that job
//! also runs on docs-only pull requests that skip the Rust suites.
//!
//! `tests/ci/licence_wording.rs` enforces the same rule with the same
//! NUL-anywhere + strict-UTF-8 text filter, and asserts that this script scans
//! the same roots, exclusion and ALLOWED entries. Keep the two in step; the
//! Rust test is what catches drift between them.
//!
//! A file is "prose" only when its raw bytes contain no NUL and decode as
//! strict UTF-8. `git grep -I` used to approximate that with "no NUL in the
//! first ~8,000 bytes", which classified late-NUL files differently from the
//! Rust guard; that approximation is gone.
//!
//! Exit codes:
//!   0 - no first-party tracked prose uses the phrase
//!   1 - at least one `path:line` hit
//!   2 - the guard could not scan (git failure, unreadable file)
//!
//! To admit a justified exception, add the repo-relative path (and the reason)
//! to ALLOWED in the same commit so the exception is visible in review.

import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import path from "node:path";

/** First-party roots (repo-relative) whose tracked files are scanned. */
const ROOTS = ["src", "crates", "docs", "mcp-server", "README.md"];

/** Tracked paths deliberately not scanned, with the reason. */
const EXCLUDED = new Map([
  ["mcp-server/LICENSE", "licence text is scoped by the licence owner, not by this guard"],
]);

/** Justified exceptions: repo-relative path with `/` separators -> reason. */
const ALLOWED = new Map();

const root = process.cwd();

function fail(message) {
  console.error(`licence guard: ${message}`);
  process.exit(2);
}

function trackedFiles() {
  let raw;
  try {
    raw = execFileSync("git", ["-C", root, "ls-files", "-z", "--", ...ROOTS], {
      maxBuffer: 64 * 1024 * 1024,
    });
  } catch (error) {
    fail(`cannot run \`git ls-files\`: ${error.message}`);
  }
  return raw
    .toString("utf8")
    .split("\0")
    .filter((entry) => entry.length > 0)
    .sort();
}

/** True when `line` uses "open source" / "open-source" on word boundaries. */
export function usesOpenSourcePhrase(line) {
  const lower = asciiLower(line);
  for (const needle of ["open source", "open-source"]) {
    let from = 0;
    for (;;) {
      const found = lower.indexOf(needle, from);
      if (found === -1) break;
      const end = found + needle.length;
      const before = found === 0 ? "" : lower[found - 1];
      const after = end === lower.length ? "" : lower[end];
      const isWord = (ch) => /[a-z0-9_]/.test(ch);
      if (!isWord(before) && !isWord(after)) return true;
      from = found + 1;
    }
  }
  return false;
}

/**
 * ASCII-only lowercase, matching Rust's `str::to_ascii_lowercase`.
 *
 * `String.prototype.toLowerCase` folds non-ASCII letters too: the Kelvin sign
 * U+212A becomes "k", so `\u{212A}open source` would match in Rust (a
 * non-ASCII boundary) and stop matching here. Keep every non-ASCII byte as is.
 */
function asciiLower(line) {
  return line.replace(/[A-Z]/g, (ch) =>
    String.fromCharCode(ch.charCodeAt(0) + 32),
  );
}

/** Strict UTF-8 decode; `undefined` for binary or invalid UTF-8. */
function decodeProse(bytes) {
  if (bytes.includes(0)) return undefined;
  try {
    return new TextDecoder("utf-8", { fatal: true }).decode(bytes);
  } catch {
    return undefined;
  }
}

function scan() {
  const files = trackedFiles();
  const hits = [];
  const scannedPerRoot = new Map(ROOTS.map((entry) => [entry, 0]));

  for (const rel of files) {
    if (EXCLUDED.has(rel)) continue;
    const absolute = path.join(root, rel);
    let bytes;
    try {
      bytes = readFileSync(absolute);
    } catch (error) {
      fail(`cannot read tracked file ${rel}: ${error.message}`);
    }
    const text = decodeProse(bytes);
    if (text === undefined) continue;

    for (const [rootEntry] of scannedPerRoot) {
      if (rel === rootEntry || rel.startsWith(`${rootEntry}/`)) {
        scannedPerRoot.set(rootEntry, scannedPerRoot.get(rootEntry) + 1);
        break;
      }
    }
    if (ALLOWED.has(rel)) continue;
    text.split("\n").forEach((line, index) => {
      if (usesOpenSourcePhrase(line)) {
        hits.push(`${rel}:${index + 1}: ${line.trim()}`);
      }
    });
  }
  return { hits, scannedPerRoot };
}

// Test hook: print the scope without scanning, so the Rust guard test can
// compare this script's roots/exclusions/allowlist with its own constants.
if (process.argv.includes("--scope")) {
  for (const root of ROOTS) console.log(`root=${root}`);
  for (const [entry] of EXCLUDED) console.log(`exclude=${entry}`);
  for (const [entry] of ALLOWED) console.log(`allow=${entry}`);
  process.exit(0);
}

const { hits, scannedPerRoot } = scan();
const total = [...scannedPerRoot.values()].reduce((sum, count) => sum + count, 0);
const coverage = [...scannedPerRoot.entries()]
  .map(([entry, count]) => `${entry}=${count}`)
  .join(" ");

for (const [entry, count] of scannedPerRoot) {
  if (count === 0) {
    fail(`scan covered no tracked UTF-8 file under \`${entry}\`; coverage is broken`);
  }
}
console.log(`licence-wording guard: ${total} files scanned (${coverage}).`);

if (hits.length > 0) {
  console.error(
    'Ledgerful is source-available; replace "open source" wording (or add a justified entry to ALLOWED in scripts/check-licence-wording.mjs):',
  );
  for (const hit of hits) console.error(`  ${hit}`);
  process.exit(1);
}
