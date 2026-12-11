"use strict";

const { execFileSync } = require("node:child_process");
const { createHash } = require("node:crypto");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const { systemTar } = require("../mcp-server/lib/system-tools");

const PACKAGE = "@ledgerful/mcp-server";
const PIN_PATH = "lib/engine-archive-pins.json";
const RELEASE_TAG = /^v(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)$/;
const SHA256 = /^[a-f0-9]{64}$/;
const TRUSTED_ROOT = "6494e21ea73fa7ee769f85f57d5a3e6a08725eae1e38c755fc3517c9e6bc0b66";
const ARCHIVES = [
  "ledgerful-aarch64-apple-darwin.tar.gz",
  "ledgerful-x86_64-apple-darwin.tar.gz",
  "ledgerful-x86_64-pc-windows-msvc.zip",
  "ledgerful-x86_64-unknown-linux-gnu.tar.gz",
];
const MAX_ARCHIVE = 80 * 1024 * 1024;
const MAX_TARBALL = 8 * 1024 * 1024;
const MAX_METADATA = 64 * 1024;

const digest = (bytes) => createHash("sha256").update(bytes).digest("hex");
const json = (value) => Buffer.from(JSON.stringify(value, null, 2) + "\n");

function assertTag(tag) {
  if (typeof tag !== "string" || tag !== tag.trim() || !RELEASE_TAG.test(tag)) {
    throw new Error("Expected one canonical release tag");
  }
}

function fileBytes(file, max) {
  const info = fs.lstatSync(file);
  if (!info.isFile() || info.size === 0 || info.size > max) {
    throw new Error(`Invalid input size or type: ${path.basename(file)}`);
  }
  const bytes = fs.readFileSync(file);
  if (bytes.length !== info.size) {
    throw new Error(`Input changed during read: ${path.basename(file)}`);
  }
  return bytes;
}

function run(command, args, options = {}) {
  try {
    return execFileSync(command, args, { timeout: 120_000, maxBuffer: 512 * 1024, ...options });
  } catch (error) {
    throw new Error(`${path.basename(command)} ${args[0]} failed`, { cause: error });
  }
}

function cosignVerifier(cosign, root) {
  if (digest(fileBytes(root, MAX_METADATA)) !== TRUSTED_ROOT) {
    throw new Error("Trusted root did not match the authenticated release root");
  }
  return ({ tag, archive, bundle }) => run(cosign, [
    "verify-blob",
    "--trusted-root", root,
    "--bundle", bundle,
    "--certificate-identity", `https://github.com/Ryan-AI-Studios/Ledgerful/.github/workflows/release.yml@refs/tags/${tag}`,
    "--certificate-oidc-issuer", "https://token.actions.githubusercontent.com",
    archive,
  ]);
}

function preparePins(input, tag, verify) {
  assertTag(tag);
  const expected = ARCHIVES.flatMap((name) => verify ? [name, name + ".bundle", name + ".sha256"] : [name, name + ".sha256"]).sort();
  const names = fs.readdirSync(input).sort();
  if (names.length !== expected.length || names.some((name, i) => name !== expected[i])) {
    throw new Error("Expected exactly four canonical release archive sets");
  }
  const archives = {};
  for (const name of ARCHIVES) {
    const archive = path.join(input, name);
    const bundle = archive + ".bundle";
    const actual = digest(fileBytes(archive, MAX_ARCHIVE));
    const sidecar = fileBytes(archive + ".sha256", 8 * 1024).toString("utf8");
    const fields = sidecar.trim().split(/\s+/);
    if (fields.length !== 2 || fields[0] !== actual ||
        ![name, "dist/" + name, "*" + name, "*dist/" + name].includes(fields[1])) {
      throw new Error(`Sidecar did not bind the verified archive name and bytes: ${name}`);
    }
    if (verify) {
      const bundleData = JSON.parse(fileBytes(bundle, MAX_METADATA));
      if (bundleData.mediaType !== "application/vnd.dev.sigstore.bundle.v0.3+json" ||
          !bundleData.messageSignature || !bundleData.verificationMaterial?.certificate ||
          !bundleData.verificationMaterial?.tlogEntries?.some((entry) => entry.inclusionProof)) {
        throw new Error(`Expected a v0.3 keyless blob bundle with inclusion proof: ${name}`);
      }
      verify({ tag, archive, bundle });
      if (digest(fileBytes(archive, MAX_ARCHIVE)) !== actual) {
        throw new Error(`Archive changed during verification: ${name}`);
      }
    }
    archives[name] = actual;
  }
  return json({ tag, archives });
}

function packageMetadata(bytes, tag) {
  const pkg = JSON.parse(bytes);
  if (pkg.name !== PACKAGE || typeof pkg.version !== "string" || pkg.version !== pkg.version.trim() ||
      !RELEASE_TAG.test("v" + pkg.version) || pkg.ledgerfulEngineTag !== tag ||
      pkg.engines?.node !== ">=18.18") {
    throw new Error("Wrapper identity, version, pinned engine tag, or Node floor mismatch");
  }
  return { name: pkg.name, version: pkg.version, file: `ledgerful-mcp-server-${pkg.version}.tgz` };
}

function pinTag(bytes) {
  const { tag, archives } = JSON.parse(bytes);
  assertTag(tag);
  if (!archives || Object.keys(archives).length !== ARCHIVES.length || ARCHIVES.some((name) => {
    const hash = archives[name];
    return typeof hash !== "string" || hash.length !== 64 || !SHA256.test(hash);
  })) {
    throw new Error("Expected one pin for each of the four canonical release targets");
  }
  const canonical = Object.fromEntries(ARCHIVES.map((name) => [name, archives[name]]));
  if (!json({ tag, archives: canonical }).equals(bytes)) {
    throw new Error("Archive pins are not in canonical form");
  }
  return tag;
}

