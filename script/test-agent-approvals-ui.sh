#!/bin/bash
# GPUI headless UI + real CLIs + local mock providers. Does not read user
# model configs or operate a native macOS window.
set -euo pipefail
cd "$(dirname "$0")/.."
qa=$(mktemp -d "${TMPDIR:-/tmp}/peregrine-ui-approval.XXXXXX")
pi_pid=
codex_pid=
cleanup() {
  [[ -z "$pi_pid" ]] || kill "$pi_pid" 2>/dev/null || true
  [[ -z "$codex_pid" ]] || kill "$codex_pid" 2>/dev/null || true
  [[ -z "$pi_pid" ]] || wait "$pi_pid" 2>/dev/null || true
  [[ -z "$codex_pid" ]] || wait "$codex_pid" 2>/dev/null || true
  python3 - "$qa" <<'PY'
from pathlib import Path
from shutil import rmtree
import sys
path = Path(sys.argv[1])
if path.is_dir() and not path.is_symlink() and path.name.startswith("peregrine-ui-approval."):
    rmtree(path)
PY
}
trap cleanup EXIT
mkdir -m 700 "$qa"/{codex,pi,data,project,pi-sessions,outside}
port=$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1])')
PORT="$port" node dev/mock-openai.mjs >"$qa/pi-server.log" 2>&1 &
pi_pid=$!
PEREGRINE_SMOKE_TARGET="$qa/outside/approval-marker.txt" node dev/mock-codex.mjs >"$qa/codex-server.log" 2>&1 &
codex_pid=$!
for ((i=0; i<50; i++)); do
  [[ -s "$qa/pi-server.log" && -s "$qa/codex-server.log" ]] && break
  sleep .1
done
cport=$(head -1 "$qa/codex-server.log")
[[ "$cport" =~ ^[0-9]+$ ]] || { cat "$qa/codex-server.log"; exit 1; }
cat >"$qa/codex/config.toml" <<CONFIG
model = "peregrine-mock"
model_provider = "PeregrineMock"
[model_providers.PeregrineMock]
name = "PeregrineMock"
base_url = "http://127.0.0.1:$cport/v1"
wire_api = "responses"
[features]
shell_tool = true
CONFIG
cat >"$qa/pi/models.json" <<CONFIG
{"providers":{"mock":{"baseUrl":"http://127.0.0.1:$port/v1","api":"openai-completions","apiKey":"fixture","models":[{"id":"mock","name":"Pi fixture mock","reasoning":false,"input":["text"],"contextWindow":64000,"maxTokens":4096}]}}}
CONFIG
printf '{"defaultProvider":"mock","defaultModel":"mock"}\n' >"$qa/pi/settings.json"
PEREGRINE_PHASE3_APPROVAL_QA="$qa/project" PEREGRINE_DATA_DIR="$qa/data" PI_CODING_AGENT_DIR="$qa/pi" \
  PI_CODING_AGENT_SESSION_DIR="$qa/pi-sessions" CODEX_HOME="$qa/codex" \
  cargo test -p peregrine --features ui-test both_approval_docks_wait_for_an_explicit_decision -- --ignored --nocapture
test "$(cat "$qa/outside/approval-marker.txt")" = "approved once"
echo "Codex wrote the approval marker exactly once."
