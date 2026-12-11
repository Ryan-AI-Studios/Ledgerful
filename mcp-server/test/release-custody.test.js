"use strict";

const assert = require("node:assert/strict");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const test = require("node:test");
const { ARCHIVES, digest, preparePins, pack, simulate } = require("../../scripts/mcp-release-custody.cjs");

test("signed native pins and exact tarball bytes gate package approval", (t) => {
  const npmCli = process.env.npm_execpath;
  assert.ok(npmCli, "Run this test with npm test");
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "ledgerful-custody-test-"));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  const { ledgerfulEngineTag: tag } = require("../package.json");
  const archives = path.join(root, "archives");
  fs.mkdirSync(archives);
  const hashes = new Map();
  for (const name of ARCHIVES) {
    const bytes = Buffer.from(name);
    hashes.set(name, digest(bytes));
    fs.writeFileSync(path.join(archives, name), bytes);
    fs.writeFileSync(path.join(archives, name + ".sha256"), digest(bytes) + "  " + name);
  }
  const draft = preparePins(archives, tag);
  assert.throws(() => preparePins(archives, tag, assert.fail), /exactly four/);
  for (const name of ARCHIVES) {
    fs.writeFileSync(path.join(archives, name + ".bundle"), JSON.stringify({
      mediaType: "application/vnd.dev.sigstore.bundle.v0.3+json",
      messageSignature: {},
      verificationMaterial: { certificate: {}, tlogEntries: [{ inclusionProof: {} }] }
    }));
  }
  const verified = preparePins(archives, tag, ({ tag: signedTag, archive }) => {
    assert.equal(signedTag, tag);
    assert.equal(digest(fs.readFileSync(archive)), hashes.get(path.basename(archive)));
  });
  assert.deepEqual(verified, draft);

  const output = path.join(root, "packed");
  const receipt = pack({ wrapper: path.resolve(__dirname, ".."), pins: draft, output, npmCli });
  const archive = path.join(output, receipt.file);
  const approved = simulate({ archive, pins: verified, receipt, output: path.join(root, "approved") });
  assert.deepEqual(fs.readFileSync(approved), fs.readFileSync(archive));

  const changedPins = Buffer.from(verified.toString().replace(/[a-f0-9]{64}/, "0".repeat(64)));
  const blocked = path.join(root, "blocked");
  assert.throws(() => simulate({
    archive, pins: changedPins, receipt: { ...receipt, pinsSha256: digest(changedPins) }, output: blocked
  }), /Packed archive pins differ/);
  fs.appendFileSync(archive, "changed tarball");
  assert.throws(() => simulate({ archive, pins: verified, receipt, output: blocked }), /Transferred tarball digest/);
  assert.equal(fs.existsSync(blocked), false);
});
