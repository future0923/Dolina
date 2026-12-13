"""Single-prompt Pi RPC transport for the macOS managed example.

The host must enforce one use of the relay token and the exact prompt.
Even with tools disabled Pi can attempt another request on a tool error.
"""

import json
import os
from pathlib import Path
import re
import select
import shutil
import subprocess
import sys
from tempfile import TemporaryDirectory
import threading
import time
from typing import Callable


# This macOS lab profile limits writes to the disposable HOME and /dev/null.
# The network rule grants one loopback port for the host-owned relay.
_PROFILE = """(version 1)
(allow default)
(deny file-read* (subpath "/Users") (subpath "/Volumes") (subpath "/private/tmp")
    (subpath "/private/var/folders") (subpath (param "ROOT")))
(deny file-write*)
(allow file-read* (literal (param "PI")) (literal (param "PKG")))
(allow file-read* file-write* (subpath (param "HOME")) (literal "/dev/null"))
(deny file-write* (literal (param "CONFIG")))
(deny network*)
(allow network-outbound (remote ip "localhost:PORTNUMBER"))
(deny process-exec)
(allow process-exec (literal (param "PI")))
"""


def _require(condition):
    if not condition:
        raise RuntimeError("Pi worker rejected configuration or incomplete RPC evidence")


def _send(proc, command, key, **payload):
    frame = dict(type=command, id=key, **payload)
    data = memoryview((json.dumps(frame, ensure_ascii=False) + "\n").encode())
    _require(len(data) <= 1024 * 1024)
    deadline = time.monotonic() + 3
    while data:
        remaining = deadline - time.monotonic()
        _require(remaining > 0 and select.select([], [proc.stdin], [], remaining)[1])
        count = os.write(proc.stdin.fileno(), data)
        _require(count > 0)
        data = data[count:]


def _events(proc):
    # Wake even when Pi is silent so cancellation and timeouts remain bounded.
    pending = bytearray()
    while True:
        if not select.select([proc.stdout], [], [], 0.04)[0]:
            yield {}
            continue
        chunk = os.read(proc.stdout.fileno(), 65536)
        _require(chunk)
        pending.extend(chunk)
        _require(len(pending) <= 1024 * 1024)
        while b"\n" in pending:
            line, _, pending = pending.partition(b"\n")
            event = json.loads(line)
            _require(isinstance(event, dict) and isinstance(event.get("type"), str))
            yield event


def _terminal(event, model, token):
    messages = event["messages"]
    _require(isinstance(messages, list) and messages)
    result = {"type": "agent_end", "messages": []}
    if "willRetry" in event:
        _require(isinstance(event["willRetry"], bool))
        result["willRetry"] = event["willRetry"]
    for message in messages:
        role = message["role"]
        reason = message.get("stopReason")
        _require(role in ("system", "user", "assistant", "toolResult"))
        _require(reason in (None, "stop", "toolUse", "aborted", "error", "length"))
        result["messages"].append(dict(role=role, stopReason=reason))
    last = messages[-1]
    _require(last["role"] == "assistant" and last["model"] == model)
    visible = []
    if last["stopReason"] == "stop":
        for block in last["content"]:
            kind = block["type"]
            if kind == "thinking":
                continue
            _require(kind in ("text", "toolCall"))
            if kind == "text":
                _require(isinstance(block["text"], str))
                visible.append(dict(type=kind, text=block["text"]))
            else:
                visible.append(dict(type=kind))
        _require(token not in "".join(b.get("text", "") for b in visible))
    result["messages"][-1].update(model=model, content=visible)
    return result