function inspectTarball(archive, expectedPins, expectedPackage) {
  const tar = systemTar();
  const members = run(tar, ["-tzf", archive]).toString("utf8").trim().split(/\r?\n/);
  function readMember(name) {
    const member = "package/" + name;
    if (members.filter((entry) => entry === member).length !== 1) {
      throw new Error(`Expected exactly one packed ${name}`);
    }
    return run(tar, ["-xOzf", archive, "--", member]);
  }
  const pins = readMember(PIN_PATH);
  if (!pins.equals(expectedPins)) {
    throw new Error("Packed archive pins differ from signer-verified pins");
  }
  const metadata = packageMetadata(readMember("package.json"), expectedPackage.tag);
  if (metadata.version !== expectedPackage.version) {
    throw new Error("Packed wrapper version mismatch");
  }
}

function pack({ wrapper, pins, output, npmCli }) {
  const tag = pinTag(pins);
  const metadata = { ...packageMetadata(fileBytes(path.join(wrapper, "package.json"), MAX_METADATA), tag), tag };
  fs.mkdirSync(output);
  const scratch = fs.mkdtempSync(path.join(os.tmpdir(), "ledgerful-npm-proof-"));
  try {
    const staged = path.join(scratch, "wrapper");
    fs.cpSync(wrapper, staged, { recursive: true, filter: (name) => path.basename(name) !== "node_modules" });
    if (!fs.lstatSync(path.join(staged, "lib")).isDirectory()) {
      throw new Error("Expected a real lib directory in the staged wrapper");
    }
    fs.writeFileSync(path.join(staged, PIN_PATH), pins, { flag: "wx" });
    const result = JSON.parse(run(process.execPath, [
      npmCli, "pack", "--offline", "--ignore-scripts", "--json", "--cache", path.join(scratch, "cache"),
      "--pack-destination", output,
    ], { cwd: staged }));
    if (result.length !== 1 || result[0].filename !== metadata.file ||
        fs.readdirSync(output).join() !== metadata.file) {
      throw new Error("Unexpected npm pack output");
    }
    const archive = path.join(output, metadata.file);
    const bytes = fileBytes(archive, MAX_TARBALL);
    inspectTarball(archive, pins, metadata);
    const receipt = { ...metadata, sha256: digest(bytes), pinsSha256: digest(pins) };
    fs.writeFileSync(path.join(output, "receipt.json"), json(receipt), { flag: "wx" });
    return receipt;
  } finally {
    fs.rmSync(scratch, { recursive: true, force: true });
  }
}

function simulate({ archive, pins, receipt, output }) {
  assertTag(receipt.tag);
  if (receipt.name !== PACKAGE || typeof receipt.version !== "string" ||
      receipt.version !== receipt.version.trim() || !RELEASE_TAG.test("v" + receipt.version) ||
      receipt.file !== `ledgerful-mcp-server-${receipt.version}.tgz` ||
      path.basename(archive) !== receipt.file || receipt.tag !== pinTag(pins) ||
      !SHA256.test(receipt.sha256) || receipt.pinsSha256 !== digest(pins)) {
    throw new Error("Invalid tarball custody receipt");
  }
  const bytes = fileBytes(archive, MAX_TARBALL);
  if (digest(bytes) !== receipt.sha256) {
    throw new Error("Transferred tarball digest differs from the pack job receipt");
  }
  const scratch = fs.mkdtempSync(path.join(os.tmpdir(), "ledgerful-npm-verify-"));
  try {
    const candidate = path.join(scratch, receipt.file);
    fs.writeFileSync(candidate, bytes, { flag: "wx" });
    inspectTarball(candidate, pins, receipt);
  } finally {
    fs.rmSync(scratch, { recursive: true, force: true });
  }
  fs.mkdirSync(output);
  const approved = path.join(output, receipt.file);
  fs.writeFileSync(approved, bytes, { flag: "wx" });
  return approved;
}

module.exports = { ARCHIVES, digest, cosignVerifier, preparePins, pack, simulate };

if (require.main === module) {
  const [mode, ...args] = process.argv.slice(2);
  const resolve = (name) => path.resolve(name);
  if (mode === "candidate" && args.length === 3) {
    const [input, tag, output] = args;
    fs.writeFileSync(resolve(output), preparePins(resolve(input), tag), { flag: "wx" });
  } else if (mode === "prepare" && args.length === 5) {
    const [input, tag, cosign, root, output] = args;
    const pins = preparePins(resolve(input), tag, cosignVerifier(resolve(cosign), resolve(root)));
    fs.writeFileSync(resolve(output), pins, { flag: "wx" });
  } else if (mode === "pack" && args.length === 4) {
    const [wrapper, pinsFile, output, npmCli] = args.map(resolve);
    console.log(JSON.stringify(pack({ wrapper, pins: fileBytes(pinsFile, MAX_METADATA), output, npmCli })));
  } else if (mode === "simulate" && args.length === 4) {
    const [archive, pinsFile, receiptFile, output] = args.map(resolve);
    console.log(simulate({
      archive, pins: fileBytes(pinsFile, MAX_METADATA),
      receipt: JSON.parse(fileBytes(receiptFile, MAX_METADATA)), output,
    }));
  } else {
    throw new Error("Usage: mcp-release-custody.cjs candidate <inputs> <tag> <pins> | prepare <inputs> <tag> <cosign> <root> <pins> | pack <wrapper> <pins> <new output> <npm-cli.js> | simulate <tgz> <pins> <receipt> <new output>");
  }
}
