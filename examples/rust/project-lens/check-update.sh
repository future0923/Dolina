#!/usr/bin/env bash
# Publisher regression. Uses real stdio providers and an isolated host library.
set -euo pipefail
cd "$(dirname "$0")/../../.."
work="$(mktemp -d "${TMPDIR:-/tmp}/dolina-lens.XXXXXXXX")"
work="$(cd "$work" && pwd -P)"
trap 'rm -rf "$work"' EXIT
export DOLINA_NO_KEYCHAIN=1 DOLINA_DATA_DIR="$work/profile"
export DOLINA_RUST_PAGE_FIXTURE="$work/plugin"
export DOLINA_RUST_PAGE_V2="$work/build/release/examples/updated"
mkdir "$DOLINA_DATA_DIR" "$DOLINA_RUST_PAGE_FIXTURE"
touch "$DOLINA_DATA_DIR/isolated-test"
cargo build --locked --offline --release --bins --example updated \
    --manifest-path examples/rust/project-lens/Cargo.toml --target-dir "$work/build"
cp examples/rust/project-lens/plugin/dolina-plugin.json "$work/build/release/project-lens" "$work/plugin/"
cargo test --locked --offline -p dolina --lib extensions::service_ui:: -- --ignored --test-threads=1
