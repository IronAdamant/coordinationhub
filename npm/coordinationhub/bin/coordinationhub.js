#!/usr/bin/env node
"use strict";

// Runs the CoordinationHub binary from the platform package npm installed
// as an optional dependency, passing the arguments, stdio and exit code.
const { spawn } = require("child_process");
const path = require("path");

const names = {
  "linux-x64": "@iron_adamant/coordinationhub-linux-x64",
  "linux-arm64": "@iron_adamant/coordinationhub-linux-arm64",
  "darwin-x64": "@iron_adamant/coordinationhub-darwin-x64",
  "darwin-arm64": "@iron_adamant/coordinationhub-darwin-arm64",
  "win32-x64": "@iron_adamant/coordinationhub-windows-x64",
};

function binaryPath() {
  const pkg = names[process.platform + "-" + process.arch] || "";
  const file = process.platform === "win32" ? "coordinationhub.exe" : "coordinationhub";
  if (!pkg) {
    console.error("No CoordinationHub binary is published for " + process.platform + " " + process.arch);
    process.exit(1);
  }
  let root;
  try {
    root = path.dirname(require.resolve(pkg + "/package.json"));
  } catch (_err) {
    console.error(
      "The platform package " + pkg + " is not installed. " +
      "Install CoordinationHub from the GitHub Release, or reinstall so the optional dependency for this OS is selected."
    );
    process.exit(1);
  }
  return path.join(root, file);
}

const child = spawn(binaryPath(), process.argv.slice(2), { stdio: "inherit" });
child.on("error", (err) => {
  console.error("Failed to start coordinationhub: " + err.message);
  process.exit(1);
});
child.on("exit", (code, signal) => {
  if (signal) {
    process.kill(process.pid, signal);
    return;
  }
  process.exit(code == null ? 1 : code);
});
