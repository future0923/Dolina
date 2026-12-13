"""One Claude Code CLI, one local scripted Messages request, no upstream.

The CLI receives a fresh HOME, an ephemeral local API key and only the single
loopback port owned by this process. The control channel belongs to the host.
"""

import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import secrets
import select
import shutil
import subprocess
import sys
import tempfile
import threading
import time
import uuid


MODEL = "claude-sonnet-4-5"
PROFILE = """(version 1)
(allow default)
(deny file-read* (subpath "/Users") (subpath "/Volumes")
    (subpath "/private/tmp") (subpath "/private/var/folders"))
(deny file-write*)
(allow file-read* (literal (param "BIN")))
(allow file-read* file-write* (subpath (param "ROOT")) (literal "/dev/null"))
(deny network*)
(allow network-outbound (remote ip "localhost:PORTNUMBER"))
(deny process-exec)
(allow process-exec (literal (param "BIN")))
"""


def require(condition):
    if not condition:
        raise ValueError("invalid Claude fixture")


def unique(pairs):
    mapping = dict(pairs)
    require(len(mapping) == len(pairs))
    return mapping


def emit(kind, **rest):
    print(json.dumps(dict(kind=kind, **rest)), flush=True)


def fixture(line):
    require(len(line) < 16384 and line.endswith(b"\n"))
    req = json.loads(line, object_pairs_hook=unique)
    require(set(req) == {"engine", "model", "prompt", "interrupt"} and req["engine"] == "claude"
            and req["model"] == MODEL and type(req["interrupt"]) is bool)
    prompt, interrupt = req["prompt"], req["interrupt"]
    require(isinstance(prompt, str) and 0 < len(prompt.encode()) < 4096)
    obj = json.loads(prompt, object_pairs_hook=unique)
    require(set(obj) == {"agent", "task", "inputs"})
    require(all(isinstance(obj[key], str) and obj[key].strip() for key in ("agent", "task")))
    require(obj["inputs"] == {
        "requirements": "超时最多重试两次，同一笔退款始终复用同一幂等键。", "history": "Retry with a new key R73"})
    return prompt, interrupt


def verify_request(body, prompt):
    require(body["model"] == MODEL and body["stream"] is True and body["tools"] == [])
    message, = body["messages"]
    item, = message["content"]
    require(set(message) == {"role", "content"} and set(item) <= {"type", "text", "cache_control"})
    require(message["role"] == "user" and item["type"] == "text" and item["text"] == prompt)
    return hashlib.sha256(item["text"].encode()).hexdigest()


def respond(handler, interrupt, stop):
    handler.send_response(200)
    handler.send_header("Content-Type", "text/event-stream")
    handler.end_headers()

    def send(name, **fields):
        payload = json.dumps(dict(type=name, **fields))
        handler.wfile.write(f"event: {name}\ndata: {payload}\n\n".encode())

    send("message_start", message=dict(
        type="message", role="assistant", model=MODEL, id="msg_" + secrets.token_hex(12),
        content=[], stop_reason=None, stop_sequence=None, usage=dict(input_tokens=10, output_tokens=0)))
    send("content_block_start", index=0, content_block=dict(type="text", text=""))
    reply = json.dumps({"needs-fix": True, "finding": "R73 key changed"})
    send("content_block_delta", index=0, delta=dict(type="text_delta", text=reply[:8]))
    if interrupt:
        # Hold the stream open until the CLI has handled the native interrupt.
        require(stop.wait(12))
        return
    send("content_block_delta", index=0, delta=dict(type="text_delta", text=reply[8:]))
    send("content_block_stop", index=0)
    send("message_delta", delta=dict(stop_reason="end_turn", stop_sequence=None),
         usage=dict(output_tokens=2))
    send("message_stop")


def launch(root, port, token, session):
    binary = str(Path(shutil.which("claude")).resolve(strict=True))
    env = dict(HOME=root, PATH="/usr/bin:/bin", TMPDIR=root, CLAUDE_CODE_TMPDIR=root,
               CLAUDE_CONFIG_DIR=root, ANTHROPIC_BASE_URL=f"http://127.0.0.1:{port}",
               ANTHROPIC_API_KEY=token, CLAUDE_CODE_MAX_RETRIES="0", DISABLE_AUTOUPDATER="1",
               CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC="1", ENABLE_TOOL_SEARCH="false")
    args = ["/usr/bin/sandbox-exec", "-D", "BIN=" + binary, "-D", "ROOT=" + root,
            "-p", PROFILE.replace("PORTNUMBER", str(port)), binary,
            "--bare", "--no-session-persistence", "--strict-mcp-config", "--tools", "",
            "--permission-mode", "dontAsk", "--model", MODEL, "--print", "--max-turns", "1",
            "--input-format", "stream-json", "--output-format", "stream-json",
            "--verbose", "--include-partial-messages", "--session-id", session]
    return subprocess.Popen(args, env=env, cwd=root, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                            stderr=subprocess.DEVNULL, close_fds=True, bufsize=0)


