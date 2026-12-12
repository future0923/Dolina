#!/usr/bin/env bash
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
default_output="$root/target/Peregrine.app"
bundle_id=com.peregrine.desktop
executable=peregrine
if [[ "${1:-}" == --acceptance ]]; then
    bundle_id=com.peregrine.acceptance
    executable=peregrine-acceptance
    default_output="$root/target/acceptance/Peregrine 验收实例.app"
    shift
fi
binary="${1:-}"
output="${2:-$default_output}"

if [[ "$(uname -s)" != Darwin || "$output" != *.app || $# -gt 2 ]]; then
    printf 'Usage on macOS: %s [--acceptance] [path-to-peregrine-binary] [output.app]\n' "$0" >&2
    exit 2
fi

if [[ -z "$binary" ]]; then
    cargo build --manifest-path "$root/Cargo.toml" --target-dir "$root/target" --release -p peregrine
    binary="$root/target/release/peregrine"
fi
if [[ ! -f "$binary" || ! -x "$binary" ]]; then
    printf 'Peregrine executable not found: %s\n' "$binary" >&2
    exit 2
fi

if [[ -L "$output" ]] || { [[ -e "$output" ]] && [[ "$(plutil -extract CFBundleIdentifier raw "$output/Contents/Info.plist" 2>/dev/null || true)" != "$bundle_id" ]]; }; then
    printf 'Refusing to replace a path that is not a Peregrine app bundle: %s\n' "$output" >&2
    exit 2
fi

mkdir -p "$(dirname "$output")"
staging="$(mktemp -d "$(dirname "$output")/.peregrine.XXXXXX")"
cleanup() {
    if [[ -e "$staging/previous.app" && ! -e "$output" ]]; then
        mv "$staging/previous.app" "$output" || return
    fi
    rm -rf "$staging"
}
trap cleanup EXIT
bundle="$staging/Peregrine.app"
mkdir -p "$bundle/Contents/MacOS" "$bundle/Contents/Resources"
install -m 755 "$binary" "$bundle/Contents/MacOS/$executable"
install -m 644 "$root/crates/peregrine/macos/Info.plist" "$bundle/Contents/Info.plist"
install -m 644 "$root/crates/peregrine/macos/AppIcon.icns" "$bundle/Contents/Resources/AppIcon.icns"
# Ship local install sources with the app. Worker permissions are reviewed at install time.
plugin_resources="$bundle/Contents/Resources/plugins"
mkdir -p "$plugin_resources"
for folder in "$root"/examples/plugins/*; do
    [[ -f "$folder/peregrine-plugin.json" || -f "$folder/.codex-plugin/plugin.json" ]] || continue
    rsync -r --exclude='mock-*.mjs' --exclude='*.test.mjs' --exclude='.DS_Store' "$folder/" "$plugin_resources/${folder##*/}/"
done
if [[ "$executable" == peregrine-acceptance ]]; then
    plist="$bundle/Contents/Info.plist"
    plutil -replace CFBundleIdentifier -string "$bundle_id" "$plist"
    plutil -replace CFBundleExecutable -string "$executable" "$plist"
    plutil -replace CFBundleName -string "Peregrine 验收实例" "$plist"
    plutil -replace CFBundleDisplayName -string "Peregrine 验收实例" "$plist"
fi
if [[ -n "${PEREGRINE_PACKAGE_VERSION:-}" ]]; then
    plutil -replace CFBundleShortVersionString -string "$PEREGRINE_PACKAGE_VERSION" "$bundle/Contents/Info.plist"
fi
if [[ -n "${PEREGRINE_PACKAGE_BUILD:-}" ]]; then
    plutil -replace CFBundleVersion -string "$PEREGRINE_PACKAGE_BUILD" "$bundle/Contents/Info.plist"
fi
plutil -lint "$bundle/Contents/Info.plist"
# Computer control runs this driver inside Peregrine, so macOS asks for
# Peregrine's own Accessibility and Screen Recording switches. The nested app
# keeps its own signature.
driver_app="${PEREGRINE_CUA_DRIVER_APP:-/Applications/CuaDriver.app}"
if [[ -x "$driver_app/Contents/MacOS/cua-driver" ]]; then
    mkdir -p "$bundle/Contents/Helpers"
    ditto "$driver_app" "$bundle/Contents/Helpers/CuaDriver.app"
else
    printf 'Computer control driver not found at %s; packaging without it.\n' "$driver_app" >&2
fi
if [[ "${PEREGRINE_CODESIGN_IDENTITY:--}" == "-" ]]; then
    codesign --force --sign - "$bundle"
else
    codesign --force --options runtime --timestamp --sign "$PEREGRINE_CODESIGN_IDENTITY" "$bundle"
fi
codesign --verify --strict "$bundle"
if [[ -e "$output" ]]; then
    mv "$output" "$staging/previous.app"
fi
mv "$bundle" "$output"
printf '%s\n' "$output"
