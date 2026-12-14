#!/usr/bin/env bash
# Publisher build for a plugin-free client and its matching Rust/GPUI SDK.
# Plugin signing runs separately. Only the public verification key goes here.
set -euo pipefail

fail() { printf '%s\n' "$*" >&2; exit 2; }
usage() {
    fail 'Usage: PEREGRINE_DESKTOP_PUBLISHER=<64 lower hex> PEREGRINE_PACKAGE_NODE_HOME=<official Node directory> script/build-desktop-macos.sh [--dmg] NEW_OUTPUT_DIRECTORY'
}

dmg=0
if [[ "${1:-}" == --dmg ]]; then
    dmg=1
    shift
fi
[[ $# == 1 && -n "${1:-}" && "$1" != -* ]] || usage
[[ "$(uname -s)" == Darwin ]] || fail 'This build requires macOS.'
[[ "${PEREGRINE_DESKTOP_PUBLISHER:-}" =~ ^[0-9a-f]{64}$ && ! "$PEREGRINE_DESKTOP_PUBLISHER" =~ ^0+$ ]] ||
    fail 'PEREGRINE_DESKTOP_PUBLISHER must be the 32-byte Ed25519 public key in lowercase hex.'
[[ -n "${PEREGRINE_PACKAGE_NODE_HOME:-}" && -d "$PEREGRINE_PACKAGE_NODE_HOME" ]] ||
    fail 'Set PEREGRINE_PACKAGE_NODE_HOME to an unpacked official Node distribution.'
[[ -z "${CARGO_BUILD_TARGET:-}" ]] || fail 'Use the native macOS toolchain without CARGO_BUILD_TARGET.'
[[ ! -e "$1" && ! -L "$1" ]] || fail "Output already exists: $1"

root="$(cd "$(dirname "$0")/.." && pwd -P)"
PEREGRINE_PACKAGE_NODE_HOME="$(cd "$PEREGRINE_PACKAGE_NODE_HOME" && pwd -P)"
node="$PEREGRINE_PACKAGE_NODE_HOME/bin/node"
[[ -x "$node" && -f "$PEREGRINE_PACKAGE_NODE_HOME/LICENSE" &&
   -f "$PEREGRINE_PACKAGE_NODE_HOME/lib/node_modules/npm/bin/npm-cli.js" ]] ||
    fail 'The Node distribution must include node, npm and LICENSE.'
"$node" -e 'if (Number(process.versions.node.split(".")[0]) < 24) process.exit(1)' ||
    fail 'Use Node 24 or later.'
export PEREGRINE_PACKAGE_NODE_HOME PEREGRINE_DESKTOP_PUBLISHER
unset PEREGRINE_DESKTOP_ABI PEREGRINE_NATIVE_TEST_SOURCE

mkdir -p "${CARGO_TARGET_DIR:-$root/target}"
CARGO_TARGET_DIR="$(cd "${CARGO_TARGET_DIR:-$root/target}" && pwd -P)"
export CARGO_TARGET_DIR
# Cargo releases its lock between passes. Keep the runtime, SDK export and
# client packaging in the same critical section, even for a second QA build.
build_lock="$CARGO_TARGET_DIR/.peregrine-desktop-build"
mkdir "$build_lock" 2>/dev/null ||
    fail "Cannot reserve $CARGO_TARGET_DIR. Use a separate CARGO_TARGET_DIR for concurrent desktop builds."
work=""
cleanup() {
    if [[ -n "$work" ]]; then rm -rf "$work"; fi
    rmdir "$build_lock"
}
trap cleanup EXIT
mkdir -p "$(dirname "$1")"
mkdir "$1"
out="$(cd "$1" && pwd -P)"
work="$(mktemp -d /private/tmp/peregrine-desktop.XXXXXXXX)"
mkdir -p "$work/client/src" "$work/empty" "$work/frameworks" "$work/disk"
cd "$root"
unset PEREGRINE_SIGNED_RG_BIN PEREGRINE_SIGNED_RG_SHA256 PEREGRINE_SIGNED_RG_SIZE
if [[ "${PEREGRINE_CODESIGN_IDENTITY:--}" != "-" ]]; then
    host="$(rustc -vV | awk '/^host:/ {print $2}')"
    PEREGRINE_SIGNED_RG_BIN="$(python3 script/package-rg.py "$host" "$work/rg")"
    codesign --force --options runtime --timestamp --identifier com.peregrine.desktop.rg \
        --sign "$PEREGRINE_CODESIGN_IDENTITY" "$PEREGRINE_SIGNED_RG_BIN"
    PEREGRINE_SIGNED_RG_SHA256="$(shasum -a 256 < "$PEREGRINE_SIGNED_RG_BIN" | awk '{print $1}')"
    PEREGRINE_SIGNED_RG_SIZE="$(stat -f %z "$PEREGRINE_SIGNED_RG_BIN")"
    export PEREGRINE_SIGNED_RG_BIN PEREGRINE_SIGNED_RG_SHA256 PEREGRINE_SIGNED_RG_SIZE
fi

# Keep the publisher entry point outside the host workspace. Seed its own
# resolution with the host lock, then freeze it for the ABI-bound second pass.
client="$work/client/Cargo.toml"
cp "$root/Cargo.lock" "$work/client/Cargo.lock"
toml_path() { "$node" -e 'process.stdout.write(JSON.stringify(process.argv[1]))' "$1"; }
cat > "$client" <<EOF
[package]
name = "peregrine-desktop"
version = "1.0.0"
edition = "2024"
publish = false

[workspace]
resolver = "3"

[dependencies]
peregrine = { path = $(toml_path "$root/crates/peregrine") }
peregrine_desktop_sdk = { path = $(toml_path "$root/sdk/desktop/runtime") }
EOF
cat > "$work/client/src/main.rs" <<'EOF'
fn main() {
    std::hint::black_box(peregrine_desktop_sdk::desktop::runtime());
    peregrine::run(&[]);
}
EOF

build_client() {
    local log="$1"
    shift
    if ! cargo rustc --manifest-path "$client" --offline --release --message-format=json "$@" -- \
        -Cprefer-dynamic -Clink-arg=-Wl,-rpath,@executable_path/../Frameworks > "$log"; then
        "$node" - "$log" <<'JS'
const lines = require("node:fs").readFileSync(process.argv[2], "utf8").split("\n");
for (const line of lines.filter(Boolean)) {
  const { message } = JSON.parse(line);
  if (message?.rendered) process.stderr.write(message.rendered);
}
JS
        exit 1
    fi
}

sha256() { shasum -a 256 < "$1" | awk '{ print $1 }'; }
release="$CARGO_TARGET_DIR/release"
binary="$release/peregrine-desktop"
sdk=libperegrine_desktop_sdk.dylib
build_client "$work/bootstrap.jsonl"
cp "$release/$sdk" "$out/$sdk"
PEREGRINE_DESKTOP_ABI="$(sha256 "$out/$sdk")"
export PEREGRINE_DESKTOP_ABI
build_client "$out/host.jsonl" --locked
[[ "$(sha256 "$release/$sdk")" == "$PEREGRINE_DESKTOP_ABI" ]] ||
    fail 'The shared SDK changed between builds. Use an exclusive Cargo target directory.'

# Export while Cargo can still inspect the temporary client manifest. The kit
# contains the release SDK and its public dependency closure, not the client.
"$node" "$root/sdk/desktop/export.mjs" --artifacts "$out/host.jsonl" --out "$out/sdk"
[[ "$(sha256 "$out/sdk/lib/$sdk")" == "$PEREGRINE_DESKTOP_ABI" ]] ||
    fail 'The exported developer kit contains a different SDK.'

otool -L "$binary" > "$work/linked"
grep -Fq "@rpath/$sdk " "$work/linked" || fail 'Client did not link the shared desktop SDK.'
stdlib="$(awk '/@rpath\/libstd-.*dylib / { sub(/^.*@rpath\//, "", $1); print $1 }' "$work/linked")"
[[ "$stdlib" =~ ^libstd-[0-9a-f]+\.dylib$ ]] || fail 'Expected exactly one shared Rust standard library.'
cp "$out/$sdk" "$work/frameworks/$sdk"
cp "$(rustc --print target-libdir)/$stdlib" "$work/frameworks/$stdlib"

app="$work/disk/Peregrine.app"
PEREGRINE_PACKAGED_PLUGINS="$work/empty" PEREGRINE_DESKTOP_RUNTIME="$work/frameworks" \
    "$root/script/package-macos.sh" "$binary" "$app"
plugins="$app/Contents/Resources/plugins"
[[ -d "$plugins" && -z "$(ls -A "$plugins")" ]] || fail 'Unexpected packaged plugins.'
if [[ "$dmg" == 1 ]]; then
    ln -s /Applications "$work/disk/Applications"
    hdiutil create -quiet -volname Peregrine -srcfolder "$work/disk" -format UDZO -fs HFS+ "$out/Peregrine.dmg"
    if [[ "${PEREGRINE_CODESIGN_IDENTITY:--}" != "-" ]]; then
        codesign --timestamp --sign "$PEREGRINE_CODESIGN_IDENTITY" "$out/Peregrine.dmg"
        codesign --verify --strict "$out/Peregrine.dmg"
    fi
    hdiutil verify -quiet "$out/Peregrine.dmg"
fi
mv "$app" "$out/Peregrine.app"
printf '%s\n' "$PEREGRINE_DESKTOP_ABI" > "$out/desktop-abi.txt"
printf 'Client: %s/Peregrine.app\nDeveloper kit: %s/sdk\nSDK SHA-256: %s\n' "$out" "$out" "$PEREGRINE_DESKTOP_ABI"
