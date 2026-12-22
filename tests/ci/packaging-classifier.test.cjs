"use strict";

const assert = require("node:assert/strict");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const { spawnSync } = require("node:child_process");
const { test } = require("node:test");

// Exercise the actual workflow shell, including both sides of rename entries.
const workflow = fs.readFileSync(
  path.join(__dirname, "../../.github/workflows/ci.yml"),
  "utf8",
);
const marker = "      - name: Classify rust vs docs-only\n";
const start = workflow.indexOf(marker);
assert.notEqual(start, -1, "classifier step missing");
const end = workflow.indexOf("\n  web-build:", start);
assert.notEqual(end, -1, "classifier step boundary missing");
const body = workflow.slice(start, end).split("        run: |\n")[1];
assert.ok(body, "classifier body missing");
const script = body
  .split("\n")
  .map((line) => line.startsWith("          ") ? line.slice(10) : line)
  .join("\n")
  .replaceAll("$" + "{{ github.event_name }}", "pull_request")
  .replaceAll("$" + "{{ github.repository }}", "fixture/repository")
  .replaceAll("$" + "{{ github.event.pull_request.number }}", "123");

function classify(input, failApi = false) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "ledgerful-classifier-"));
  try {
    fs.writeFileSync(
      path.join(dir, "gh"),
      "#!/bin/sh\nif [ \"$FAIL_API\" = 1 ]; then exit 1; fi\ncat \"$PAGES_FILE\"\n",
      { mode: 0o755 },
    );
    const output = path.join(dir, "output");
    const pagesFile = path.join(dir, "pages");
    fs.writeFileSync(pagesFile, input);
    const result = spawnSync("bash", ["-e", "-c", script], {
      cwd: dir,
      env: {
        ...process.env,
        PATH: dir + path.delimiter + process.env.PATH,
        GITHUB_OUTPUT: output,
        PAGES_FILE: pagesFile,
        FAIL_API: failApi ? "1" : "0",
      },
      encoding: "utf8",
    });
    assert.equal(result.status, 0, result.stderr);
    return Object.fromEntries(
      fs.readFileSync(output, "utf8").trim().split("\n").map((line) => line.split("=")),
    );
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
}

function entry(filename, status = "modified", previous_filename) {
  const result = { filename, status };
  if (previous_filename !== undefined) result.previous_filename = previous_filename;
  return result;
}

