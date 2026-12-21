#!/usr/bin/env bash
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
default_output="$root/target/Dolina.app"
bundle_id=com.dolina.desktop
executable=dolina
if [[ "${1:-}" == --acceptance ]]; then
    bundle_id=com.dolina.acceptance
    executable=dolina-acceptance
    # acceptance::enter keeps its HOME, working directory and data beside the
    # bundle. Keep all of them out of Documents even when the checkout is there.
    checkout="$(printf '%s' "$root" | shasum -a 256 | cut -c1-16)"
    default_output="$HOME/Library/Application Support/Dolina Acceptance/$checkout/Dolina 验收实例.app"
    shift
fi
binary="${1:-}"
output="${2:-$default_output}"
# Keep local builds on a stable signing identity when one is available. An ad hoc
# signature changes with every build, so macOS treats each upgrade as a new app
# and asks again for folders such as Documents. Plugin services wait on that
# prompt and time out. Release builds still use DOLINA_CODESIGN_IDENTITY.
local_identity=-
if [[ "${DOLINA_CODESIGN_IDENTITY:--}" == "-" ]]; then
    local_identity="${DOLINA_LOCAL_CODESIGN_IDENTITY:-}"
    if [[ -z "$local_identity" ]]; then
        identities="$(security find-identity -v -p codesigning 2>/dev/null || true)"
        local_identity="$(awk '/"Apple Development: /{print $2; exit}' <<< "$identities")"
        local_identity="${local_identity:--}"
    fi
fi

if [[ "$(uname -s)" != Darwin || "$output" != *.app || $# -gt 2 ]]; then
    printf 'Usage on macOS: %s [--acceptance] [path-to-dolina-binary] [output.app]\n' "$0" >&2
    exit 2
fi

if [[ -z "$binary" ]]; then
    cargo build --manifest-path "$root/Cargo.toml" --target-dir "$root/target" --release -p dolina
    binary="$root/target/release/dolina"
fi
if [[ ! -f "$binary" || ! -x "$binary" ]]; then
    printf 'Dolina executable not found: %s\n' "$binary" >&2
    exit 2
fi

if [[ -L "$output" ]] || { [[ -e "$output" ]] && [[ "$(plutil -extract CFBundleIdentifier raw "$output/Contents/Info.plist" 2>/dev/null || true)" != "$bundle_id" ]]; }; then
    printf 'Refusing to replace a path that is not a Dolina app bundle: %s\n' "$output" >&2
    exit 2
fi

mkdir -p "$(dirname "$output")"
staging="$(mktemp -d "$(dirname "$output")/.dolina.XXXXXX")"
cleanup() {
    if [[ -e "$staging/previous.app" && ! -e "$output" ]]; then
        mv "$staging/previous.app" "$output" || return
    fi
    rm -rf "$staging"
}
trap cleanup EXIT
bundle="$staging/Dolina.app"
mkdir -p "$bundle/Contents/MacOS" "$bundle/Contents/Resources"
install -m 755 "$binary" "$bundle/Contents/MacOS/$executable"
# Match the client binary, even when the build host has a different CPU.
case "$(lipo -archs "$binary")" in
    arm64) rg_target=aarch64-apple-darwin ;;
    x86_64) rg_target=x86_64-apple-darwin ;;
    *) echo "Expected a thin ARM64 or x86_64 client" >&2; exit 2 ;;
esac
rg_file="$(python3 "$root/script/package-rg.py" "$rg_target" "$bundle")"
if [[ "${DOLINA_CODESIGN_IDENTITY:--}" != "-" ]]; then
    # The publisher signs before cargo builds so the final digest is embedded.
    : "${DOLINA_SIGNED_RG_BIN:?Use build-desktop-macos.sh for a Developer ID build}"
    [[ "$(shasum -a 256 < "$DOLINA_SIGNED_RG_BIN" | awk '{print $1}')" == "$DOLINA_SIGNED_RG_SHA256" ]]
    install -m 755 "$DOLINA_SIGNED_RG_BIN" "$rg_file"
    codesign --verify --strict "$rg_file"
