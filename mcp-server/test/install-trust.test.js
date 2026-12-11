"use strict";

const assert = require("node:assert/strict");
const { execFileSync } = require("node:child_process");
const { createHash } = require("node:crypto");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const test = require("node:test");
const { ensureBinary, installFromRelease, installPath, resolveArchiveTrust } = require("../lib/install");
const { resolveTarget } = require("../lib/platform");
const { ledgerfulEngineTag: tag } = require("../package.json");

const target = resolveTarget("linux", "x64");
const hash = (bytes) => createHash("sha256").update(bytes).digest("hex");
const exampleDigest = "a".repeat(64);
const manifest = { tag, archives: { [target.archive]: exampleDigest } };

test("the packaged pin is required even with a mirror or a default-tag checksum override", () => {
  const mirror = "https://mirror.invalid/releases/" + tag;
  assert.deepEqual(resolveArchiveTrust(target, { LEDGERFUL_MCP_RELEASE_BASE_URL: mirror }, manifest), {
    tag, sha256: exampleDigest, url: mirror + "/" + target.archive
  });
  assert.throws(() => resolveArchiveTrust(target, { LEDGERFUL_MCP_RELEASE_SHA256: exampleDigest }, null), /No packaged SHA-256/);
  assert.throws(() => resolveArchiveTrust(target, { LEDGERFUL_MCP_RELEASE_SHA256: "b".repeat(64) }, manifest), /package-pinned digest/);
  assert.throws(() => resolveArchiveTrust(target, {}, { ...manifest, tag: "different" }), /No packaged SHA-256/);
  assert.throws(() => resolveArchiveTrust(resolveTarget("win32", "x64"), {}, manifest), /No packaged SHA-256/);
});

test("alternate tag and platform digest are explicit and segregate the cache", () => {
  const env = { LEDGERFUL_MCP_RELEASE_TAG: "custom/v1.0.0" };
  assert.throws(() => resolveArchiveTrust(target, env, manifest), /requires LEDGERFUL_MCP_RELEASE_SHA256/);
  assert.throws(() => resolveArchiveTrust(target, { ...env, LEDGERFUL_MCP_RELEASE_SHA256: exampleDigest + "\n" }, manifest), /requires LEDGERFUL_MCP_RELEASE_SHA256/);
  const alternate = resolveArchiveTrust(target, { ...env, LEDGERFUL_MCP_RELEASE_SHA256: exampleDigest.toUpperCase() }, null);
  assert.match(alternate.url, /custom%2Fv1\.0\.0/);
  assert.equal(alternate.sha256, exampleDigest);
  const defaultRelease = resolveArchiveTrust(target, {}, manifest);
  assert.notEqual(installPath("cache", target, alternate), installPath("cache", target, defaultRelease));
  assert.notEqual(installPath("cache", target, alternate), installPath("cache", target, { ...alternate, sha256: "b".repeat(64) }));
});

function fakeArchive(t) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "ledgerful-test-"));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  const payload = Buffer.from("synthetic test executable");
  const packageDir = path.join(root, target.asset);
  fs.mkdirSync(packageDir);
  fs.writeFileSync(path.join(packageDir, target.binary), payload);
  const file = path.join(root, target.archive);
  execFileSync("tar", ["-czf", file, "-C", root, target.asset]);
  return { root, payload, archive: fs.readFileSync(file) };
}

test("archive bytes are checked before extraction and a mirror sidecar is never read", async (t) => {
  const { root } = fakeArchive(t);
  const installDir = path.join(root, "cache");
  const requests = [];
  const previousFetch = global.fetch;
  t.after(() => { global.fetch = previousFetch; });
  global.fetch = async (url) => {
    requests.push(url);
    return new Response("not a tar archive");
  };
  const release = resolveArchiveTrust(target, {}, manifest);
  await assert.rejects(installFromRelease(target, release, installDir), /does not match its trusted digest/);
  assert.deepEqual(requests, [release.url]);
  assert.equal(fs.existsSync(installDir), false);
});

test("concurrent installs publish a complete cache and corrupted binaries fail closed", async (t) => {
  const { root, payload, archive } = fakeArchive(t);
  const release = { tag, sha256: hash(archive), url: "https://mirror.invalid/" + target.archive };
  const installDir = installPath(root, target, release);
  const previousFetch = global.fetch;
  t.after(() => { global.fetch = previousFetch; });
  global.fetch = async () => new Response(archive);

  const [first, second] = await Promise.all([
    installFromRelease(target, release, installDir),
    installFromRelease(target, release, installDir)
  ]);
  assert.equal(first, second);
  assert.deepEqual(fs.readFileSync(first), payload);
  global.fetch = async () => assert.fail("verified cache lookup must not fetch");
  assert.equal(await installFromRelease(target, release, installDir), first);
  fs.writeFileSync(first, "modified");
  await assert.rejects(installFromRelease(target, release, installDir), /Invalid verified cache/);
});

test("an unpinned source checkout fails before it can reuse an old-style cache", async (t) => {
  const previousFetch = global.fetch;
  const variables = ["LEDGERFUL_MCP_BIN_OVERRIDE", "LEDGERFUL_MCP_RELEASE_TAG"];
  const previous = variables.map((name) => process.env[name]);
  t.after(() => {
    global.fetch = previousFetch;
    for (const [i, name] of variables.entries()) {
      if (previous[i] === undefined) {
        delete process.env[name];
      } else {
        process.env[name] = previous[i];
      }
    }
  });
  variables.forEach((name) => delete process.env[name]);
  global.fetch = async () => assert.fail("unverified installs must not fetch");
  await assert.rejects(ensureBinary(), /No packaged SHA-256/);
});

test("a verified Windows ZIP supports literal paths with apostrophes", { skip: process.platform !== "win32" }, async (t) => {
  const windows = resolveTarget("win32", "x64");
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "ledgerful-test-'"));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  const payload = Buffer.from("synthetic Windows executable");
  const input = path.join(root, windows.binary);
  const zip = path.join(root, windows.archive);
  fs.writeFileSync(input, payload);
  execFileSync("powershell", ["-NoProfile", "-NonInteractive", "-Command",
    "Compress-Archive -LiteralPath $env:TEST_ZIP_INPUT -DestinationPath $env:TEST_ZIP_OUTPUT -ErrorAction Stop"
  ], { env: { ...process.env, TEST_ZIP_INPUT: input, TEST_ZIP_OUTPUT: zip } });
  const archive = fs.readFileSync(zip);
  const previousFetch = global.fetch;
  t.after(() => { global.fetch = previousFetch; });
  global.fetch = async () => new Response(archive);
  const release = { tag, sha256: hash(archive), url: "https://mirror.invalid/" + windows.archive };
  const binary = await installFromRelease(windows, release, installPath(root, windows, release));
  assert.deepEqual(fs.readFileSync(binary), payload);
});
