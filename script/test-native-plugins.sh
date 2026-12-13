#!/usr/bin/env bash
# Local, offline verification. Requires cached dependencies and the desktop build toolchain.
set -euo pipefail
cd "$(dirname "$0")/.."
root="$PWD"
scratch="$(mktemp -d "${TMPDIR:-/tmp}/pg-native-XXXXXX")"
trap 'rm -rf "$scratch"' EXIT
export PEREGRINE_NO_KEYCHAIN=1
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$root/target}"
if [[ "$CARGO_TARGET_DIR" != /* ]]; then export CARGO_TARGET_DIR="$root/$CARGO_TARGET_DIR"; fi
unset PEREGRINE_NATIVE_TEST_SOURCE
export PEREGRINE_DATA_DIR="$scratch/profile"
mkdir -p "$scratch/empty/docs" "$PEREGRINE_DATA_DIR"
# Cargo must not even need to resolve optional dependencies in examples/.
cp -R Cargo.toml Cargo.lock crates "$scratch/empty/"
cp -R docs/schemas "$scratch/empty/docs/"
(
  cd "$scratch/empty"
  cargo build --offline --locked -p peregrine
)
cargo build --offline --locked -p peregrine
desktop=examples/rust/desktop/Cargo.toml
cargo build --offline --locked --manifest-path "$desktop"
cargo build --offline --locked --manifest-path "$desktop" --features pair
cargo tree --features pair --offline --locked --manifest-path "$desktop" --prefix none --format '{p}' --edges normal > "$scratch/graph"
# A second GPUI source creates incompatible view types. Cargo marks repeats with (*).
for name in gpui-kit peregrine_gpui peregrine_plugin_sdk; do
  [[ "$(grep "^$name " "$scratch/graph" | sed 's/ (\*)$//' | sort -u | wc -l)" -eq 1 ]] || {
    echo "Unexpected desktop dependency graph for $name" >&2
    exit 1
  }
done
# The other Rust path is a separately installable process, not a linked GPUI view.
cargo build --offline --locked --manifest-path examples/rust/project-lens/Cargo.toml
mkdir "$scratch/lens"
cp examples/rust/project-lens/plugin/peregrine-plugin.json "$scratch/lens/"
cp "$CARGO_TARGET_DIR/debug/project-lens" "$scratch/lens/"
"$CARGO_TARGET_DIR/debug/peregrine" --plugin-worker-dev validate "$scratch/lens"
cargo test --offline --locked -p peregrine -p peregrine_gpui -p peregrine_plugin_sdk -p peregrine_plugin_api
PEREGRINE_RUST_PAGE_FIXTURE="$scratch/lens" cargo test --offline --locked -p peregrine --lib \
  installed_rust_page_checks_scope_revision_and_revocation -- --ignored | tee "$scratch/lens.log"
grep -q '1 passed; 0 failed' "$scratch/lens.log"
export PEREGRINE_NATIVE_TEST_SOURCE="$root/examples/rust/desktop/src/fixture.rs"
export PEREGRINE_DATA_DIR="$scratch/pg-native-ui"
mkdir "$PEREGRINE_DATA_DIR"
cargo test --offline --locked -p peregrine --lib --features ui-test \
  linked_gpui_plugin_owns_page_and_events -- --ignored | tee "$scratch/visual.log"
grep -q '1 passed; 0 failed' "$scratch/visual.log"
# A second plugin contributes a page over a normal MCP tool without a report manifest.
export PEREGRINE_DATA_DIR="$scratch/pg-linked-service"
mkdir "$PEREGRINE_DATA_DIR"
cargo test --offline --locked -p peregrine --lib --features ui-test \
  linked_service_mount_menu_routes_and_revocation -- --ignored | tee "$scratch/linked.log"
grep -q '1 passed; 0 failed' "$scratch/linked.log"
# Review a service independently of its page. A focused acknowledgement must
# handle Space once, without the dialog toggling it back on the same key press.
export PEREGRINE_DATA_DIR="$scratch/pg-service-review"
mkdir "$PEREGRINE_DATA_DIR"
cargo test --offline --locked -p peregrine --lib --features ui-test \
  service_review_space_toggles_acknowledgment_once -- --ignored | tee "$scratch/review.log"
grep -q '1 passed; 0 failed' "$scratch/review.log"
# The portable task source uses the generic incident fixture shipped here.
export PEREGRINE_DATA_DIR="$scratch/pg-task-fixture"
mkdir "$PEREGRINE_DATA_DIR"
touch "$PEREGRINE_DATA_DIR/isolated-test"
cargo test --offline --locked -p peregrine --lib custom_task_worker_connect_propose_write_and_disconnect -- --ignored | tee "$scratch/task.log"
grep -q '1 passed; 0 failed' "$scratch/task.log"