def _exchange(proc, token, model, prompt, emit, cancel):
    deadline = time.monotonic() + 12
    _send(proc, "set_auto_retry", "disable", enabled=False)
    events = _events(proc)
    for event in events:
        _require(not cancel.is_set() and time.monotonic() < deadline)
        if not event:
            continue
        _require(event["type"] == "response" and event["id"] == "disable"
                 and event["success"] is True)
        break

    # Fresh process, never enqueue any follow-ups. There is no queue to drain.
    emit({"kind": "pi", "prompt": "request"})
    _require(not cancel.is_set())
    _send(proc, "prompt", "request", message=prompt)
    deadline = time.monotonic() + 65
    seen = set()
    expected = {"request", "agent_end", "agent_settled"}
    progress = False
    for event in events:
        _require(time.monotonic() < deadline)
        if cancel.is_set() and "abort" not in expected:
            expected.add("abort")
            deadline = time.monotonic() + 6
            emit({"kind": "interrupt", "id": "abort"})
            _send(proc, "abort", "abort")
        if not event:
            continue

        kind = event["type"]
        frame = {"type": kind}
        if kind == "response":
            key = event["id"]
            _require(key in ("request", "abort") and key in expected and key not in seen)
            command = "prompt" if key == "request" else "abort"
            _require(event.get("command", command) == command)
            frame.update(id=key, success=event["success"] is True)
            if "command" in event:
                frame["command"] = command
            disposition = None
            if key == "request" and frame["success"]:
                disposition = event["data"]["disposition"]
                _require(disposition in ("started", "queued", "rejected"))
                frame["data"] = {"disposition": disposition}
            emit({"kind": "frame", "frame": frame})
            _require(frame["success"] and (key == "abort" or disposition == "started"))
            seen.add(key)
        elif kind == "agent_end":
            frame = _terminal(event, model, token)
            emit({"kind": "frame", "frame": frame})
            _require(not frame.get("willRetry"))
            seen.add(kind)
        elif kind == "agent_settled":
            _require(isinstance(event["aborted"], bool))
            frame["aborted"] = event["aborted"]
            emit({"kind": "frame", "frame": frame})
            seen.add(kind)
        else:
            update = event.get("assistantMessageEvent", {})
            action = update.get("type", "")
            if kind == "message_update" and action.startswith("toolcall_"):
                frame["assistantMessageEvent"] = {"type": action}
            elif kind == "message_end" and event["message"].get("stopReason") == "toolUse":
                frame["message"] = {"stopReason": "toolUse"}
            elif kind in ("auto_retry_start", "extension_ui_request") or kind.startswith("tool_execution_"):
                pass
            else:
                if (not progress and kind == "message_update"
                        and action == "text_delta" and update.get("delta")):
                    progress = True
                    emit({"kind": "progress"})
                continue
            emit({"kind": "frame", "frame": frame})
            raise RuntimeError("Unexpected Pi worker action")
        if seen == expected:
            return


def _run(root, port, token, model, prompt, emit, cancel):
    _require(sys.platform == "darwin" and type(port) is int and 0 < port < 65536)
    _require(model == "workbuddy/deepseek-v4.1-flash")
    _require(re.fullmatch(r"[a-zA-Z0-9._~-]{1,256}", token) and prompt.strip())
    _require(not cancel.is_set() and not root.is_symlink() and not any(root.iterdir()))
    root = root.resolve(strict=True)
    exe = Path(shutil.which("pi") or "").resolve(strict=True)
    _require(exe.is_file())
    package = (exe.parent / "package.json").resolve(strict=True)

    with TemporaryDirectory(dir=root, prefix="pi-") as directory:
        home = Path(directory)
        config = home / "models.json"
        provider = dict(api="openai-completions", baseUrl=f"http://127.0.0.1:{port}/v1",
                        apiKey=token, models=[dict(id=model)])
        config.write_text(json.dumps(dict(providers=dict(managed=provider))))
        config.chmod(0o400)
        retry = dict(enabled=False, provider=dict(maxRetries=0))
        (home / "settings.json").write_text(json.dumps(dict(retry=retry)))
        args = ["/usr/bin/sandbox-exec"]
        for name, value in dict(ROOT=root, PI=exe, PKG=package, HOME=home, CONFIG=config).items():
            args.extend(["-D", f"{name}={value}"])
        args.extend([
            "-p", _PROFILE.replace("PORTNUMBER", str(port)), str(exe), "--mode", "rpc",
            "--offline", "--no-approve", "--no-session", "--no-context-files",
            "--no-extensions", "--no-mcp", "--no-tools", "--no-skills",
            "--no-prompt-templates", "--provider", "managed", "--model", model,
        ])
        env = dict(HOME=directory, PATH="/usr/bin:/bin", TMPDIR=directory,
                   PI_CODING_AGENT_DIR=directory, PI_OFFLINE="1", XDG_CONFIG_HOME=directory)
        proc = subprocess.Popen(args, cwd=home, env=env, close_fds=True,
                                stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                stderr=subprocess.DEVNULL, bufsize=0)
        try:
            os.set_blocking(proc.stdin.fileno(), False)
            _exchange(proc, token, model, prompt, emit, cancel)
            proc.stdin.close()
            _require(proc.wait(timeout=4) == 0)
        finally:
            if proc.poll() is None:
                proc.kill()
                proc.wait(timeout=3)
            proc.stdin.close()
            proc.stdout.close()


def run(
    root: Path, port: int, token: str, model: str, prompt: str,
    emit: Callable[[dict], None], cancel: threading.Event,
) -> None:
    """Run in a fresh host-owned directory. Require terminal evidence and exit."""
    try:
        _run(root, port, token, model, prompt, emit, cancel)
    except Exception:
        # Never include RPC payloads, local paths or credentials in diagnostics.
        raise RuntimeError("Isolated Pi worker failed") from None
