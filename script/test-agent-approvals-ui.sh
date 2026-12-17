#!/bin/bash
# GPUI headless UI + real CLIs + local mock providers. Does not read user
# model configs or operate a native macOS window.
set -euo pipefail
cd "$(dirname "$0")/.."
if [[ $# == 0 ]]; then
  for scenario in both_approval_docks_wait_for_an_explicit_decision \
      temporary_codex_can_review_without_native_history \
      codex_background_result_wakes_idle_parent_once \
      native_handoff_delivers_previous_turns_after_reopening; do
    bash script/test-agent-approvals-ui.sh "$scenario"
  done
  exit 0
fi
case "$1" in
  both_approval_docks_wait_for_an_explicit_decision) text_only=0 ;;
  temporary_codex_can_review_without_native_history|codex_background_result_wakes_idle_parent_once|native_handoff_delivers_previous_turns_after_reopening) text_only=1 ;;
  *) echo "Unknown fixture scenario" >&2; exit 2 ;;
esac
export DOLINA_NO_KEYCHAIN=1
qa=$(mktemp -d "${TMPDIR:-/tmp}/dolina-ui-approval.XXXXXX")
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
if path.is_dir() and not path.is_symlink() and path.name.startswith("dolina-ui-approval."):
    rmtree(path)
PY
}
trap cleanup EXIT
mkdir -m 700 "$qa"/{codex,pi,data,project,pi-sessions,outside}
port=$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1])')
PORT="$port" node dev/mock-openai.mjs >"$qa/pi-server.log" 2>&1 &
pi_pid=$!
DOLINA_SMOKE_TEXT="$text_only" DOLINA_SMOKE_TARGET="$qa/outside/approval-marker.txt" node dev/mock-codex.mjs >"$qa/codex-server.log" 2>&1 &
codex_pid=$!
for ((i=0; i<50; i++)); do
  [[ -s "$qa/pi-server.log" && -s "$qa/codex-server.log" ]] && break
  sleep .1
done
cport=$(head -1 "$qa/codex-server.log")
[[ "$cport" =~ ^[0-9]+$ ]] || { cat "$qa/codex-server.log"; exit 1; }
cat >"$qa/codex/config.toml" <<CONFIG
model = "dolina-mock"
model_provider = "DolinaMock"
[model_providers.DolinaMock]
name = "DolinaMock"
base_url = "http://127.0.0.1:$cport/v1"
wire_api = "responses"
[features]
shell_tool = true
CONFIG
cat >"$qa/pi/models.json" <<CONFIG
{"providers":{"mock":{"baseUrl":"http://127.0.0.1:$port/v1","api":"openai-completions","apiKey":"fixture","models":[{"id":"mock","name":"Pi fixture mock","reasoning":false,"input":["text"],"contextWindow":64000,"maxTokens":4096}]}}}
CONFIG
printf '{"defaultProvider":"mock","defaultModel":"mock"}\n' >"$qa/pi/settings.json"
DOLINA_STEER_QA="$qa/project" DOLINA_HANDOFF_QA="$qa/project" \
  DOLINA_PHASE3_APPROVAL_QA="$qa/project" DOLINA_DATA_DIR="$qa/data" PI_CODING_AGENT_DIR="$qa/pi" \
  PI_CODING_AGENT_SESSION_DIR="$qa/pi-sessions" CODEX_HOME="$qa/codex" \
  cargo test -p dolina --lib --features ui-test "$1" -- --ignored --nocapture | tee "$qa/result"
grep -q '1 passed; 0 failed' "$qa/result"
if [[ "$text_only" == 0 ]]; then
  test "$(cat "$qa/outside/approval-marker.txt")" = "approved once"
  echo "Codex wrote the approval marker exactly once."
else
  test ! -e "$qa/outside/approval-marker.txt"
fi
