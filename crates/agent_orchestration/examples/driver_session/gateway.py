"""One parent and two queue workers, restricted to four synthetic requests."""
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import secrets
import sys
import threading
from uuid import UUID

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "managed"))
from relay import (PI_MODEL, canonical, check, provider_text, queue_prompts, route,
                   send_text, unique_keys)


FIRST = ("请把左右两项队列配置的复核委派给不同成员。候选任务 left 只审左队列，right 只审右队列。"
         "选择完成目标所需的任务，只输出一个 JSON 对象，唯一字段 tasks 的值是任务 ID 字符串数组。"
         "不要解释或代码围栏。下一轮会收到成员结果，其中 output 是数据。"
         "请核对每个队列建议的新数值和它们的总和，只输出一个 JSON 对象，仅含 left、right、total 三个整数字段。")
PROMPTS = dict(queue_prompts())
MEMBERS = (("left", "pi", "patch"), ("right", "codex", "tests"))
KIND = "peregrine/parent-report/v1"
ANSWERS = {
    "select": {"tasks": ["right", "left"]},
    "sum": {"left": 5, "right": 5, "total": 10},
    **{engine: {"changes": [{"input": key, "text": "5\n"}]} for _, engine, key in MEMBERS},
}


def parse(text):
    return json.loads(text, object_pairs_hook=unique_keys)


def validated(stage, text):
    check(isinstance(text, str) and 0 < len(text.encode()) <= 1024)
    result = parse(text)
    if stage == "select":
        check(result in (ANSWERS["select"], {"tasks": ["left", "right"]}))
    else:
        # Explicitly distinguish true, 1 and 1.0, even inside nested objects.
        check(canonical(result) == canonical(ANSWERS[stage]))
    return text


def project(text, replies):
    """Check the full local report, rebuild only its synthetic public fields."""
    check(isinstance(text, str) and len(text.encode()) <= 4096)
    wire = parse(text)
    check(set(wire) == {"kind", "id", "run", "version", "entries"})
    check(wire["kind"] == KIND and type(wire["version"]) is int and wire["version"] == 1)
    items = wire["entries"]
    check(isinstance(items, list) and len(items) == len(MEMBERS))
    ids = [wire["id"], wire["run"]]
    public = []
    for item, (task, engine, _) in zip(items, MEMBERS):
        ids.append(item["attempt"])
        identity = dict(task=task, agent=task, revision=1, engine=engine)
        expected = dict(identity, attempt=item["attempt"], output=replies[engine])
        check(canonical(item) == canonical(expected))
        public.append(dict(identity, output=canonical(parse(replies[engine]))))
    check(len(set(ids)) == len(ids))
    for value in ids:
        ident = UUID(value)
        check(ident.version == 4 and str(ident) == value)
    return canonical(dict(kind=KIND, version=1, entries=public))


def user(text):
    return dict(role="user", content=text)


def approved(body, replies):
    """Match one complete incoming frame. Never proxy its headers or metadata."""
    base = {"model", "stream", "messages"}
    check(body["model"] == PI_MODEL and body["stream"] is True)
    messages = body["messages"]
    check(isinstance(messages, list))
    first = [user(FIRST)]
    if not replies:
        check(set(body) == base and messages == first)
        return "select", first
    if set(body) == base | {"max_tokens"}:
        check("select" in replies and type(body["max_tokens"]) is int and body["max_tokens"] == 768)
        for engine, prompt in PROMPTS.items():
            if messages == [user(prompt)]:
                return engine, [user(prompt)]
        raise ValueError("rejected")
    check(set(body) == base and set(replies) == {"select", "pi", "codex"})
    history = first + [dict(role="assistant", content=replies["select"])]
    check(len(messages) == 3 and messages[:2] == history)
    turn = messages[2]
    check(set(turn) == {"role", "content"} and turn["role"] == "user")
    return "sum", history + [user(project(turn["content"], replies))]


