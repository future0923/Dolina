"""One-shot Pi relay. Only an explicit capability enables a local gateway."""

import hashlib
from http.client import HTTPConnection
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
import os
from pathlib import Path
import re
import secrets
import select
import sys
import threading
import time

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "managed"))
from relay import PI_MODEL, check, pi_worker, send_text, unique_keys


def transcript(messages):
    result = []
    for item in messages:
        role = item["role"]
        if role == "system" and not result:
            continue
        check(role in ("user", "assistant") and not item.get("tool_calls"))
        text = item["content"]
        if isinstance(text, list):
            check(len(text) == 1 and text[0]["type"] == "text")
            text = text[0]["text"]
        result.append([role, text])
    return result


def gateway_pieces(gateway, history):
    # Rebuild the request from the host's approved transcript. Never forward
    # CLI headers, system instructions, tool definitions or arbitrary URLs.
    check(set(gateway) == {"token", "port"})
    secret, port = gateway["token"], gateway["port"]
    check(type(port) is int and 0 < port < 65536)
    check(isinstance(secret, str) and re.fullmatch(r"[0-9a-fA-F]{48}", secret))
    messages = []
    for role, text in history:
        check(role in ("user", "assistant") and isinstance(text, str) and text.strip())
        messages.append(dict(role=role, content=text))
    check(messages and messages[-1]["role"] == "user")
    request = dict(model=PI_MODEL, stream=True, messages=messages)
    headers = {"Authorization": "Bearer " + secret, "Content-Type": "application/json",
               "Accept": "text/event-stream"}
    connection = HTTPConnection("127.0.0.1", port, timeout=50)
    try:
        deadline = time.monotonic() + 50
        connection.request("POST", "/v1/chat/completions", json.dumps(request).encode(), headers)
        response = connection.getresponse()
        check(response.status == 200 and response.headers.get_content_type() == "text/event-stream")
        stopped = False
        budget = 1_000_000
        pending = ""
        digest = hashlib.sha256()
        while True:
            check(time.monotonic() < deadline and budget > 0)
            line = response.readline(budget + 1)
            check(line and len(line) <= budget and line.endswith(b"\n"))
            budget -= len(line)
            if not line.strip():
                continue
            check(line.startswith(b"data: "))
            value = line[6:].strip()
            if value == b"[DONE]":
                check(stopped)
                if pending:
                    yield pending
                print(json.dumps(dict(sha256=digest.hexdigest())), flush=True)
                return
            check(not stopped)
            event = json.loads(value, object_pairs_hook=unique_keys)
            check("error" not in event)
            check(event["model"] == PI_MODEL and event["object"] == "chat.completion.chunk")
            choice, = event["choices"]
            check(choice["index"] == 0)
            delta = choice["delta"]
            if choice["finish_reason"] == "stop":
                check(delta == {})
                stopped = True
                continue
            check(choice["finish_reason"] is None and set(delta) <= {"role", "content"})
            check(delta.get("role", "assistant") == "assistant")
            piece = delta["content"]
            check(isinstance(piece, str))
            digest.update(piece.encode())
            # Hold an incomplete capability prefix across chunk boundaries.
            # A reflected secret must never reach Pi or its native history.
            pending += piece
            check(secret not in pending)
            hold = max((n for n in range(1, len(secret)) if pending.endswith(secret[:n])), default=0)
            if len(pending) > hold:
                yield pending[:len(pending) - hold]
                pending = pending[len(pending) - hold:]
    finally:
        connection.close()


def main():
    os.umask(0o077)
    check(sys.platform == "darwin")
    expected = json.loads(sys.stdin.buffer.readline(512 * 1024), object_pairs_hook=unique_keys)
    check(set(expected) in ({"pi", "history", "reply", "stall"}, {"pi", "history", "gateway"}))
    token = secrets.token_hex(24)
    served = False

    class Model(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_POST(self):
            nonlocal served
            self.connection.settimeout(4)
            check(self.path == "/v1/chat/completions")
            check(len(self.headers.get_all("Authorization", [])) == 1)
            check(secrets.compare_digest(self.headers["Authorization"], "Bearer " + token))
            check(len(self.headers.get_all("Content-Length", [])) == 1)
            check("Transfer-Encoding" not in self.headers and "Content-Encoding" not in self.headers)
            size = int(self.headers["Content-Length"])
            check(0 < size <= 1_000_000)
            raw = self.rfile.read(size)
            check(len(raw) == size)
            body = json.loads(raw, object_pairs_hook=unique_keys)
            check(body["model"] == PI_MODEL and body["stream"] is True and not body.get("tools"))
            # A freshly started chat cannot pass the second parent request.
            check(transcript(body["messages"]) == expected["history"])
            cancel = threading.Event()

            def pieces():
                if "gateway" in expected:
                    yield from gateway_pieces(expected["gateway"], expected["history"])
                    return
                reply = expected["reply"]
                yield reply[:2]
                if expected["stall"]:
                    # The host closes our stdin only after observing Pi's exit.
                    # Never finish this turn or race a timer against the driver.
                    check(select.select([sys.stdin], [], [], 12)[0])
                    check(not sys.stdin.buffer.read(1))
                    cancel.set()
                else:
                    yield reply[2:]

            send_text(self, True, pieces(), cancel)
            served = True

    with HTTPServer(("127.0.0.1", 0), Model) as server:
        server.timeout = 15
        port = server.server_port
        home = Path.cwd()
        config = home / "models.json"
        provider = dict(api="openai-completions", baseUrl=f"http://127.0.0.1:{port}/v1",
                        apiKey=token, models=[dict(id=PI_MODEL)])
        config.write_text(json.dumps(dict(providers=dict(managed=provider))))
        retry = dict(enabled=False, provider=dict(maxRetries=0))
        (home / "settings.json").write_text(json.dumps(dict(retry=retry)))
        pi = Path(expected["pi"]).resolve(strict=True)
        package = (pi.parent / "package.json").resolve(strict=True)
        args = []
        # Deny reads of the host's gateway file even for a nonstandard TMPDIR.
        root = home.parent.parent if "gateway" in expected else home.parent
        for name, value in dict(ROOT=root, PI=pi, PKG=package, HOME=home, CONFIG=config).items():
            args.extend(["-D", f"{name}={value}"])
        args.extend([
            "-p", pi_worker._PROFILE.replace("PORTNUMBER", str(port)), str(pi),
            "--mode", "rpc", "--offline", "--no-approve", "--no-context-files",
            "--no-extensions", "--no-mcp", "--no-tools", "--no-skills",
            "--no-prompt-templates", "--provider", "managed", "--model", PI_MODEL,
            "--session-dir", str(home / "sessions"),
        ])
        print(json.dumps(dict(args=args)), flush=True)
        server.handle_request()
        check(served)


if __name__ == "__main__":
    main()
