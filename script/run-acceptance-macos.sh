#!/usr/bin/env bash
# Rebuild this checkout and open a single isolated UI target.
set -euo pipefail
cd "$(dirname "$0")/.."
dir="$PWD/target/acceptance"
app="$dir/Peregrine 验收实例.app"
mkdir -p "$dir"
cargo build --target-dir target -p peregrine
# Ask only the existing acceptance app to quit and allow its state to flush.
osascript -l JavaScript <<'JS'
ObjC.import('AppKit');
const instances = () => $.NSRunningApplication.runningApplicationsWithBundleIdentifier('com.peregrine.acceptance');
const running = instances();
for (let i = 0; i < running.count; ++i) running.objectAtIndex(i).terminate;
for (let i = 0; Number(instances().count) && i < 100; ++i) delay(0.1);
if (Number(instances().count)) throw Error('请先退出验收实例，再重新运行');
JS
script/package-macos.sh --acceptance target/debug/peregrine "$app"
open "$app"