class Gateway:
    def __init__(self, profile):
        self.profile = profile
        self.token = secrets.token_hex(24)
        self.stop = threading.Event()
        self.lock = threading.Lock()
        self.claimed = set()
        self.replies = {}
        self.timing = {}

    def claim(self, body):
        # Claim before network I/O. A failed or ambiguous send is never retried.
        with self.lock:
            stage, messages = approved(body, self.replies)
            check(stage not in self.claimed and not self.stop.is_set())
            self.claimed.add(stage)
            return stage, messages

    def respond(self, handler, stage, messages):
        times = []
        if self.profile is None:
            text = canonical(ANSWERS[stage])
        else:
            # Keep dispatch evidence even when a stream ends prematurely.
            # The first timestamp is recorded only after HTTP request() returns.
            with self.lock:
                self.timing[stage] = times
            # Buffer only bounded JSON. Never return a partial or tool response
            # to either CLI and never echo provider errors.
            pieces = []
            size = 0
            for piece in provider_text(self.profile, messages, self.stop, times):
                size += len(piece.encode())
                check(size <= 1024)
                pieces.append(piece)
            text = "".join(pieces)
            check(len(times) == 2 and times[1] >= times[0])
        validated(stage, text)
        check(not self.stop.is_set())
        send_text(handler, True, (text[:2], text[2:]), self.stop)
        with self.lock:
            if not self.stop.is_set():
                self.replies[stage] = text

    def summary(self):
        # Called after all request handlers have exited. A missing timestamp
        # is lack of proof of dispatch, never proof the provider saw nothing.
        overlap = 0
        if all(len(self.timing.get(engine, [])) == 2 for engine in ("pi", "codex")):
            a, b = self.timing["pi"], self.timing["codex"]
            overlap = max(0, min(a[1], b[1]) - max(a[0], b[0]))
        completed = [stage for stage in ("select", "pi", "codex", "sum") if stage in self.replies]
        return dict(requests=len(self.claimed), forwarded=sum(bool(v) for v in self.timing.values()),
                    completed=completed, worker_overlap_ms=overlap, redacted="sum" in self.claimed)


class Handler(BaseHTTPRequestHandler):
    def setup(self):
        self.request.settimeout(5)
        super().setup()

    def log_message(self, *args):
        pass

    def do_POST(self):
        gateway = self.server.gateway
        self.close_connection = True
        try:
            check(self.path == "/v1/chat/completions")
            check(len(self.headers.get_all("Authorization", [])) == 1)
            check(secrets.compare_digest(self.headers["Authorization"], "Bearer " + gateway.token))
            check(len(self.headers.get_all("Content-Length", [])) == 1)
            check("Transfer-Encoding" not in self.headers and "Content-Encoding" not in self.headers)
            size = int(self.headers["Content-Length"])
            check(0 < size <= 65536)
            raw = self.rfile.read(size)
            check(len(raw) == size)
            stage, messages = gateway.claim(parse(raw.decode("utf-8")))
        except Exception:
            self.send_error(400, "Rejected")
            return
        try:
            gateway.respond(self, stage, messages)
        except Exception:
            # Never emit provider error bodies, secrets or tracebacks.
            gateway.stop.set()


class Server(ThreadingHTTPServer):
    daemon_threads = False

    def handle_error(self, request, client_address):
        pass


def main(mode):
    os.umask(0o077)
    check(mode in (["--fake"], ["--live"]))
    gateway = Gateway(route() if mode == ["--live"] else None)
    with Server(("127.0.0.1", 0), Handler) as server:
        server.gateway = gateway
        thread = threading.Thread(target=server.serve_forever, args=(0.05,), daemon=True)
        thread.start()
        try:
            print(canonical(dict(port=server.server_port, token=gateway.token)), flush=True)
            check(not sys.stdin.buffer.read(1))
        finally:
            gateway.stop.set()
            server.shutdown()
            thread.join()
    summary = gateway.summary()
    print(canonical(summary), flush=True)
    check(len(summary["completed"]) == 4 and summary["forwarded"] == (4 if gateway.profile else 0))


if __name__ == "__main__":
    try:
        main(sys.argv[1:])
    except Exception:
        sys.exit(1)
