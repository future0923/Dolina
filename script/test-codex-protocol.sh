#!/bin/bash
# Native app-server with a loopback Responses fixture, not a real model.
set -euo pipefail
cd "$(dirname "$0")/.."
base=$(mktemp -d "${TMPDIR:-/tmp}/peregrine-native-qa.XXXXXX")
server_pid=
cleanup() {
  if [[ -n "$server_pid" ]]; then kill "$server_pid" 2>/dev/null || true; fi
  rm -rf -- "$base"
}
trap cleanup EXIT

for action in approve deny stop; do
  qa="$base/$action"
  mkdir -p "$qa"/{codex,project,data,outside}
  target="$qa/outside/approval-marker.txt"
  slow=0
  [[ "$action" != stop ]] || slow=1
  PEREGRINE_SMOKE_TARGET="$target" PEREGRINE_SMOKE_SLOW="$slow" node dev/mock-codex.mjs >"$qa/server.log" 2>&1 &
  server_pid=$!
  for ((i=0; i<50; i++)); do
    [[ -s "$qa/server.log" ]] && break
    sleep .1
  done
  port=$(head -n 1 "$qa/server.log")
  [[ "$port" =~ ^[0-9]+$ ]] || { cat "$qa/server.log"; exit 1; }
  cat >"$qa/codex/config.toml" <<CONFIG
model = "peregrine-mock"
model_provider = "PeregrineMock"
[model_providers.PeregrineMock]
name = "PeregrineMock"
base_url = "http://127.0.0.1:$port/v1"
wire_api = "responses"
[features]
shell_tool = true
CONFIG
  CODEX_HOME="$qa/codex" cargo run -q -p agent_codex --example codex_smoke -- "$qa/project" "$qa/data" "$action"
  if [[ "$action" == approve ]]; then
    [[ $(cat "$target") == "approved once" ]]
  else
    [[ ! -e "$target" ]]
  fi
  kill "$server_pid"
  wait "$server_pid" 2>/dev/null || true
  server_pid=
done
