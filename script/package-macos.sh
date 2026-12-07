#!/usr/bin/env bash
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
binary="${1:-}"
output="${2:-$root/target/Peregrine.app}"

if [[ "$(uname -s)" != Darwin || "$output" != *.app || $# -gt 2 ]]; then
    printf 'Usage on macOS: %s [path-to-peregrine-binary] [output.app]\n' "$0" >&2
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

if [[ -L "$output" ]] || { [[ -e "$output" ]] && [[ "$(plutil -extract CFBundleIdentifier raw "$output/Contents/Info.plist" 2>/dev/null || true)" != "com.peregrine.desktop" ]]; }; then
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
mkdir -p "$bundle/Contents/MacOS"
install -m 755 "$binary" "$bundle/Contents/MacOS/peregrine"
install -m 644 "$root/crates/peregrine/macos/Info.plist" "$bundle/Contents/Info.plist"
if [[ -n "${PEREGRINE_PACKAGE_VERSION:-}" ]]; then
    plutil -replace CFBundleShortVersionString -string "$PEREGRINE_PACKAGE_VERSION" "$bundle/Contents/Info.plist"
fi
if [[ -n "${PEREGRINE_PACKAGE_BUILD:-}" ]]; then
    plutil -replace CFBundleVersion -string "$PEREGRINE_PACKAGE_BUILD" "$bundle/Contents/Info.plist"
fi
plutil -lint "$bundle/Contents/Info.plist"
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
