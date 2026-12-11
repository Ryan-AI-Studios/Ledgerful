"use strict";

const assert = require("node:assert/strict");
const { execFileSync } = require("node:child_process");
const { createHash } = require("node:crypto");
const fs = require("node:fs");
const path = require("node:path");
const { Readable } = require("node:stream");
const { digest, simulate } = require("../../../scripts/mcp-release-custody.cjs");
const { systemPowerShell, systemTar } = require("../../../mcp-server/lib/system-tools");

const PROOF = __dirname;
const RELEASE = "https://github.com/Ryan-AI-Studios/Ledgerful/releases/download/v0.2.21";
const VERSION = "ledgerful 0.2.21 (621153209a3c)";

function integrity(file) {
  return "sha512-" + createHash("sha512").update(fs.readFileSync(file)).digest("base64");
}

function requireRegistryMatch(file, registryIntegrity) {
  if (registryIntegrity !== integrity(file)) {
    throw new Error("Existing version does not match the approved tarball");
  }
}

function fixture(target, scratch) {
  const root = path.join(scratch, "fixture");
  const folder = target.extension === ".zip" ? root : path.join(root, target.asset);
  fs.mkdirSync(folder, { recursive: true });
  const binary = path.join(folder, target.binary);
  const content = Buffer.from("synthetic trusted alternate " + target.key);
  fs.writeFileSync(binary, content);
  const archive = path.join(scratch, "fixture" + target.extension);
  if (target.extension === ".zip") {
    execFileSync(systemPowerShell(), ["-NoProfile", "-NonInteractive", "-Command",
      "Compress-Archive -LiteralPath $env:PROOF_BINARY -DestinationPath $env:PROOF_ARCHIVE -ErrorAction Stop"
    ], { env: { ...process.env, PROOF_BINARY: binary, PROOF_ARCHIVE: archive } });
  } else {
    execFileSync(systemTar(), ["-czf", archive, "-C", root, target.asset]);
  }
  return { archive, content };
}

