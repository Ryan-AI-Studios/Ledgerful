"use strict";

const fs = require("node:fs");
const path = require("node:path");

function windowsSystem32(env) {
  const root = env.SystemRoot;
  if (typeof root !== "string" || !/^[a-z]:\\[^\x00-\x1f<>:"/|?*]+$/i.test(root) ||
      path.win32.normalize(root) !== root || root.split("\\").slice(1).some((part) => /[ .]$/.test(part))) {
    throw new Error("SystemRoot must name a normalized local Windows directory");
  }
  return path.win32.join(root, "System32");
}

function systemPowerShell(env = process.env) {
  return path.win32.join(windowsSystem32(env), "WindowsPowerShell", "v1.0", "powershell.exe");
}

function systemTar(platform = process.platform, env = process.env) {
  if (platform === "win32") {
    return path.win32.join(windowsSystem32(env), "tar.exe");
  }
  if (platform === "darwin") {
    return "/usr/bin/tar";
  }
  if (platform === "linux") {
    return fs.existsSync("/usr/bin/tar") ? "/usr/bin/tar" : "/bin/tar";
  }
  throw new Error(`No system tar for ${platform}`);
}

module.exports = { systemPowerShell, systemTar };
