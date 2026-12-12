"use strict";

const crypto = require("node:crypto");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const { Readable, Transform } = require("node:stream");
const { pipeline } = require("node:stream/promises");
const { spawnFile } = require("./process");
const { resolveTarget } = require("./platform");
const { systemPowerShell, systemTar } = require("./system-tools");
const pkg = require("../package.json");

const GITHUB_RELEASES = "https://github.com/Ryan-AI-Studios/Ledgerful/releases/download";
const MAX_ARCHIVE_BYTES = 80 * 1024 * 1024;
const MAX_BINARY_BYTES = 150 * 1024 * 1024;
const RECEIPT = "verified.json";

function packageVersion() {
  return pkg.version;
}

function cacheRoot() {
  if (process.env.LEDGERFUL_MCP_CACHE_DIR) {
    return process.env.LEDGERFUL_MCP_CACHE_DIR;
  }
  if (process.platform === "win32" && process.env.LOCALAPPDATA) {
    return path.join(process.env.LOCALAPPDATA, "Ledgerful", "mcp-server");
  }
  if (process.platform === "darwin") {
    return path.join(os.homedir(), "Library", "Caches", "ledgerful-mcp-server");
  }
  return path.join(process.env.XDG_CACHE_HOME || path.join(os.homedir(), ".cache"), "ledgerful-mcp-server");
}

function configuredTag(env) {
  const tag = env.LEDGERFUL_MCP_RELEASE_TAG ?? pkg.ledgerfulEngineTag;
  if (typeof tag !== "string" || !tag || tag.trim() !== tag || /[\u0000-\u001f\u007f]/.test(tag) ||
      tag === "." || tag === "..") {
    throw new Error("Invalid Ledgerful release tag");
  }
  return tag;
}

function releaseBaseUrl(tag = configuredTag(process.env), env = process.env) {
  const base = env.LEDGERFUL_MCP_RELEASE_BASE_URL;
  if (base === undefined) {
    return `${GITHUB_RELEASES}/${encodeURIComponent(tag)}`;
  }
  const url = new URL(base);
  if (!["https:", "http:"].includes(url.protocol) || url.username || url.password || url.search || url.hash) {
    throw new Error("Release mirror must be an HTTP or HTTPS base URL without credentials, query or fragment");
  }
  return url.href.replace(/\/+$/, "");
}

function isSha256(value) {
  return typeof value === "string" && value.length === 64 && /^[0-9a-f]+$/i.test(value);
}

function resolveArchiveTrust(target, env, manifest) {
  const tag = configuredTag(env);
  const supplied = env.LEDGERFUL_MCP_RELEASE_SHA256;
  let sha256;
  if (tag !== pkg.ledgerfulEngineTag) {
    if (!isSha256(supplied)) {
      throw new Error("An alternate release tag requires LEDGERFUL_MCP_RELEASE_SHA256 from a trusted source for this platform");
    }
    sha256 = supplied.toLowerCase();
  } else {
    if (!manifest || manifest.tag !== tag || !Object.hasOwn(manifest.archives ?? {}, target.archive) ||
        !isSha256(manifest.archives[target.archive])) {
      throw new Error(`No packaged SHA-256 for ${tag} and ${target.archive}; use an official package or a trusted local binary override`);
    }
    sha256 = manifest.archives[target.archive].toLowerCase();
    if (supplied !== undefined && (!isSha256(supplied) || supplied.toLowerCase() !== sha256)) {
      throw new Error("The supplied SHA-256 differs from the package-pinned digest");
    }
  }
  return { tag, sha256, url: `${releaseBaseUrl(tag, env)}/${target.archive}` };
}

function readPackagedPins() {
  const file = path.join(__dirname, "engine-archive-pins.json");
  try {
    return JSON.parse(fs.readFileSync(file, "utf8"));
  } catch (error) {
    if (error.code === "ENOENT") {
      return null;
    }
    throw error;
  }
}

function installPath(root, target, release) {
  const key = crypto.createHash("sha256").update(JSON.stringify([release.tag, target.archive, release.sha256])).digest("hex");
  return path.join(root, "verified-v1", pkg.version, target.asset, key);
}

async function sha256File(file) {
  const stat = fs.lstatSync(file);
  if (!stat.isFile() || stat.size === 0 || stat.size > MAX_BINARY_BYTES) {
    throw new Error("Cached or extracted executable has invalid type or size");
  }
  const hash = crypto.createHash("sha256");
  for await (const chunk of fs.createReadStream(file)) {
    hash.update(chunk);
  }
  return hash.digest("hex");
}

async function readCache(installDir, target, release) {
  try {
    if (!fs.lstatSync(installDir).isDirectory()) {
      throw new Error("expected a regular cache directory");
    }
  } catch (error) {
    if (error.code === "ENOENT") {
      return null;
    }
    throw error;
  }

  try {
    const receiptPath = path.join(installDir, RECEIPT);
    const receiptStat = fs.lstatSync(receiptPath);
    if (!receiptStat.isFile() || receiptStat.size > 8192) {
      throw new Error("invalid verification receipt");
    }
    const receipt = JSON.parse(fs.readFileSync(receiptPath, "utf8"));
    const binary = path.join(installDir, target.binary);
    if (receipt.tag !== release.tag || receipt.archive !== target.archive ||
        receipt.archiveSha256 !== release.sha256 || !isSha256(receipt.binarySha256) ||
        receipt.binarySha256 !== await sha256File(binary)) {
      throw new Error("verification receipt or executable digest mismatch");
    }
    fs.accessSync(binary, fs.constants.X_OK);
    return binary;
  } catch (error) {
    throw new Error(`Invalid verified cache at ${installDir}; remove this cache entry and retry`, { cause: error });
  }
}