def exchange(proc, session, prompt, token, ready, abort, interrupt):
    def send(obj):
        raw = (json.dumps(obj, ensure_ascii=False) + "\n").encode()
        require(len(raw) < 8192 and proc.stdin.write(raw) == len(raw))

    def control(name):
        send(dict(type="control_request", request_id=name, request=dict(subtype=name)))

    emit("claude", session=session)
    control("initialize")
    pending = bytearray()
    deadline = time.monotonic() + 20
    initialized = progressed = stopping = ack = result = False
    while not (result and (not stopping or ack)):
        require(time.monotonic() < deadline)
        if abort.is_set() and not stopping:
            stopping = True
            deadline = time.monotonic() + 6
            emit("interrupt", id="interrupt")
            control("interrupt")
        if not select.select([proc.stdout], [], [], 0.03)[0]:
            continue
        data = os.read(proc.stdout.fileno(), 65536)
        require(data)
        pending.extend(data)
        require(len(pending) < 1024 * 1024)
        while b"\n" in pending:
            line, _, pending = pending.partition(b"\n")
            require(token.encode() not in line)
            event = json.loads(line, object_pairs_hook=unique)
            kind = event["type"]
            if kind == "control_response":
                response = event["response"]
                if response["request_id"] == "initialize":
                    require(not initialized and response["subtype"] == "success")
                    initialized = True
                    send(dict(type="user", message=dict(role="user", content=prompt),
                              session_id=session, parent_tool_use_id=None))
                    continue
                require(stopping and not ack and response["request_id"] == "interrupt")
                ack = True
            else:
                require(event["session_id"] == session)
            if kind == "system":
                if event["subtype"] == "ui_invalidate" or (
                        event["subtype"] == "status" and event["status"] == "requesting"):
                    continue
                require(initialized and not ready.is_set() and event["subtype"] == "init"
                        and event["tools"] == [] and event["mcp_servers"] == []
                        and event["permissionMode"] == "dontAsk" and event["model"] == MODEL)
                emit("frame", frame=event)
                ready.set()
                continue
            require(ready.is_set())
            emit("frame", frame=event)
            if (kind == "stream_event" and not progressed
                    and event["event"]["type"] == "content_block_delta"
                    and event["event"]["delta"]["type"] == "text_delta"):
                progressed = True
                emit("progress")
            if kind == "result":
                require(not result and progressed and stopping == interrupt)
                require(event["terminal_reason"] == ("aborted_streaming" if stopping else "completed"))
                result = True
    require(not pending)
    proc.stdin.close()
    require(proc.wait(timeout=3) == int(stopping) and not proc.stdout.read(1))


def main():
    os.umask(0o077)
    require(sys.platform == "darwin" and len(sys.argv) == 1)
    line = sys.stdin.buffer.readline(16384)
    prompt, interrupt = fixture(line)
    token, session = secrets.token_hex(24), str(uuid.uuid4())
    ready, permit, abort, exited, served = (threading.Event() for _ in range(5))
    lock = threading.Lock()
    calls = 0

    def commands():
        with os.fdopen(os.dup(0), "rb", buffering=0) as stream:
            if stream.readline(32) == b"permit\n":
                permit.set()
                stream.readline(32)
            abort.set()
            permit.set()

    class Gate(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_POST(self):
            nonlocal calls
            try:
                self.connection.settimeout(4)
                require(self.path in ("/v1/messages?beta=true", "/v1/messages"))
                require(secrets.compare_digest(self.headers.get("x-api-key", ""), token))
                size = int(self.headers["Content-Length"])
                require(0 < size <= 512 * 1024)
                body = json.loads(self.rfile.read(size), object_pairs_hook=unique)
                digest = verify_request(body, prompt)
                with lock:
                    calls += 1
                    require(calls == 1)
                require(ready.wait(4) and not abort.is_set())
                emit("forward", digest=digest)
                require(permit.wait(5) and not abort.is_set())
                respond(self, interrupt, exited)
                served.set()
            except Exception:
                self.close_connection = True

    threading.Thread(target=commands, daemon=True).start()
    with ThreadingHTTPServer(("127.0.0.1", 0), Gate) as server:
        server.daemon_threads = False
        thread = threading.Thread(target=server.serve_forever, args=(0.04,), daemon=True)
        thread.start()
        try:
            with tempfile.TemporaryDirectory(dir=Path.cwd()) as root:
                with launch(str(Path(root).resolve()), server.server_port, token, session) as proc:
                    try:
                        exchange(proc, session, prompt, token, ready, abort, interrupt)
                    finally:
                        if proc.poll() is None:
                            proc.kill()
                        proc.wait()
        finally:
            exited.set()
            server.shutdown()
            thread.join()
    require(calls == 1 and served.is_set())
    emit("finished", requests=calls, forwarded=0)


if __name__ == "__main__":
    try:
        main()
    except Exception:
        # Never expose CLI diagnostics or the local bearer credential.
        sys.exit(1)
