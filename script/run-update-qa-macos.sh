#!/usr/bin/env bash
# Starts an isolated QA window with two local fixture servers; never contacts a
# real update source or model. Close the previous Peregrine QA window first.
set -euo pipefail
cd "$(dirname "$0")/.."
mode=${1:-fallback}
case "$mode" in
  github|fallback|bad-payload|rollback|interactive) ;;
  *) echo "usage: $0 [github|fallback|bad-payload|rollback|interactive]"; exit 2 ;;
esac
if [[ "$(uname -s)" != Darwin ]]; then echo "macOS only"; exit 2; fi
qa="$(mktemp -d "${TMPDIR:-/tmp}/peregrine-update-qa.XXXXXX")"
qa="$(cd "$qa" && pwd -P)"
echo "$qa"
mkdir -p "$qa"/{home,data,github,server,assets,new,project,history}
if [[ "$mode" == interactive ]]; then
  mkdir -p "$qa/data/updates"
  touch "$qa/data/updates/manual-download" "$qa/slow-transfer"
fi
cargo build -p peregrine --features ui-test >&2
cargo build -p peregrine_update --bin peregrine-update-release >&2
arch="$(uname -m)"; [[ "$arch" != arm64 ]] || arch=aarch64
strip -S -o "$qa/peregrine" target/debug/peregrine
PEREGRINE_PACKAGE_VERSION=0.1.0 PEREGRINE_PACKAGE_BUILD=1 script/package-macos.sh "$qa/peregrine" "$qa/Peregrine.app" >&2
if [[ "$mode" == rollback ]]; then
  # A signed, structurally valid package whose application fails on launch.
  printf '#include <stdlib.h>\nint main(void) { return 21; }\n' >"$qa/crash.c"
  clang -o "$qa/crash" "$qa/crash.c"
  next="$qa/crash"
else
  next="$qa/peregrine"
fi
PEREGRINE_PACKAGE_VERSION=0.2.0 PEREGRINE_PACKAGE_BUILD=2 script/package-macos.sh "$next" "$qa/new/Peregrine.app" >&2
asset="peregrine-macos-$arch.zip"
ditto -c -k --keepParent "$qa/new/Peregrine.app" "$qa/assets/$asset"
cat >"$qa/notes.txt" <<'NOTES'
## 新功能
- 在原窗口弹出更新说明。
## 改进
- 在右上角显示下载、校验、解压、验签和重启进度。
## 问题修复
- 备用源可接续主源失败的更新。
NOTES
cat >"$qa/history/v0.1.2.md" <<'NOTES'
## 新功能
- 在标题栏直接查看是否有新版。
## Bug Fixes
- 修正了更新下载失败时的提示。
NOTES
cat >"$qa/history/v0.1.1.md" <<'NOTES'
## Improvements
- 更新前保存未发送的草稿和当前标签。
## 修复
- 恢复原窗口时保留已打开的对话。
NOTES
printf '%s\n' '已安装版本不应出现在更新说明中。' >"$qa/history/v0.1.0.md"
signer=target/debug/peregrine-update-release
key="$("$signer" keygen "$qa/test-key.der")"
PEREGRINE_UPDATE_SIGNING_KEY_FILE="$qa/test-key.der" "$signer" manifest 0.2.0 "$qa/notes.txt" "$qa/assets" "$qa/history" >"$qa/server/latest.json"
rm "$qa/test-key.der"
mkdir -p "$qa/server/releases/v0.2.0" "$qa/github/qa/repo/releases/"{latest/download,download/v0.2.0}
ln "$qa/assets/$asset" "$qa/server/releases/v0.2.0/$asset"
if [[ "$mode" != fallback && "$mode" != interactive ]]; then
  cp "$qa/server/latest.json" "$qa/github/qa/repo/releases/latest/download/latest.json"
  if [[ "$mode" == bad-payload ]]; then
    printf 'corrupt fixture' >"$qa/github/qa/repo/releases/download/v0.2.0/$asset"
  else
    ln "$qa/assets/$asset" "$qa/github/qa/repo/releases/download/v0.2.0/$asset"
  fi
fi
cat >"$qa/serve.py" <<'PY'
import http.server, os, sys, threading, time
from functools import partial
root = sys.argv[1]
class Handler(http.server.SimpleHTTPRequestHandler):
    def copyfile(self, source, outputfile):
        if not os.path.isfile(os.path.join(root, "slow-transfer")) or not self.path.endswith(".zip"):
            return super().copyfile(source, outputfile)
        # A local QA-only throttle makes the actual byte progress observable.
        while True:
            block = source.read(256 * 1024)
            if not block:
                return
            outputfile.write(block)
            time.sleep(0.035)
servers = [http.server.ThreadingHTTPServer(("127.0.0.1", 0),
           partial(Handler, directory=os.path.join(root, d)))
           for d in ("github", "server")]
for server in servers:
    threading.Thread(target=server.serve_forever, daemon=True).start()
with open(os.path.join(root, "ports"), "w") as out:
    print(*(server.server_port for server in servers), file=out)
threading.Event().wait()
PY
printf '%s\n' "$key" >"$qa/public-key"
cat >"$qa/launch.sh" <<'LAUNCH'
#!/usr/bin/env bash
set -euo pipefail
qa="$(cd "$(dirname "$0")" && pwd -P)"
key="$(cat "$qa/public-key")"
nohup python3 "$qa/serve.py" "$qa" >"$qa/http.log" 2>&1 </dev/null &
echo "$!" >"$qa/http.pid"
for _ in {1..80}; do [[ -s "$qa/ports" ]] && break; sleep .1; done
read -r github server <"$qa/ports"
env HOME="$qa/home" PATH=/usr/bin:/bin:/usr/sbin:/sbin   PEREGRINE_DATA_DIR="$qa/data" CODEX_HOME="$qa/home/codex" PI_CODING_AGENT_DIR="$qa/home/pi"   PEREGRINE_QA_UPDATE_RUN=1 \
  PEREGRINE_QA_UPDATE_GITHUB="http://127.0.0.1:$github/qa/repo"   PEREGRINE_QA_UPDATE_SERVER="http://127.0.0.1:$server" PEREGRINE_QA_UPDATE_KEY="$key"   nohup "$qa/Peregrine.app/Contents/MacOS/peregrine" "$qa/project" >"$qa/app.log" 2>&1 </dev/null &
echo "$!" >"$qa/app.pid"
echo "QA: app: $qa/Peregrine.app  |  log: $qa/http.log"
if [[ "${PEREGRINE_QA_STAY:-0}" == 1 ]]; then
  # A launchd session can keep the preview alive overnight without a shell.
  # Allow the short handover gap between old and new app processes.
  missed=0
  while [[ "$missed" -lt 80 ]]; do
    if ps -axo command= | grep -F "$qa/Peregrine.app/Contents/MacOS/peregrine " | grep -v grep >/dev/null; then
      missed=0
    else
      missed=$((missed + 1))
    fi
    sleep .5
  done
  kill -TERM "$(cat "$qa/http.pid")" 2>/dev/null || true
fi
LAUNCH
chmod +x "$qa/launch.sh"
if [[ "${PEREGRINE_QA_PREPARE_ONLY:-0}" == 1 ]]; then
  echo "Prepared: $qa/launch.sh"
else
  "$qa/launch.sh"
fi