async function downloadVerifiedArchive(release, destination) {
  const response = await fetch(release.url, {
    headers: { "user-agent": `ledgerful-mcp-server/${packageVersion()}` },
    signal: AbortSignal.timeout(120_000)
  });
  if (!response.ok || !response.body) {
    throw new Error(`archive download failed: HTTP ${response.status}`);
  }
  let size = 0;
  const hash = crypto.createHash("sha256");
  await pipeline(Readable.fromWeb(response.body), new Transform({
    transform(chunk, encoding, callback) {
      size += chunk.length;
      if (size > MAX_ARCHIVE_BYTES) {
        callback(new Error("Release archive exceeds the download size cap"));
        return;
      }
      hash.update(chunk);
      callback(null, chunk);
    }
  }), fs.createWriteStream(destination, { flags: "wx", mode: 0o600 }));
  if (!size || hash.digest("hex") !== release.sha256) {
    throw new Error("Release archive SHA-256 does not match its trusted digest");
  }
}

async function extractArchive(archivePath, destination, target) {
  fs.mkdirSync(destination);
  if (target.extension === ".zip") {
    // Bind to the Windows PowerShell/.NET Framework overload directly.
    const extractZip = [
      "$ErrorActionPreference = 'Stop'",
      "Add-Type -AssemblyName System.IO.Compression.FileSystem",
      "[System.IO.Compression.ZipFile]::ExtractToDirectory($env:LEDGERFUL_ARCHIVE_INPUT, $env:LEDGERFUL_ARCHIVE_OUTPUT)"
    ].join("\n");
    await spawnFile(systemPowerShell(), [
      "-NoLogo", "-NoProfile", "-NonInteractive", "-Command", extractZip
    ], {
      env: { ...process.env, LEDGERFUL_ARCHIVE_INPUT: archivePath, LEDGERFUL_ARCHIVE_OUTPUT: destination }
    });
  } else {
    await spawnFile(systemTar(), ["-xzf", archivePath, "-C", destination]);
  }
}

async function installFromRelease(target, release, installDir) {
  const existing = await readCache(installDir, target, release);
  if (existing) {
    return existing;
  }
  const parent = path.dirname(installDir);
  fs.mkdirSync(parent, { recursive: true, mode: 0o700 });
  const temp = fs.mkdtempSync(path.join(parent, ".stage-"));
  try {
    const archive = path.join(temp, target.archive);
    await downloadVerifiedArchive(release, archive);
    const extract = path.join(temp, "extract");
    await extractArchive(archive, extract, target);
    const extractedBinary = target.extension === ".zip"
      ? path.join(extract, target.binary)
      : path.join(extract, target.asset, target.binary);
    const binarySha256 = await sha256File(extractedBinary);
    const prepared = path.join(temp, "ready");
    fs.mkdirSync(prepared, { mode: 0o700 });
    const binary = path.join(prepared, target.binary);
    fs.copyFileSync(extractedBinary, binary, fs.constants.COPYFILE_EXCL);
    if (process.platform !== "win32") {
      fs.chmodSync(binary, 0o700);
    }
    fs.writeFileSync(path.join(prepared, RECEIPT), JSON.stringify({
      tag: release.tag, archive: target.archive, archiveSha256: release.sha256, binarySha256
    }), { flag: "wx", mode: 0o600 });
    try {
      fs.renameSync(prepared, installDir);
    } catch (error) {
      // Another process may have finished the same verified installation first.
      if (!["EEXIST", "ENOTEMPTY", "EPERM", "EACCES"].includes(error.code)) {
        throw error;
      }
      const concurrent = await readCache(installDir, target, release);
      if (concurrent) {
        return concurrent;
      }
      throw error;
    }
    return path.join(installDir, target.binary);
  } finally {
    fs.rmSync(temp, { recursive: true, force: true });
  }
}

async function ensureBinary() {
  if (process.env.LEDGERFUL_MCP_BIN_OVERRIDE) {
    const override = path.resolve(process.env.LEDGERFUL_MCP_BIN_OVERRIDE);
    if (!fs.existsSync(override)) {
      throw new Error(`LEDGERFUL_MCP_BIN_OVERRIDE does not exist: ${override}`);
    }
    return override;
  }
  const target = resolveTarget();
  const env = process.env;
  const manifest = configuredTag(env) === pkg.ledgerfulEngineTag ? readPackagedPins() : null;
  const release = resolveArchiveTrust(target, env, manifest);
  return installFromRelease(target, release, installPath(cacheRoot(), target, release));
}

module.exports = { ensureBinary, installFromRelease, installPath, releaseBaseUrl, resolveArchiveTrust };