fi
if [[ -n "${DOLINA_DESKTOP_RUNTIME:-}" ]]; then
    frameworks="$bundle/Contents/Frameworks"
    mkdir -p "$frameworks"
    stdlib=$(otool -L "$binary" | awk '/@rpath\/libstd-.*dylib / {sub(/^.*@rpath\//, "", $1); print $1}')
    [[ "$stdlib" == libstd-*.dylib && "$stdlib" != */* ]] || exit 2
    for library in libdolina_desktop_sdk.dylib "$stdlib"; do
        install -m 755 "$DOLINA_DESKTOP_RUNTIME/$library" "$frameworks/$library"
        if [[ "${DOLINA_CODESIGN_IDENTITY:--}" == "-" ]]; then
            codesign --force --sign "$local_identity" "$frameworks/$library"
        else
            codesign --force --options runtime --timestamp --sign "$DOLINA_CODESIGN_IDENTITY" "$frameworks/$library"
        fi
    done
fi
install -m 644 "$root/crates/dolina/macos/Info.plist" "$bundle/Contents/Info.plist"
if [[ -n "${DOLINA_DESKTOP_RUNTIME:-}" ]]; then
    [[ "${DOLINA_DESKTOP_ABI:-}" =~ ^[0-9a-f]{64}$ && "${DOLINA_DESKTOP_PUBLISHER:-}" =~ ^[0-9a-f]{64}$ ]] ||
        { echo "Desktop SDK digest and verification key required" >&2; exit 2; }
    plutil -insert DolinaDesktopABI -string "$DOLINA_DESKTOP_ABI" "$bundle/Contents/Info.plist"
    plutil -insert DolinaDesktopPublisher -string "$DOLINA_DESKTOP_PUBLISHER" "$bundle/Contents/Info.plist"
fi
install -m 644 "$root/crates/dolina/macos/AppIcon.icns" "$bundle/Contents/Resources/AppIcon.icns"
# Ship local install sources with the app. Worker permissions are reviewed at install time.
plugin_resources="$bundle/Contents/Resources/plugins"
mkdir -p "$plugin_resources"
# A publisher may provide a pre-reviewed directory of unpacked packages.
# Regular builds with no external composition retain the example catalog.
sources="${DOLINA_PACKAGED_PLUGINS:-$root/examples/plugins}"
[[ -d "$sources" ]] || { echo "Missing package directory: $sources" >&2; exit 2; }
for folder in "$sources"/*; do
    [[ -f "$folder/dolina-plugin.json" || -f "$folder/.codex-plugin/plugin.json" ]] || continue
    if [[ -n "${DOLINA_PACKAGED_PLUGINS:-}" ]]; then
        "$bundle/Contents/MacOS/$executable" --plugin-worker-dev validate "$folder" >/dev/null
        mkdir "$plugin_resources/${folder##*/}"
        # Copy exactly the reviewed files, including executable permissions.
        rsync -rp "$folder/" "$plugin_resources/${folder##*/}/"
        continue
    fi
    rsync -r --exclude='mock-*.mjs' --exclude='*.test.mjs' --exclude='.DS_Store' "$folder/" "$plugin_resources/${folder##*/}/"
done
if [[ -n "${DOLINA_PACKAGE_NODE_HOME:-}" ]]; then
    # Only ship the official runtime and npm, never global packages or user settings.
    from="$DOLINA_PACKAGE_NODE_HOME"
    runtime="$bundle/Contents/Resources/runtime"
    "$from/bin/node" -e 'if (Number(process.versions.node.split(".")[0]) < 24) process.exit(1)'
    mkdir -p "$runtime/bin" "$runtime/lib/node_modules/npm"
    install -m 755 "$from/bin/node" "$runtime/bin/node"
    install -m 644 "$from/LICENSE" "$runtime/LICENSE"
    rsync -rp --exclude='.npmrc' --exclude='.DS_Store' "$from/lib/node_modules/npm/" "$runtime/lib/node_modules/npm/"
    cat > "$runtime/bin/npm" <<'SH'
#!/bin/sh
bin=$(dirname "$0")
exec "$bin/node" "$bin/../lib/node_modules/npm/bin/npm-cli.js" "$@"
SH
    chmod 755 "$runtime/bin/npm"
    "$runtime/bin/npm" --version >/dev/null
fi
if [[ "$executable" == dolina-acceptance ]]; then
    plist="$bundle/Contents/Info.plist"
    plutil -replace CFBundleIdentifier -string "$bundle_id" "$plist"
    plutil -replace CFBundleExecutable -string "$executable" "$plist"
    plutil -replace CFBundleName -string "Dolina 验收实例" "$plist"
    plutil -replace CFBundleDisplayName -string "Dolina 验收实例" "$plist"
fi
if [[ -n "${DOLINA_PACKAGE_VERSION:-}" ]]; then
    plutil -replace CFBundleShortVersionString -string "$DOLINA_PACKAGE_VERSION" "$bundle/Contents/Info.plist"
fi
if [[ -n "${DOLINA_PACKAGE_BUILD:-}" ]]; then
    plutil -replace CFBundleVersion -string "$DOLINA_PACKAGE_BUILD" "$bundle/Contents/Info.plist"
fi
plutil -lint "$bundle/Contents/Info.plist"
# Computer control runs this driver inside Dolina, so macOS asks for
# Dolina's own Accessibility and Screen Recording switches. The nested app
# keeps its own signature.
driver_app="${DOLINA_CUA_DRIVER_APP:-/Applications/CuaDriver.app}"
if [[ -x "$driver_app/Contents/MacOS/cua-driver" ]]; then
    mkdir -p "$bundle/Contents/Helpers"
    ditto "$driver_app" "$bundle/Contents/Helpers/CuaDriver.app"
else
    printf 'Computer control driver not found at %s; packaging without it.\n' "$driver_app" >&2
fi
if [[ "${DOLINA_CODESIGN_IDENTITY:--}" == "-" ]]; then
    codesign --force --sign "$local_identity" "$bundle"
else
    codesign --force --options runtime --timestamp --sign "$DOLINA_CODESIGN_IDENTITY" "$bundle"
fi
codesign --verify --strict "$bundle"
if [[ -e "$output" ]]; then
    mv "$output" "$staging/previous.app"
fi
mv "$bundle" "$output"
printf '%s\n' "$output"
