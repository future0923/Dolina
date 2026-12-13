"""Pi CLI on macOS with an OS boundary and a single-use, fixed-request relay.
No account access until --live. The offline path only contacts a local stub.
"""

import argparse, json, os, secrets, sys, http.client
from pathlib import Path
from tempfile import TemporaryDirectory
from threading import Lock, Thread
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import urlsplit
from pi_boundary import execute, check
from resume_probe import PI_MODEL


def route():
    cfg = Path.home() / ".pi/agent"
    name = json.loads((cfg / "settings.json").read_text())["defaultProvider"]
    provider = json.loads((cfg / "models.json").read_text())["providers"][name]
    u = urlsplit(provider["baseUrl"])
    secret = provider["apiKey"]
    check(
        u.scheme == "http"
        and u.hostname in ("127.0.0.1", "localhost")
        and u.port
        and not (u.username or u.password or u.fragment or u.query)
        and u.path.rstrip("/").endswith("/v1"),
        "require configured loopback service",
    )
    check(
        provider["api"] == "openai-completions"
        and PI_MODEL in {m["id"] for m in provider["models"]}
        and secret
        and not secret.startswith(("!", "$")),
        "unsupported profile",
    )
    return u, secret


class Ticket:
    def __init__(self, prompt):
        self.prompt = prompt
        self.token = secrets.token_hex(24)
        self.used = False
        self.lock = Lock()

    def claim(self, auth, obj):
        if not secrets.compare_digest(auth.encode(), ("Bearer " + self.token).encode()):
            return None
        if (
            not isinstance(obj, dict)
            or obj.get("model") != PI_MODEL
            or obj.get("stream") is not True
            or obj.get("tools")
        ):
            return None
        messages = obj.get("messages")
        if not isinstance(messages, list) or not all(
            isinstance(m, dict) for m in messages
        ):
            return None
        if [m.get("role") for m in messages] not in (["system", "user"], ["user"]):
            return None
        text = messages[-1].get("content")
        if (
            isinstance(text, list)
            and len(text) == 1
            and isinstance(text[0], dict)
            and text[0].get("type") == "text"
        ):
            text = text[0].get("text")
        if text != self.prompt:
            return None
        with self.lock:
            if self.used:
                return None
            self.used = True
        # Only host-owned values are used. Never forward client headers or arbitrary fields.
        return dict(
            model=PI_MODEL,
            stream=True,
            max_tokens=768,
            messages=[dict(role="user", content=self.prompt)],
        )


def negative():
    t = Ticket("fixed")
    auth = "Bearer " + t.token
    user = dict(role="user", content="fixed")
    req = dict(
        model=PI_MODEL,
        stream=True,
        messages=[dict(role="system", content="private"), user],
        metadata="private",
    )
    check(t.claim("wrong", req) is None, "bad auth")
    for mod in [
        dict(model="other"),
        dict(tools=[{}]),
        dict(stream=False),
        dict(messages=[dict(user, content="altered")]),
        dict(messages=[user, user]),
    ]:
        check(t.claim(auth, dict(req, **mod)) is None, "unsafe input")
    allowed = t.claim(auth, req)
    check(
        allowed and "private" not in str(allowed) and allowed["messages"] == [user],
        "prompt leakage",
    )
    check(t.claim(auth, req) is None, "ticket replay")


