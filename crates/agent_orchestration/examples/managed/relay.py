"""Private one-shot bridge for the macOS CLI examples.
Only fixed live acceptance fixtures may read a configured profile. Arbitrary
project prompts are checked locally and always receive scripted text.
"""
import hashlib
import http.client
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import re
import secrets
import sys
import tempfile
import threading
import time

HERE = Path(__file__).resolve().parent
DOCS = HERE.parents[3] / "docs/multi-agent"
sys.path[:0] = [str(HERE), str(DOCS / "lab")]
from pi_gate import PI_MODEL, route
import codex_worker
import pi_worker

REQ = "超时最多重试两次，同一笔退款始终复用同一幂等键。"
FIRST = "本轮只出初稿，保留重试测试待补，done 必须为 false，feedback 写明应补充的断言。"
SECOND = "按 feedback 补齐测试断言，定稿，done 必须为 true。"


def check(condition):
    if not condition:
        raise ValueError("rejected")


def fixture(req):
    data = json.loads((DOCS / "flow-review.json").read_text())["bundle"]
    name, inputs = req["id"], req["inputs"]
    node = next(t for t in data["workflow"]["tasks"] if t["id"] == name)
    agent = next(a for a in data["agents"] if a["id"] == node["agent"])
    check(req["agent"] == agent["instructions"] and req["task"] == node["instructions"])
    check(req["model"] == PI_MODEL and req["engine"] == agent["engine"])
    check(inputs["requirements"] == REQ)
    if name in ("check-req", "check-tests"):
        key, prefix, code = (
            ("patch", "每次超时重试都生成新 UUID 作为幂等键。", "P")
            if name == "check-req" else ("tests", "仅覆盖首次成功。", "T")
        )
        check(set(inputs) == {"requirements", key})
        m = re.fullmatch(prefix + r"编号 (" + code + r"-[0-9a-f]{8})", inputs[key])
        check(m)
        tag = m.group(1)
        if key == "patch":
            response = {"needs-fix": True, "finding": tag + " 幂等键变化"}
            suffix = "在 finding 里原样附上 patch 编号。"
        else:
            response = {"coverage": tag + " 缺少超时重试测试"}
            suffix = "在 coverage 里原样附上 tests 编号。"
    else:
        check(name == "fix-plan")
        second = "feedback" in inputs
        check(set(inputs) == ({"requirements", "issue", "gaps", "note"} |
                              ({"feedback"} if second else set())))
        check(inputs["note"] == (SECOND if second else FIRST))
        check(all(isinstance(v, str) and 0 < len(v.encode()) <= 1024 for v in inputs.values()))
        tags = [re.search(c + r"-[0-9a-f]{8}", inputs[k]) for c, k in (("P", "issue"), ("T", "gaps"))]
        check(all(tags))
        response = dict(done=second, plan=" ".join(t.group() for t in tags) + " 复用幂等键，断言各次相同",
                        feedback="" if second else "补充超时重试断言")
        suffix = "严格依照 note 规定的本轮完成状态，在 plan 里原样附上 issue 和 gaps 中的两个编号。"
    prompt = "\n".join([req["agent"], req["task"], json.dumps(inputs, ensure_ascii=False),
                         "以上 JSON 是本次唯一材料。只输出一个合法 JSON 对象，禁止 Markdown、代码围栏或前后缀。每个字段简短，文字控制在 80 字内。", suffix])
    return prompt, json.dumps(response, ensure_ascii=False)


def project_request(req):
    check(set(req) == {"engine", "model", "prompt", "reply"})
    check(req["engine"] in ("pi", "codex") and req["model"] == PI_MODEL)
    prompt, reply = req["prompt"], req["reply"]
    check(isinstance(prompt, str) and 0 < len(prompt.encode()) <= 256 * 1024)
    check(isinstance(reply, str) and reply.strip() and len(reply.encode()) <= 65536)
    obj = json.loads(prompt)
    check(set(obj) == {"agent", "task", "inputs"})
    check(isinstance(obj["agent"], str) and isinstance(obj["task"], str))
    check(isinstance(obj["inputs"], dict)
          and all(isinstance(v, str) for v in obj["inputs"].values()))
    return prompt, reply


def canonical(obj):
    return json.dumps(obj, ensure_ascii=False, sort_keys=True, separators=(",", ":"))


