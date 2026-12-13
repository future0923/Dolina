"""Loopback-only model fixture. Requires Python 3.9+, codex, pi. No repository imports."""

from concurrent.futures import ThreadPoolExecutor
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from queue import Queue
from tempfile import TemporaryDirectory
from threading import Barrier, Thread
import json, os, shutil, subprocess, sys, time, uuid

dump = json.dumps
roles = ("spec", "tests")


def send(f, v):
    f.write(dump(v) + "\n")
    f.flush()


def reader(p):
    inbox = Queue()

    def pump():
        for line in p.stdout:
            inbox.put(json.loads(line))
        inbox.put(None)

    Thread(target=pump, daemon=True).start()
    return inbox


def stop(p):
    p.stdin.close()
    try:
        p.wait(timeout=3)
    except subprocess.TimeoutExpired:
        p.kill()
        p.wait()


def isolated(root):
    return dict(
        PATH=os.environ["PATH"],
        HOME=str(root),
        CODEX_HOME=str(root),
        PI_CODING_AGENT_DIR=str(root),
        PI_OFFLINE="1",
        XDG_CONFIG_HOME=str(root),
        XDG_CACHE_HOME=str(root),
        TMPDIR=str(root),
    )


def worker(role, pi, url, base):
    home = Path(base, role)
    home.mkdir()
    models = {
        "providers": {
            "fixture": {
                "baseUrl": url,
                "api": "openai-completions",
                "apiKey": "fake",
                "models": [{"id": "loopback"}],
            }
        }
    }
    (home / "models.json").write_text(dump(models))
    args = [
        pi,
        "--mode",
        "rpc",
        "--offline",
        "--no-approve",
        "--no-context-files",
        "--no-mcp",
        "--no-session",
        "--no-extensions",
        "--no-tools",
        "--no-skills",
        "--no-prompt-templates",
        "--model",
        "fixture/loopback",
    ]
    p = subprocess.Popen(
        args,
        cwd=home,
        env=isolated(home),
        text=True,
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
    )
    try:
        q = reader(p)
        send(p.stdin, dict(id="request", type="prompt", message="CASE_" + role))
        events = []
        while True:
            ev = q.get(timeout=12)
            if not ev:
                raise RuntimeError("Pi closed")
            events.append(ev["type"])
            if ev["type"] == "response" and not ev.get("success"):
                raise RuntimeError(ev.get("error"))
            if ev["type"] == "agent_end":
                msg = ev["messages"][-1]
                if msg["role"] != "assistant" or msg.get("stopReason") != "stop":
                    raise RuntimeError(msg.get("errorMessage", "unexpected stop"))
                return {"text": msg["content"][0]["text"], "events": events}
    finally:
        stop(p)


def serve(pi, url, base):
    jobs = {}
    with ThreadPoolExecutor(max_workers=2) as pool:
        for line in sys.stdin:
            v = json.loads(line)
            if "id" not in v:
                continue
            m, params = v["method"], v.get("params", {})
            if m == "initialize":
                out = dict(
                    protocolVersion=params["protocolVersion"],
                    capabilities={"tools": {}},
                    serverInfo=dict(name="fixture", version="1.0"),
                )
            elif m == "tools/list":
                out = {
                    "tools": [
                        dict(
                            name=op,
                            description="Local probe",
                            inputSchema=dict(
                                type="object",
                                properties={key: dict(type="string")},
                                required=[key],
                                additionalProperties=False,
                            ),
                        )
                        for op, key in [("pg_delegate", "role"), ("pg_result", "job")]
                    ]
                }
            elif m == "tools/call":
                op, a = params["name"], params.get("arguments", {})
                body = {"state": "denied"}
                if op == "pg_delegate" and set(a) == {"role"} and a["role"] in roles:
                    # Fixture: one logical task per role.
                    key = "job_" + a["role"]
                    if key not in jobs:
                        jobs[key] = pool.submit(worker, a["role"], pi, url, base)
                    body = {"job": key}
                elif op == "pg_result" and a.get("job") in jobs:
                    f = jobs[a["job"]]
                    if not f.done():
                        body = {"state": "pending"}
                    elif f.exception():
                        body = {"state": "failed", "error": str(f.exception())}
                    else:
                        body = {"state": "ok", **f.result()}
                out = dict(
                    content=[dict(type="text", text=dump(body))],
                    isError=body.get("state") in ("denied", "failed"),
                )
            else:
                out = {}
            send(sys.stdout, dict(jsonrpc="2.0", id=v["id"], result=out))


