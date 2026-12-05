#!/usr/bin/env bash
# Pack every npm package, then run the launcher against the local release binary.
# Usage: from anywhere, after `cargo build --release --locked`.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"

os="$(uname -s)"
mach="$(uname -m)"
ext=""
case "$os" in
  Linux)
    case "$mach" in
      x86_64) id=linux-x64 ;;
      aarch64|arm64) id=linux-arm64 ;;
      *) echo "unsupported linux $mach"; exit 1 ;;
    esac
    ;;
  Darwin)
    case "$mach" in
      x86_64) id=darwin-x64 ;;
      arm64) id=darwin-arm64 ;;
      *) echo "unsupported darwin $mach"; exit 1 ;;
    esac
    ;;
  MINGW*|MSYS*|CYGWIN*)
    id=windows-x64
    ext=".exe"
    ;;
  *)
    echo "unsupported $os $mach"
    exit 1
    ;;
esac

ver="$(grep -m 1 '^version = ' Cargo.toml | cut -d '"' -f 2)"
export VER="$ver"

node -e '
const fs = require("fs");
const server = JSON.parse(fs.readFileSync("server.json", "utf8"));
const pkg = JSON.parse(fs.readFileSync("npm/coordinationhub/package.json", "utf8"));
if (server.$schema !== "https://static.modelcontextprotocol.io/schemas/2025-12-11/server.schema.json") {
  throw new Error("server.json schema");
}
if (server.description.length < 1 || server.description.length > 100) {
  throw new Error("description length " + server.description.length);
}
if (server.name !== "io.github.IronAdamant/coordinationhub") throw new Error("server name");
if (pkg.mcpName !== server.name) throw new Error("mcpName");
if (pkg.dependencies && Object.keys(pkg.dependencies).length) throw new Error("dependencies");
const ids = ["darwin-arm64", "darwin-x64", "linux-arm64", "linux-x64", "windows-x64"];
const expect = ids.map((id) => "@iron_adamant/coordinationhub-" + id);
const optional = Object.keys(pkg.optionalDependencies || {}).sort();
if (optional.join("\n") !== expect.join("\n")) throw new Error("optionalDependencies");
const ver = process.env.VER;
for (const name of expect) {
  if (pkg.optionalDependencies[name] !== ver) throw new Error("optionalDependencies version " + name);
}
for (const id of ids) {
  const plat = JSON.parse(fs.readFileSync("npm/coordinationhub-" + id + "/package.json", "utf8"));
  if (plat.name !== "@iron_adamant/coordinationhub-" + id) throw new Error("platform name " + id);
  if (plat.version !== ver) throw new Error("platform version " + id);
}
const entry = server.packages && server.packages[0];
if (!entry || entry.registryType !== "npm") throw new Error("registryType");
if (entry.identifier !== pkg.name) throw new Error("identifier");
if (!entry.transport || entry.transport.type !== "stdio") throw new Error("transport");
const args = entry.packageArguments || [];
if (args.length !== 1 || args[0].type !== "positional" || args[0].value !== "serve-mcp") {
  throw new Error("serve-mcp argument");
}
if (entry.version !== ver || pkg.version !== ver || server.version !== ver) {
  throw new Error("version");
}
'

stage="$(mktemp -d)"
out="$(mktemp -d)"
work="$(mktemp -d)"
cleanup() { rm -rf "$stage" "$out" "$work"; }
trap cleanup EXIT

cp -a "$root/npm/." "$stage/"
pkg="coordinationhub-${id}"
src="target/release/coordinationhub${ext}"
if [ ! -f "$src" ]; then
  echo "missing $src. Run: cargo build --release --locked"
  exit 1
fi
cp "$src" "$stage/$pkg/coordinationhub${ext}"
if [ -z "$ext" ]; then
  chmod +x "$stage/$pkg/coordinationhub"
fi

shopt -s nullglob
dirs=("$stage"/coordinationhub "$stage"/coordinationhub-*)
if [ "${#dirs[@]}" -ne 6 ]; then
  echo "expected 6 npm packages, found ${#dirs[@]}"
  exit 1
fi
for dir in "${dirs[@]}"; do
  npm pack --quiet --pack-destination "$out" "$dir" >/dev/null
done

main_tgz="$out/iron_adamant-coordinationhub-${ver}.tgz"
plat_tgz="$out/iron_adamant-${pkg}-${ver}.tgz"
test -f "$main_tgz"
test -f "$plat_tgz"
main_list="$(tar -tzf "$main_tgz")"
plat_list="$(tar -tzf "$plat_tgz")"
[[ "$main_list" == *"package/bin/coordinationhub.js"* ]]
[[ "$plat_list" == *"package/coordinationhub${ext}"* ]]

mkdir -p "$work/node_modules/@iron_adamant"
tar -xzf "$main_tgz" -C "$work/node_modules/@iron_adamant"
mv "$work/node_modules/@iron_adamant/package" "$work/node_modules/@iron_adamant/coordinationhub"
tar -xzf "$plat_tgz" -C "$work/node_modules/@iron_adamant"
mv "$work/node_modules/@iron_adamant/package" "$work/node_modules/@iron_adamant/$pkg"

launcher="$work/node_modules/@iron_adamant/coordinationhub/bin/coordinationhub.js"
got="$(node "$launcher" --version)"
[ "$got" = "coordinationhub ${ver}" ] || { echo "--version printed: $got"; exit 1; }

# The server keeps its store in a temporary folder, never the home directory.
export COORDINATIONHUB_STORAGE_DIR="$work/store"
req='{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"ci","version":"0"}}}'
resp="$(printf '%s\n' "$req" | node "$launcher" serve-mcp)"
RESP="$resp" node -e '
const info = JSON.parse(process.env.RESP).result.serverInfo;
if (info.name !== "coordinationhub" || info.version !== process.env.VER) {
  throw new Error("serverInfo " + JSON.stringify(info));
}
'

echo "npm pack ok ($pkg)"
