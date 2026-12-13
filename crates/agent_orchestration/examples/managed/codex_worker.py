"""macOS-only synthetic acceptance adapter, one ephemeral Codex turn.

Only the host controls the loopback responder. It must authenticate the ticket
and supply text-only Responses events. This CLI version can still advertise
message_user. Never forward its tool catalog or accept another request on a
consumed ticket. This example is not an isolation policy for arbitrary providers.
"""

import json
import os
from pathlib import Path
import select
import shutil
import subprocess
import sys
import threading
import time
from typing import Callable


_PROFILE = """(version 1)
(allow default)
(deny file-read* (subpath "/Users") (subpath "/Volumes") (subpath "/private/tmp")
                 (subpath "/private/var/folders") (subpath (param "ROOT")))
(deny file-write*)
(allow file-read-metadata)
(allow file-read* (literal (param "EXE")) (subpath (param "WORK")))
(allow file-read* file-write* (subpath (param "HOME")) (literal "/dev/null"))
(deny network*)
(allow network-outbound (remote ip "localhost:PORTNUMBER"))
(deny process-exec)
(allow process-exec (literal (param "EXE")))
"""
_DISABLED = (
    "multi_agent", "multi_agent_v2", "shell_tool", "shell_snapshot", "apps",
    "hooks", "plugins", "memories", "skill_mcp_dependency_install", "remote_plugin",
    "view_image", "image_generation", "goals", "computer_use", "browser_use",
    "defer_async_user_messaging", "api_key_model_discovery", "system_proxy_fallback",
    "unbounded_connection_retries", "enable_request_compression",
)
_MAX_FRAME = 2_000_000


def _check(condition):
    if not condition:
        raise RuntimeError("Codex worker rejected configuration or protocol")


def _launch(root, port, token, model):
    exe = Path(shutil.which("codex")).resolve(strict=True)
    home, cwd = root / "home", root / "empty"
    home.mkdir(mode=0o700)
    cwd.mkdir(mode=0o700)
    (home / "config.toml").write_text(
        f'model_provider="fixture"\nmodel="{model}"\nweb_search="disabled"\n'
        '[model_providers.fixture]\nname="Local"\nwire_api="responses"\n'
        f'base_url="http://127.0.0.1:{port}/v1"\nenv_key="PG_WORKER_TOKEN"\n'
        'request_max_retries=0\nstream_max_retries=0\n'
    )
    args = ["/usr/bin/sandbox-exec"]
    for key, value in dict(ROOT=root, EXE=exe, HOME=home, WORK=cwd).items():
        args.extend(["-D", f"{key}={value}"])
    args.extend(["-p", _PROFILE.replace("PORTNUMBER", str(port)), str(exe)])
    for flag in _DISABLED:
        args.extend(["--disable", flag])
    args.append("app-server")
    env = dict(
        PATH="/usr/bin:/bin", HOME=str(home), TMPDIR=str(home), CODEX_HOME=str(home),
        XDG_CONFIG_HOME=str(home), PG_WORKER_TOKEN=token,
        # Codex talks only to this worker's loopback relay. Do not let the
        # system proxy intercept the ticket. The sandbox still pins the port.
        HTTP_PROXY="", HTTPS_PROXY="", ALL_PROXY="", NO_PROXY="127.0.0.1,localhost",
    )
    return subprocess.Popen(
        args, cwd=cwd, env=env, close_fds=True, stdin=subprocess.PIPE,
        stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, bufsize=0,
    )


class _Rpc:
    def __init__(self, proc):
        self.reader = proc.stdout.fileno()
        self.writer = proc.stdin.fileno()
        os.set_blocking(self.writer, False)
        self.buf = bytearray()
        self.early = []
        self.deadline = time.monotonic() + 20

    def send(self, **frame):
        data = memoryview(json.dumps(frame, ensure_ascii=False).encode() + b"\n")
        _check(len(data) <= _MAX_FRAME)
        while data:
            _check(time.monotonic() < self.deadline)
            if select.select([], [self.writer], [], 0.05)[1]:
                data = data[os.write(self.writer, data):]

    def poll(self):
        _check(time.monotonic() < self.deadline)
        if b"\n" not in self.buf:
            if not select.select([self.reader], [], [], 0.05)[0]:
                return None
            block = os.read(self.reader, 65536)
            _check(block and len(self.buf) + len(block) <= _MAX_FRAME)
            self.buf.extend(block)
        line, sep, tail = self.buf.partition(b"\n")
        if not sep:
            return None
        self.buf = tail
        frame = json.loads(line)
        _check(isinstance(frame, dict) and "error" not in frame)
        if "id" in frame:
            _check("method" not in frame and isinstance(frame.get("result"), dict))
        else:
            _check(isinstance(frame.get("method"), str) and frame["method"] != "error")
        return frame

    def call(self, ident, method, **params):
        self.send(id=ident, method=method, params=params)
        while True:
            event = self.poll()
            if event is None:
                continue
            if "id" in event:
                _check(event["id"] == ident)
                return event["result"]
            if event["method"].startswith(("turn/", "item/")):
                _check(method == "turn/start" and len(self.early) < 128)
                self.early.append(event)