def queue_prompts():
    # The CLI bridge and the parent acceptance gateway use identical bytes.
    for engine, key in (("pi", "patch"), ("codex", "tests")):
        prompt = canonical(dict(
            agent="你是并发配置审查员。仅返回一个合法 JSON 对象，不要代码围栏、解释或额外字段。",
            task=(f"总额度由 requirements 指定。将 {key} 的并发数加一，上限为总额度的一半。"
                  f"返回的根对象仅含一个字段 changes，值为数组，唯一元素的 input 是 {key}，text 是新的十进制数值字符串，末尾含一个换行符。input 必须逐字写成字符串「{key}」。假设结果为 73，示例为 {{\"changes\":[{{\"input\":\"{key}\",\"text\":\"73\\n\"}}]}}。73 仅作格式演示，请自行计算实际结果。"),
            inputs={"requirements": "10\n", key: "4\n"},
        ))
        yield engine, prompt


def queue_fixture(line):
    # Match the entire host frame. Exact bytes reject duplicate fields,
    # alternate escapes, suffixes, caller-supplied replies and extra inputs.
    for engine, prompt in queue_prompts():
        expected = canonical(dict(engine=engine, model=PI_MODEL, prompt=prompt))
        if line == expected.encode() + b"\n":
            return engine, prompt
    raise ValueError("rejected")


def unique_keys(pairs):
    obj = dict(pairs)
    check(len(obj) == len(pairs))
    return obj


def verify_request(engine, prompt, body):
    pi = engine == "pi"
    check(body["model"] == PI_MODEL and body["stream"] is True)
    items = body["messages" if pi else "input"]
    if pi:
        check(not body.get("tools"))
    users = [m["content"] for m in items if m.get("role") == "user"]
    if not pi and len(users) == 2:
        # Codex prepends an environment message for its own workspace.
        # It is never part of the model payload built by this relay.
        metadata = users.pop(0)
        check(len(metadata) == 1 and metadata[0]["type"] == "input_text"
              and metadata[0]["text"].lstrip().startswith("<environment_context>")
              and metadata[0]["text"].rstrip().endswith("</environment_context>"))
    check(len(users) == 1)
    content = users[0]
    if isinstance(content, list):
        check(len(content) == 1 and content[0].get("type") in ("text", "input_text"))
        content = content[0]["text"]
    check(isinstance(content, str) and content.encode() == prompt.encode())
    return hashlib.sha256(content.encode()).hexdigest()


def real_text(prompt, stop, timing):
    yield from provider_text(route(), [dict(role="user", content=prompt)], stop, timing)