def run(root):
    barrier = Barrier(2, timeout=8)
    markers = {r: uuid.uuid4().hex for r in roles}
    spans = {}

    turns = []

    class Endpoint(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_POST(self):
            if self.path == "/v1/responses":
                req = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
                seq = len(turns)
                turns.append(seq)
                assert seq < 25
                payload = dump(req["input"])
                if not seq:
                    offered = {
                        t.get("name"): [v["name"] for v in t.get("tools", [])]
                        for t in req["tools"]
                    }
                    print("parent tools", offered, flush=True)
                    assert set(offered["mcp__lab"]) == {"pg_delegate", "pg_result"}
                    assert (
                        all("spawn_agent" not in values for values in offered.values())
                        and "spawn_agent" not in offered
                    )
                if seq < 2:
                    name, a = "pg_delegate", dict(role=roles[seq])
                else:
                    assert all(("job_" + r) in payload for r in roles), payload[-700:]
                    name, a = "pg_result", dict(job="job_" + roles[seq % 2])
                    time.sleep(0.1)
                if all(marker in payload for marker in markers.values()):
                    it = dict(
                        type="message",
                        role="assistant",
                        status="completed",
                        id="msg_end",
                        content=[dict(type="output_text", text="BOTH_RETURNED")],
                    )
                else:
                    it = dict(
                        type="function_call",
                        call_id="call_" + str(seq),
                        namespace="mcp__lab",
                        name=name,
                        id="fc_" + str(seq),
                        status="completed",
                        arguments=dump(a),
                    )
                self.send_response(200)
                self.send_header("Content-Type", "text/event-stream")
                self.end_headers()

                def emit(kind, **fields):
                    evt = dict(type="response." + kind, **fields)
                    self.wfile.write(
                        (
                            "event: " + evt["type"] + "\ndata: " + dump(evt) + "\n\n"
                        ).encode()
                    )

                rid = "resp_" + str(seq)
                emit("created", response=dict(id=rid))
                emit("output_item.added", output_index=0, item=it)
                emit("output_item.done", output_index=0, item=it)
                emit(
                    "completed", response=dict(id=rid, status="completed", output=[it])
                )
                return
            assert self.path == "/v1/chat/completions"
            req = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            assert not req.get("tools")
            (role,) = [r for r in roles if "CASE_" + r in dump(req["messages"])]
            begin = time.monotonic()
            barrier.wait()
            time.sleep(0.15 if role == "spec" else 0.03)
            spans[role] = (begin, time.monotonic())
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.end_headers()
            for delta, reason in [
                (dict(role="assistant", content=markers[role]), None),
                ({}, "stop"),
            ]:
                event = dict(
                    id="fixture",
                    object="chat.completion.chunk",
                    model="loopback",
                    created=int(time.time()),
                    choices=[dict(index=0, delta=delta, finish_reason=reason)],
                )
                self.wfile.write(("data: " + dump(event) + "\n\n").encode())
            self.wfile.write(b"data: [DONE]\n\n")

    server = ThreadingHTTPServer(("127.0.0.1", 0), Endpoint)
    Thread(target=server.serve_forever, daemon=True).start()
    url = "http://127.0.0.1:%d/v1" % server.server_port
    home = root / "codex"
    home.mkdir()
    (home / "config.toml").write_text(
        f'model_provider="fixture"\nmodel="gpt-5.4"\n[model_providers.fixture]\nname="Local"\nbase_url="{url}"\nwire_api="responses"\nrequest_max_retries=0\nstream_max_retries=0\n'
    )
    cwd = root / "empty"
    cwd.mkdir()
    pi = shutil.which("pi")
    for exe in ("codex", pi):
        subprocess.run(
            [exe, "--version"], cwd=cwd, env=isolated(home), check=True, timeout=5
        )
    args = [str(Path(__file__).resolve()), "server", pi, url, str(root)]
    mcp = dict(
        command=sys.executable,
        args=args,
        required=True,
        startup_timeout_sec=8,
        default_tools_approval_mode="approve",
    )
    p = subprocess.Popen(
        [
            "codex",
            "--disable",
            "multi_agent",
            "--disable",
            "multi_agent_v2",
            "app-server",
        ],
        cwd=cwd,
        env=isolated(home),
        text=True,
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
    )
    try:
        q = reader(p)

        def call(method, **params):
            key = uuid.uuid4().hex
            send(p.stdin, dict(id=key, method=method, params=params))
            while True:
                v = q.get(timeout=15)
                assert v is not None, "Codex closed"
                if v.get("id") == key:
                    assert "result" in v, v
                    return v["result"]
                if "id" in v:
                    raise RuntimeError("unexpected server request " + v["method"])

        call(
            "initialize",
            clientInfo=dict(name="pg_probe", version="0.1"),
            capabilities=dict(experimentalApi=True),
        )
        send(p.stdin, dict(method="initialized"))
        thread = call(
            "thread/start",
            cwd=str(cwd),
            sandbox="read-only",
            approvalPolicy="never",
            config=dict(mcp_servers={"lab": mcp}),
        )["thread"]["id"]

        def invoke(op, **params):
            r = call(
                "mcpServer/tool/call",
                threadId=thread,
                server="lab",
                tool=op,
                arguments=params,
            )
            return json.loads(r["content"][0]["text"])

        assert invoke("pg_delegate", role="bad") == {"state": "denied"}
        call(
            "turn/start",
            threadId=thread,
            input=[dict(type="text", text="Review both.")],
        )
        while True:
            v = q.get(timeout=15)
            assert v is not None and "id" not in v, v
            if v.get("method") == "turn/completed":
                turn = v["params"]["turn"]
                assert turn["status"] == "completed" and "BOTH_RETURNED" in dump(
                    turn
                ), turn
                print(
                    "parent turn received both markers in", len(turns), "model requests"
                )
                break
        ids = {r: invoke("pg_delegate", role=r)["job"] for r in roles}
        assert invoke("pg_delegate", role="spec")["job"] == ids["spec"]
        assert len(set(ids.values())) == 2
        pending, done = set(roles), []
        deadline = time.monotonic() + 15
        while pending and time.monotonic() < deadline:
            for role in sorted(pending):
                v = invoke("pg_result", job=ids[role])
                if v["state"] == "pending":
                    continue
                assert v["state"] == "ok" and v["text"] == markers[role], v
                print(role, v["events"])
                pending.remove(role)
                done.append(role)
            time.sleep(0.04)
        assert not pending
        overlap = min(x[1] for x in spans.values()) - max(x[0] for x in spans.values())
        assert overlap > 0 and spans["tests"][1] < spans["spec"][1]
        print(
            "PASS: denial, duplicate, ids, markers, reread order",
            done,
            "fixture overlap (ms)",
            round(overlap * 1000),
        )
    finally:
        stop(p)
        server.shutdown()
        server.server_close()


if __name__ == "__main__":
    if len(sys.argv) == 1:
        with TemporaryDirectory(prefix="pg-bridge-") as tmp:
            run(Path(tmp).resolve())
    elif sys.argv[1] == "server":
        serve(*sys.argv[2:])