def _exchange(rpc, root, model, prompt, emit, cancel):
    rpc.call(1, "initialize", clientInfo=dict(name="pg_acceptance", version="1"),
             capabilities=dict(experimentalApi=True))
    rpc.send(method="initialized")
    result = rpc.call(
        2, "thread/start", cwd=str(root / "empty"), ephemeral=True,
        sandbox="read-only", approvalPolicy="never", config={"mcp_servers": {}},
    )
    thread = result["thread"]["id"]
    _check(isinstance(thread, str) and thread and result["thread"]["ephemeral"] is True
           and result["cwd"] == str(root / "empty") and result["approvalPolicy"] == "never"
           and result["sandbox"]["type"] == "readOnly"
           and result["modelProvider"] == "fixture" and result["model"] == model
           and not cancel.is_set())
    turn = rpc.call(3, "turn/start", threadId=thread, input=[dict(type="text", text=prompt)])["turn"]["id"]
    _check(isinstance(turn, str) and turn)
    emit(dict(kind="codex", thread=thread, turn=turn))
    rpc.deadline = time.monotonic() + 100
    stopping = acknowledged = completed = False
    while not completed or (stopping and not acknowledged):
        if cancel.is_set() and not stopping and not completed:
            stopping = True
            rpc.deadline = time.monotonic() + 5
            emit(dict(kind="interrupt", id=4))
            rpc.send(id=4, method="turn/interrupt", params=dict(threadId=thread, turnId=turn))
        event = rpc.early.pop(0) if rpc.early else rpc.poll()
        if event is None:
            continue
        if "id" in event:
            _check(stopping and not acknowledged and event["id"] == 4)
            acknowledged = True
        else:
            method = event["method"]
            params = event.get("params", {})
            if not method.startswith(("turn/", "item/")):
                continue
            _check(params["threadId"] == thread and not completed)
            if method in ("turn/started", "turn/completed"):
                _check(params["turn"]["id"] == turn)
                if method == "turn/completed":
                    _check(params["turn"]["status"] in ("completed", "interrupted", "failed"))
                    completed = True
            else:
                _check(params["turnId"] == turn)
                if method in ("item/started", "item/completed"):
                    _check(params["item"]["type"] in ("userMessage", "agentMessage", "reasoning"))
                else:
                    _check(method == "item/agentMessage/delta" or method.startswith("item/reasoning/"))
        emit(dict(kind="frame", frame=event))


def run(
    root: Path, port: int, token: str, model: str, prompt: str,
    emit: Callable[[dict], None], cancel: threading.Event,
) -> None:
    """Run in an empty host-owned staging directory. The host cleans it up."""
    try:
        _check(sys.platform == "darwin" and type(port) is int and 0 < port <= 65535)
        _check(model in ("gpt-5.4", "workbuddy/deepseek-v4.1-flash"))
        _check(token and prompt and not cancel.is_set() and not root.is_symlink())
        root = root.resolve(strict=True)
        _check(not any(root.iterdir()))
        proc = _launch(root, port, token, model)
        try:
            _exchange(_Rpc(proc), root, model, prompt, emit, cancel)
            proc.stdin.close()
            _check(proc.wait(timeout=4) == 0)
        finally:
            if proc.poll() is None:
                proc.kill()
                proc.wait(timeout=3)
            proc.stdin.close()
            proc.stdout.close()
    except Exception:
        # Avoid echoing RPC errors, raw frames, configuration, or credentials.
        raise RuntimeError("Isolated Codex worker failed") from None
