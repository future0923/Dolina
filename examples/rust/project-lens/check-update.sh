#!/usr/bin/env bash
# Publisher regression. Uses real stdio providers and an isolated host library.
set -euo pipefail
cd "$(dirname "$0")/../../.."
work="$(mktemp -d "${TMPDIR:-/tmp}/peregrine-lens.XXXXXXXX")"
work="$(cd "$work" && pwd -P)"
trap 'rm -rf "$work"' EXIT
export PEREGRINE_NO_KEYCHAIN=1 PEREGRINE_DATA_DIR="$work/profile"
export PEREGRINE_RUST_PAGE_FIXTURE="$work/plugin"
export PEREGRINE_RUST_PAGE_V2="$work/build/release/examples/updated"
mkdir "$PEREGRINE_DATA_DIR" "$PEREGRINE_RUST_PAGE_FIXTURE"
touch "$PEREGRINE_DATA_DIR/isolated-test"
cargo build --locked --offline --release --bins --example updated \
    --manifest-path examples/rust/project-lens/Cargo.toml --target-dir "$work/build"
cp examples/rust/project-lens/plugin/peregrine-plugin.json "$work/build/release/project-lens" "$work/plugin/"
cargo test --locked --offline -p peregrine --lib extensions::service_ui:: -- --ignored --test-threads=1