async function run() {
  const env = process.env;
  const scratch = fs.mkdtempSync(path.join(env.RUNNER_TEMP, "mcp-engine-trust-"));
  const pins = fs.readFileSync(path.join(env.RUNNER_TEMP, "approved-pins", "pins.json"));
  assert.deepEqual(pins, fs.readFileSync(path.join(PROOF, "expected-pins.json")));
  const receipt = {
    name: "@ledgerful/mcp-server", tag: "v0.2.21", version: env.WRAPPER_VERSION,
    file: env.WRAPPER_FILE, sha256: env.WRAPPER_SHA, pinsSha256: env.PINS_SHA
  };
  const transfer = path.join(env.RUNNER_TEMP, "approved-package", receipt.file);
  const decoy = path.join(env.RUNNER_TEMP, "decoy-package", receipt.file);
  assert.match(env.APPROVED_ID, /^\d+$/);
  assert.match(env.DECOY_ID, /^\d+$/);
  assert.match(env.PINS_ID, /^\d+$/);
  assert.equal(new Set([env.APPROVED_ID, env.DECOY_ID, env.PINS_ID]).size, 3);
  const approved = simulate({ archive: transfer, pins, receipt, output: path.join(scratch, "approved") });
  const refused = path.join(scratch, "refused");
  assert.throws(() => simulate({ archive: decoy, pins, receipt, output: refused }), /Transferred tarball digest/);
  assert.equal(fs.existsSync(refused), false);
  assert.equal(digest(fs.readFileSync(approved)), receipt.sha256);
  // Model the read-only dist.integrity response without calling the npm registry.
  requireRegistryMatch(approved, env.WRAPPER_INTEGRITY);
  assert.throws(() => requireRegistryMatch(approved, integrity(decoy)), /does not match/);
  assert.throws(() => requireRegistryMatch(approved, ""), /does not match/);

  const unpack = path.join(scratch, "wrapper");
  fs.mkdirSync(unpack);
  execFileSync(systemTar(), ["-xzf", approved, "-C", unpack], { timeout: 30_000 });
  const { ensureBinary } = require(path.join(unpack, "package", "lib", "install.js"));
  const { resolveTarget } = require(path.join(unpack, "package", "lib", "platform.js"));
  const target = resolveTarget();
  assert.equal(target.key, env.EXPECTED_TARGET);

  const actualArchive = path.join(scratch, target.archive);
  execFileSync(process.platform === "win32" ? "curl.exe" : "curl", [
    "--fail", "--silent", "--show-error", "--location", "--proto", "=https", "--proto-redir", "=https",
    "--max-time", "120", "--max-filesize", String(80 * 1024 * 1024),
    "--output", actualArchive, RELEASE + "/" + target.archive
  ], { timeout: 130_000 });
  assert.equal(digest(fs.readFileSync(actualArchive)), JSON.parse(pins).archives[target.archive]);

  env.LEDGERFUL_MCP_CACHE_DIR = path.join(scratch, "cache");
  env.LEDGERFUL_MCP_RELEASE_BASE_URL = "https://mirror.invalid/download";
  env.LEDGERFUL_NO_NETWORK = "1";
  delete env.LEDGERFUL_MCP_BIN_OVERRIDE;
  delete env.LEDGERFUL_MCP_RELEASE_TAG;
  delete env.LEDGERFUL_MCP_RELEASE_SHA256;

  let requests = 0;
  let input = actualArchive;
  // This replaces the network at the fetch boundary. The real installer still streams,
  // hashes, extracts, caches and resolves the actual release ZIP or tar.gz.
  global.fetch = async (url) => {
    assert.equal(url, env.LEDGERFUL_MCP_RELEASE_BASE_URL + "/" + target.archive);
    requests += 1;
    return new Response(Readable.toWeb(fs.createReadStream(input)));
  };
  const executable = await ensureBinary();
  const output = execFileSync(executable, ["--version"], { timeout: 30_000, encoding: "utf8" });
  assert.equal(output.trim(), VERSION);
  assert.equal(await ensureBinary(), executable);
  assert.equal(requests, 1, "warm verified cache must not fetch");

  env.LEDGERFUL_MCP_RELEASE_TAG = "custom/proof";
  await assert.rejects(ensureBinary(), /requires LEDGERFUL_MCP_RELEASE_SHA256/);
  assert.equal(requests, 1, "missing explicit pin must fail before a download or cache lookup");

  const alternate = fixture(target, scratch);
  input = alternate.archive;
  env.LEDGERFUL_MCP_RELEASE_SHA256 = "0".repeat(64);
  await assert.rejects(ensureBinary(), /does not match its trusted digest/);
  assert.equal(requests, 2, "a mirror cannot provide a fallback checksum");

  env.LEDGERFUL_MCP_RELEASE_SHA256 = digest(fs.readFileSync(alternate.archive));
  const customExecutable = await ensureBinary();
  assert.notEqual(customExecutable, executable);
  assert.deepEqual(fs.readFileSync(customExecutable), alternate.content);
  assert.equal(await ensureBinary(), customExecutable);
  assert.equal(requests, 3);
  fs.writeFileSync(customExecutable, "changed cached binary");
  await assert.rejects(ensureBinary(), /Invalid verified cache/);
  assert.equal(requests, 3);

  const lines = [
    "### Native MCP engine trust proof passed",
    "- Target: " + target.key,
    "- Node: " + process.version,
    "- Actual release executable: " + output.trim(),
    "- Verified native archive SHA-256: " + JSON.parse(pins).archives[target.archive],
    "- Approved tarball SHA-256: " + receipt.sha256,
    "- Approved, decoy and pin artifact IDs: " + [env.APPROVED_ID, env.DECOY_ID, env.PINS_ID].join(", "),
    "- Wrong artifact, existing-version integrity mismatch, missing alternate pin, wrong mirror digest and corrupt cache refused",
  ].join("\n") + "\n";
  console.log(lines);
  if (env.GITHUB_STEP_SUMMARY) {
    fs.appendFileSync(env.GITHUB_STEP_SUMMARY, lines);
  }
}

run().catch((error) => {
  console.error(error);
  process.exitCode = 1;
});
