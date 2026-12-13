#!/usr/bin/env bash
# Explicit publisher operation. Never upload from a build, install or test.
set -euo pipefail
fail() { printf '%s\n' "$*" >&2; exit 2; }
[[ $# == 3 && "$1" == --submit && -n "$3" ]] ||
  fail 'usage: notarize-desktop-macos.sh --submit RELEASE_DIRECTORY KEYCHAIN_PROFILE'
dir="$(cd "$2" && pwd -P)"
identity="${PEREGRINE_CODESIGN_IDENTITY:-}"
[[ -n "$identity" && "$identity" != - ]] || fail 'Developer ID Application identity required'
app="$dir/Peregrine.app"
image="$dir/Peregrine-notarized.dmg"
[[ -d "$app" && ! -L "$app" && ! -e "$image" && ! -L "$image" ]] || fail 'Missing original app or output exists'
codesign --verify --deep --strict "$app"
info="$(codesign -dv --verbose=4 "$app" 2>&1)"
grep -q '^Authority=Developer ID Application:' <<<"$info" || fail 'Refusing ad hoc or development signature'
grep -q 'flags=.*runtime' <<<"$info" || fail 'Hardened runtime required'
team="$(awk -F= '/^TeamIdentifier=/{print $2}' <<<"$info")"
[[ "$team" =~ ^[A-Z0-9]{10}$ ]] || fail 'Missing application Team ID'
scratch="$(mktemp -d "$dir/.notary.XXXXXXXX")"
trap 'rm -rf "$scratch"' EXIT
mkdir "$scratch/disk"
ditto "$app" "$scratch/disk/Peregrine.app"
ln -s /Applications "$scratch/disk/Applications"
archive="$scratch/Peregrine.dmg"
hdiutil create -quiet -volname Peregrine -srcfolder "$scratch/disk" -format UDZO -fs HFS+ "$archive"
codesign --timestamp --sign "$identity" "$archive"
codesign --verify --strict "$archive"
codesign -dv --verbose=4 "$archive" 2>&1 | grep -Fx "TeamIdentifier=$team" >/dev/null ||
  fail 'Installer and app must belong to the same Developer ID team'
xcrun notarytool submit "$archive" --keychain-profile "$3" --wait --output-format json > "$scratch/response.json"
if [[ "$(plutil -extract status raw "$scratch/response.json")" != Accepted ]]; then
  plutil -extract id raw "$scratch/response.json" >&2
  fail 'Notarization was not accepted. Retrieve the notarytool log using the submission id.'
fi
xcrun stapler staple "$archive"
xcrun stapler validate "$archive"
hdiutil verify -quiet "$archive"
spctl -a -t open --context context:primary-signature -v "$archive"
mv -n "$archive" "$image"
[[ ! -e "$archive" ]] || fail 'Output appeared during submission'
shasum -a 256 "$image"
