#!/usr/bin/env bash
# Download the pi release for this machine, verify its checksum, and install it as
# $PI_TOOLS_DIR/pi-<version> with a pi-current link. Put $PI_TOOLS_DIR/pi-current on PATH.
# Usage: script/fetch-pi.sh [version]   (PI_TOOLS_DIR defaults to ~/Tools, proxies come from https_proxy / http_proxy)
set -euo pipefail

version="${1:-1.7.0}"
tools_dir="${PI_TOOLS_DIR:-$HOME/Tools}"
install_dir="$tools_dir/pi-$version"
base_url="https://github.com/earendil-works/pi/releases/download/v$version"

case "$(uname -s)" in
  Darwin) os=darwin ;;
  Linux) os=linux ;;
  MINGW* | MSYS* | CYGWIN*) os=windows ;;
  *) echo "unsupported OS: $(uname -s)" >&2; exit 1 ;;
esac
case "$(uname -m)" in
  arm64 | aarch64) arch=arm64 ;;
  x86_64 | amd64) arch=x64 ;;
  *) echo "unsupported architecture: $(uname -m)" >&2; exit 1 ;;
esac
if [ "$os" = windows ]; then
  asset="pi-$os-$arch.zip"
else
  asset="pi-$os-$arch.tar.gz"
fi

download_dir="$(mktemp -d)"
trap 'rm -rf "$download_dir"' EXIT

echo "Downloading pi $version ($asset)"
curl -fL --retry 3 -o "$download_dir/$asset" "$base_url/$asset"
curl -fsSL --retry 3 -o "$download_dir/SHA256SUMS" "$base_url/SHA256SUMS"

expected="$(awk -v name="$asset" '$2 == name { print $1 }' "$download_dir/SHA256SUMS")"
if [ -z "$expected" ]; then
  echo "$asset is not listed in SHA256SUMS" >&2
  exit 1
fi
if command -v sha256sum >/dev/null; then
  actual="$(sha256sum "$download_dir/$asset" | awk '{ print $1 }')"
else
  actual="$(shasum -a 256 "$download_dir/$asset" | awk '{ print $1 }')"
fi
if [ "$expected" != "$actual" ]; then
  echo "checksum mismatch for $asset: expected $expected, got $actual" >&2
  exit 1
fi

# The archive holds a single `pi` directory: the executable plus the files it loads.
if [ "$os" = windows ]; then
  unzip -q "$download_dir/$asset" -d "$download_dir"
else
  tar -xzf "$download_dir/$asset" -C "$download_dir"
fi
mkdir -p "$tools_dir"
rm -rf "$install_dir"
mv "$download_dir/pi" "$install_dir"
ln -sfn "pi-$version" "$tools_dir/pi-current"
echo "pi $version is in $install_dir"
echo "Add $tools_dir/pi-current to PATH if it is not there yet."
