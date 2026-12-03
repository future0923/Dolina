#!/usr/bin/env bash
# Download the pi release for this machine into vendor/pi and verify its checksum.
# Usage: script/fetch-pi.sh [version]   (proxies come from https_proxy / http_proxy)
set -euo pipefail

version="${1:-1.7.0}"
repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
vendor_dir="$repo_root/vendor"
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
rm -rf "$vendor_dir/pi"
mkdir -p "$vendor_dir"
if [ "$os" = windows ]; then
  unzip -q "$download_dir/$asset" -d "$vendor_dir"
else
  tar -xzf "$download_dir/$asset" -C "$vendor_dir"
fi
echo "pi $version is in $vendor_dir/pi"