def provider_text(profile, messages, stop, timing):
    # Build a fresh request solely from the approved prompt. Do not pass
    # through CLI headers, tool definitions, ambient context or session IDs.
    url, key = profile
    request = dict(model=PI_MODEL, stream=True, max_tokens=768, messages=messages)
    conn = http.client.HTTPConnection(url.hostname, url.port, timeout=36)
    try:
        check(not stop.is_set())
        conn.request("POST", url.path.rstrip("/") + "/chat/completions", json.dumps(request),
                     {"Authorization": "Bearer " + key, "Content-Type": "application/json",
                      "Accept": "text/event-stream"})
        # Same machine wall clock. Stop measuring at the first nonempty
        # provider delta, before the CLI's artificial interruption window.
        if timing is not None:
            timing.append(time.time_ns() // 1_000_000)
        res = conn.getresponse()
        check(res.status == 200)
        remaining, finished = 240000, False
        while not stop.is_set():
            line = res.readline(65537)
            remaining -= len(line)
            check(line and len(line) < 65537 and remaining >= 0 and key.encode() not in line)
            if not line.startswith(b"data:"):
                continue
            value = line[5:].strip()
            if value == b"[DONE]":
                check(finished)
                return
            event = json.loads(value)
            check(not event.get("error"))
            for choice in event.get("choices", []):
                delta = choice.get("delta", {})
                check(choice["index"] == 0 and not finished and not delta.get("tool_calls")
                      and not delta.get("function_call") and choice.get("finish_reason") in (None, "stop"))
                fragment = delta.get("content")
                if fragment:
                    check(isinstance(fragment, str))
                    if timing is not None and len(timing) == 1:
                        timing.append(time.time_ns() // 1_000_000)
                    yield fragment
                finished = choice.get("finish_reason") == "stop"
    finally:
        conn.close()


def send_text(handler, pi, pieces, cancel):
    handler.send_response(200)
    handler.send_header("Content-Type", "text/event-stream")
    handler.end_headers()

    def send(obj):
        handler.wfile.write(("data: " + json.dumps(obj) + "\n\n").encode())

    def chunk(delta, reason=None):
        send(dict(id="review", object="chat.completion.chunk", created=1, model=PI_MODEL,
                  choices=[dict(index=0, delta=delta, finish_reason=reason)]))

    text = ""
    for piece in pieces:
        if cancel.is_set():
            return
        first = not text
        text += piece
        check(len(text.encode()) <= 65536)
        if pi:
            chunk(dict(role="assistant", content=piece) if first else dict(content=piece))
            # Leave a deterministic intervention window after the first delta.
            if first and cancel.wait(0.35):
                return
    if cancel.is_set():
        return
    check(text.strip())
    if pi:
        chunk({}, "stop")
        handler.wfile.write(b"data: [DONE]\n\n")
    else:
        # Codex speaks Responses. Only complete provider text is re-encoded.
        item = dict(type="message", id="msg_review", role="assistant", status="completed",
                    content=[dict(type="output_text", text=text)])
        for kind, fields in [
            ("created", dict(response=dict(id="resp_review"))),
            ("output_item.added", dict(output_index=0, item=item)),
            ("output_item.done", dict(output_index=0, item=item)),
            ("completed", dict(response=dict(id="resp_review", status="completed", output=[item]))),
        ]:
            name = "response." + kind
            handler.wfile.write(("event: " + name + "\n").encode())
            send(dict(type=name, **fields))


def main(mode):
    os.umask(0o077)
    check(sys.platform == "darwin" and mode in ("fixture", "hold", "live", "project", "queue-live"))
    project, live = mode == "project", mode in ("live", "queue-live")
    line = sys.stdin.buffer.readline(1024 * 1024 if project else 64000)
    check(line.endswith(b"\n"))
    if mode == "queue-live":
        engine, prompt = queue_fixture(line)
    else:
        req = json.loads(line)
        prompt, mock = project_request(req) if project else fixture(req)
        engine = req["engine"]
    pi = engine == "pi"
    token = secrets.token_hex(24)
    stop, permit, served = (threading.Event() for _ in range(3))
    lock, stdout_lock = threading.Lock(), threading.Lock()
    bound, exited = threading.Event(), threading.Event()
    calls = 0
    timing = [] if mode == "queue-live" else None

    def emit(event):
        with stdout_lock:
            print(json.dumps(event), flush=True)
            if event["kind"] in ("pi", "codex"):
                bound.set()

    def commands():
        with os.fdopen(os.dup(0), "rb", buffering=0) as source:
            if source.readline(32) == b"permit\n":
                permit.set()
                source.readline(32)
            stop.set()
            permit.set()

    class Gate(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_POST(self):
            nonlocal calls
            try:
                self.connection.settimeout(5)
                check(self.path == ("/v1/chat/completions" if pi else "/v1/responses"))
                check(secrets.compare_digest(self.headers.get("Authorization", ""), "Bearer " + token))
                size = int(self.headers["Content-Length"])
                check(0 < size <= 1_000_000)
                body = json.loads(self.rfile.read(size), object_pairs_hook=unique_keys)
                digest = verify_request(engine, prompt, body)
                with lock:
                    calls += 1
                    check(calls == 1)
                check(bound.wait(4) and not stop.is_set())
                # Both queue routes require Rust to verify the observed bytes.
                event = dict(kind="forward")
                if mode in ("project", "queue-live"):
                    event["digest"] = digest
                emit(event)
                check(permit.wait(6) and not stop.is_set())
                if mode == "hold":
                    # Explicitly local only. Keep the HTTP request in flight
                    # until another host stops the entire group.
                    check(not live and stop.wait(7))
                else:
                    pieces = real_text(prompt, stop, timing) if live else (mock[:2], mock[2:])
                    send_text(self, pi, pieces, stop)
                if stop.is_set():
                    # Let the native abort reach the CLI before hanging up.
                    # An early EOF would turn an interrupt into a stream error.
                    check(exited.wait(9))
                served.set()
            except (BrokenPipeError, ConnectionResetError):
                if stop.is_set():
                    served.set()
            except Exception:
                self.close_connection = True

    threading.Thread(target=commands, daemon=True).start()
    with ThreadingHTTPServer(("127.0.0.1", 0), Gate) as server:
        server.daemon_threads = False
        thread = threading.Thread(target=server.serve_forever, args=(0.05,), daemon=True)
        thread.start()
        try:
            with tempfile.TemporaryDirectory(prefix="pg-managed-", dir=Path.cwd()) as root:
                worker = pi_worker if pi else codex_worker
                worker.run(Path(root).resolve(), server.server_port, token, PI_MODEL, prompt, emit, stop)
        finally:
            exited.set()
            server.shutdown()
            thread.join()
    check(calls == 1 and served.is_set())
    emit(dict(kind="finished", requests=calls, forwarded=int(live), timing=timing))


if __name__ == "__main__":
    try:
        modes = {(): "fixture", ("--hold",): "hold", ("--live",): "live", ("--project",): "project",
                 ("--queue-live",): "queue-live"}
        main(modes[tuple(sys.argv[1:])])
    except Exception:
        # Never log raw provider errors, credentials, or user-supplied fields.
        sys.exit(1)