def test(root, live, monitor=None):
    ticket_code = secrets.token_hex(6)
    expected = ticket_code + "-448"
    prompt = f"核对一笔合成退款。实退7475分，上限7027分。只输出编号 {ticket_code}、短横线、超出的金额整数分。不加空格或其他文字。"
    if monitor:
        prompt = monitor.prompt
        expected = monitor.reply
    t = Ticket(prompt)
    log = dict(live=live, model=PI_MODEL, accepted=0, requests=0, forwarded=0)
    endpoint, key = route() if live else (None, None)

    class Gate(BaseHTTPRequestHandler):
        def log_message(self, *a):
            pass

        def do_POST(self):
            size = int(self.headers.get("Content-Length", "0"))
            if self.path != "/v1/chat/completions" or not 0 < size <= 120000:
                return self.send_error(403)
            log["requests"] += 1
            request = json.loads(self.rfile.read(size))
            data = t.claim(self.headers.get("Authorization", ""), request)
            if not data:
                return self.send_error(403)
            log["accepted"] += 1
            log.update(
                model_roles=[m["role"] for m in data["messages"]],
                tools=len(data.get("tools", [])),
                exact_request=data["messages"] == [dict(role="user", content=prompt)],
            )
            if live:
                conn = http.client.HTTPConnection(
                    endpoint.hostname, endpoint.port, timeout=42
                )
                try:
                    log["forwarded"] += 1
                    conn.request(
                        "POST",
                        endpoint.path.rstrip("/") + "/chat/completions",
                        json.dumps(data),
                        {
                            "Authorization": "Bearer " + key,
                            "Content-Type": "application/json",
                            "Accept": "text/event-stream",
                        },
                    )
                    res = conn.getresponse()
                    log["http"] = res.status
                    if res.status != 200:
                        return self.send_error(502)
                    if monitor:
                        self.send_response(200)
                        self.send_header("Content-Type", "text/event-stream")
                        self.end_headers()
                        remaining = 200000
                        try:
                            for line in res:
                                remaining -= len(line)
                                check(
                                    remaining >= 0 and key.encode() not in line,
                                    "unexpected stream",
                                )
                                self.wfile.write(line)
                                if line.strip() == b"data: [DONE]":
                                    log["done_sent"] = True
                                    break
                        except (BrokenPipeError, ConnectionResetError):
                            log["client_closed"] = True
                        return
                    body = res.read(200001)
                    check(
                        len(body) < 200001
                        and b"data: [DONE]" in body
                        and key.encode() not in body,
                        "unexpected stream",
                    )
                finally:
                    conn.close()
            else:
                body = b""
                parts = (
                    [expected] if not monitor else expected.splitlines(keepends=True)
                )
                for delta, reason in [
                    (dict(role="assistant", content=v), None) for v in parts
                ] + [({}, "stop")]:
                    chunk = dict(
                        id="fixture",
                        object="chat.completion.chunk",
                        created=1,
                        model=PI_MODEL,
                        choices=[dict(index=0, delta=delta, finish_reason=reason)],
                    )
                    body += ("data: " + json.dumps(chunk) + "\n\n").encode()
                body += b"data: [DONE]\n\n"
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.end_headers()
            if monitor:
                import time

                try:
                    for block in body.split(b"\n\n"):
                        if block:
                            self.wfile.write(block + b"\n\n")
                            time.sleep(0.04)
                except (BrokenPipeError, ConnectionResetError):
                    log["client_closed"] = True
            else:
                self.wfile.write(body)

    server = ThreadingHTTPServer(("127.0.0.1", 0), Gate)
    server.daemon_threads = False
    thread = Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        home = root / "home"
        home.mkdir()
        (root / "task").mkdir()
        cfg = dict(
            api="openai-completions",
            apiKey=t.token,
            baseUrl=f"http://127.0.0.1:{server.server_port}/v1",
            models=[dict(id=PI_MODEL)],
        )
        config = home / "models.json"
        config.write_text(json.dumps(dict(providers=dict(fixture=cfg))))
        check(not live or key not in config.read_text(), "credential in worker config")
        output, last, events = execute(
            root, server.server_port, model=PI_MODEL, prompt=prompt, monitor=monitor
        )
        if monitor:
            check(
                last.get("model") == PI_MODEL
                and not output
                and "tool_execution_start" not in events,
                "unexpected tool/model",
            )
            check(
                log["accepted"] == log["requests"] == 1
                and log["forwarded"] == int(live),
                "unexpected requests",
            )
            monitor.finish(last)
            return log
        check(
            last.get("stopReason") == "stop" and last.get("model") == PI_MODEL,
            "did not complete",
        )
        value = "".join(
            x["text"] for x in last["content"] if x["type"] == "text"
        ).strip()
        log.update(
            exact_answer=value == expected,
            worker_tool_events=events.count("tool_execution_start"),
            worker_config="single_use",
        )
        check(
            log["exact_answer"] and not output and not log["worker_tool_events"],
            "unexpected worker result",
        )
        check(
            log["accepted"] == log["requests"] == 1 and log["forwarded"] == int(live),
            "unexpected requests",
        )
        return log
    finally:
        server.shutdown()
        server.server_close()
        thread.join()
        if not monitor:
            print(json.dumps(log, indent=2))


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--live",
        action="store_true",
        help="One real, billable gateway request, using synthetic data only.",
    )
    args = parser.parse_args()
    check(sys.platform == "darwin", "macOS only")
    os.umask(0o077)
    negative()
    with TemporaryDirectory(prefix="pg-gate-") as tmp:
        test(Path(tmp).resolve(), args.live)