function documentedExceptions(kind) {
  const match = workflow.match(
    new RegExp(`# 0573-${kind}-exceptions-begin\\n([\\s\\S]*?)\\n\\s*# 0573-${kind}-exceptions-end`),
  );
  assert.ok(match, `${kind} exception block missing`);
  return match[1]
    .split("\n")
    .map((line) => line.match(/^\s*#\s+(.+?)\s*$/)?.[1])
    .filter(Boolean);
}

test("ordinary documents keep the fast path", () => {
  assert.deepEqual(classify(JSON.stringify([entry("docs/manual.md")])), {
    rust: "false", packaging: "false",
  });
});

test("documented source-sensitive paths and the OpenAPI contract keep the Rust suite", () => {
  const paths = [
    ...documentedExceptions("compile"),
    ...documentedExceptions("runtime"),
    "docs/api/openapi.json",
  ];
  assert.ok(paths.length > 0);
  for (const file of paths) {
    assert.deepEqual(classify(JSON.stringify([entry(file)])), {
      rust: "true", packaging: "false",
    }, file);
  }
});

test("the current GitHub file-status schema is accepted and unknown values fail closed", () => {
  for (const status of [
    "added", "removed", "modified", "renamed", "copied", "changed", "unchanged",
  ]) {
    const previous = status === "renamed" ? "docs/old.md" : undefined;
    assert.deepEqual(classify(JSON.stringify([
      entry("docs/manual.md", status, previous),
    ])), { rust: "false", packaging: "false" }, status);
  }
  assert.deepEqual(classify(JSON.stringify([
    entry("docs/manual.md", "future-status"),
  ])), { rust: "true", packaging: "true" });
});

test("packaging files and both scripts run the targeted suite", () => {
  for (const file of [
    "packaging/scoop/ledgerful.json",
    "packaging/homebrew/ledgerful.rb",
    "scripts/bump-manifests.ps1",
    "scripts/bump-manifests.sh",
  ]) {
    assert.deepEqual(classify(JSON.stringify([entry(file)])), {
      rust: "false", packaging: "true",
    }, file);
  }
});

test("rename checks both the current and previous paths", () => {
  for (const [current, previous] of [
    ["docs/old.md", "packaging/scoop/ledgerful.json"],
    ["packaging/scoop/ledgerful.json", "docs/old.md"],
    ["docs/old.md", "scripts/bump-manifests.ps1"],
  ]) {
    assert.deepEqual(classify(JSON.stringify([entry(current, "renamed", previous)])), {
      rust: "false", packaging: "true",
    });
  }
});

test("mixed source and packaging preserves the full suite", () => {
  assert.deepEqual(classify(JSON.stringify([
    entry("src/lib.rs"), entry("packaging/scoop/ledgerful.json"),
  ])), { rust: "true", packaging: "true" });
});

test("the required OS matrix runs the packaging-only integration suite", () => {
  const begin = workflow.indexOf("\n  test:\n");
  const finish = workflow.indexOf("\n  test-slow:", begin);
  assert.ok(begin >= 0 && finish > begin, "required test job missing");
  const job = workflow.slice(begin, finish);
  // Ubuntu runs the whole suite and three Windows machines run a third each.
  const parts = [...job.matchAll(/- \{ name: ([^,]+), os: ([^,]+), slice: "slice:([^"]+)", first: (true|false) \}/g)]
    .map((part) => part.slice(1).join(" | "));
  assert.deepEqual(parts, [
    "ubuntu-latest | ubuntu-latest | 1/1 | true",
    "windows 1 of 3 | windows-latest | 1/3 | true",
    "windows 2 of 3 | windows-latest | 2/3 | false",
    "windows 3 of 3 | windows-latest | 3/3 | false",
  ]);
  assert.match(job, /cargo nextest run -j 4 --workspace --all-features --profile ci --partition \$\{\{ matrix\.slice \}\}\n/);
  const both = "needs.changes.outputs.rust == 'true' || needs.changes.outputs.packaging == 'true'";
  for (const name of [
    "actions/checkout@", "dtolnay/rust-toolchain@", "Swatinem/rust-cache@",
  ]) {
    const at = job.indexOf(name);
    assert.ok(at >= 0, name + " missing");
    assert.ok(job.slice(at, job.indexOf("\n      - ", at)).includes("if: " + both), name);
  }
  assert.match(job, /name: Install cargo-nextest\n\s+if: needs\.changes\.outputs\.rust == 'true' \|\| needs\.changes\.outputs\.packaging == 'true'/);
  assert.match(job, /name: Run packaging manifest integration tests\n\s+if: matrix\.first && needs\.changes\.outputs\.rust != 'true' && needs\.changes\.outputs\.packaging == 'true'/);
  assert.match(job, /cargo nextest run --package ledgerful --test integration --all-features --profile ci --no-tests fail -E 'test\(bump_manifests::\)'/);
  // No part may skip its tests or hide that they failed.
  assert.match(job, /name: Run fast tier \(default \+ integration\)\n        if: needs\.changes\.outputs\.rust == 'true'\n        shell: bash\n/);
  assert.doesNotMatch(job, /continue-on-error/);
});

test("the required Windows check always runs and fails unless every part succeeded", () => {
  const begin = workflow.indexOf("\n  test-windows-gate:\n");
  const gate = workflow.slice(begin, workflow.indexOf("\n  test-slow:", begin));
  assert.ok(begin >= 0, "gate missing");
  // The whole job, so that a condition, an early exit or another step is noticed.
  assert.equal(gate, `
  test-windows-gate:
    name: test (windows-latest)
    needs: test
    if: always()
    runs-on: ubuntu-latest
    timeout-minutes: 5
    steps:
      - name: Require every part of the test job
        env:
          RESULT: \${{ needs.test.result }}
        run: |
          echo "Result of all parts of the test job (Ubuntu included): $RESULT"
          test "$RESULT" = success
`);
  // Only the gate may report under the required name.
  assert.equal(workflow.split("name: test (windows-latest)").length, 2);
});

test("the slow Windows tests run in two halves", () => {
  const begin = workflow.indexOf("\n  test-slow:\n");
  const job = workflow.slice(begin, workflow.indexOf("\n  search-perf:", begin));
  const slices = [...job.matchAll(/os: ([^,]+), slice: "slice:([^"]+)"/g)].map((part) => part.slice(1).join(" "));
  assert.deepEqual(slices, ["ubuntu-latest 1/1", "windows-latest 1/2", "windows-latest 2/2"]);
  assert.match(job, /--profile slow --partition \$\{\{ matrix\.slice \}\}\n/);
  assert.match(job, /name: Run slow tier\n        if: needs\.changes\.outputs\.rust == 'true'\n        shell: bash\n/);
  assert.doesNotMatch(job, /continue-on-error/);
});

test("multiple pages and uncertain API responses fail closed", () => {
  const pages = JSON.stringify([entry("docs/manual.md")]) + "\n" +
    JSON.stringify([entry("scripts/bump-manifests.sh")]);
  assert.deepEqual(classify(pages), { rust: "false", packaging: "true" });
  for (const response of [
    "not JSON",
    "[]",
    JSON.stringify([{ filename: null, status: "modified" }]),
    JSON.stringify([{ filename: "docs/x.md", status: "renamed" }]),
    JSON.stringify([{ filename: "docs/x.md", status: "renamed", previous_filename: 1 }]),
    JSON.stringify([{ filename: "docs/x.md", status: "renamed", previous_filename: "packaging/a\nx" }]),
    JSON.stringify(Array.from({ length: 3000 }, (_, i) => entry("docs/" + i + ".md"))),
  ]) {
    assert.deepEqual(classify(response), { rust: "true", packaging: "true" }, response.slice(0, 150));
  }
  assert.deepEqual(classify("", true), { rust: "true", packaging: "true" });
});
