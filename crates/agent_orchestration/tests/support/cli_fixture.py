"""Test transport for synthetic input only. No configured provider or account."""

import json
import os
import queue
import subprocess
import sys
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path


def check(ok, cause):
    if not ok:
        raise RuntimeError(cause)


def scripted_reply(request):
    # The expected requests are independent of the scheduler's projection.
    # Compare instructions with the two reviewed definitions on disk.
    docs = Path(__file__).resolve().parents[4] / "docs/multi-agent"
    flow = json.loads((docs / "flow-review.json").read_text())
    plain = json.loads((docs / "generated-review.json").read_text())
    name = request["task_id"]
    is_pi = request["engine"] == "pi"
    check(is_pi == (name in {"check-req", "fix-plan"}), "wrong engine")
    expected = dict(requirements="COMMON_32")
    marker = "ONLY_PATCH_37" if is_pi else "ONLY_TESTS_82"
    if name in {"check-req", "check-tests"}:
        expected["patch" if is_pi else "tests"] = marker
    plain_task = any(t["id"] == name and t["instructions"] == request["task"]
                     for t in plain["workflow"]["tasks"])
    bundle = plain if plain_task else flow["bundle"]
    tasks = bundle["workflow"]["tasks"] + ([] if plain_task else flow["optional"])
    task = next(t for t in tasks if t["id"] == name)
    agent = next(a for a in bundle["agents"] if a["id"] == task["agent"])
    check(request["agent"] == agent["instructions"] and request["task"] == task["instructions"],
          "wrong fixture instructions")
    if not plain_task:
        if name == "check-req":
            marker = json.dumps({"needs-fix": True, "finding": "ISSUE_15", "private": "HIDDEN_11"})
        elif name == "check-tests":
            marker = json.dumps(dict(coverage="GAPS_62", private="HIDDEN_22"))
        elif name == "fix-plan":
            expected.update(issue="ISSUE_15", gaps="GAPS_62")
            if "feedback" in request["inputs"]:
                expected.update(note="SECOND_48", feedback="LIMIT_72")
                marker = json.dumps(dict(done=True, plan="FINAL_39"))
            else:
                expected.update(note="FIRST_54")
                marker = json.dumps(dict(done=False, feedback="LIMIT_72", plan="DRAFT_79"))
        elif name == "follow-up":
            marker = "FOLLOW_90"
        else:
            raise RuntimeError("unexpected synthetic task")
    check(request["inputs"] == expected, "incorrect fixture input selection")
    private = {"NEVER_SENT_10", "ONLY_PATCH_37", "ONLY_TESTS_82", "HIDDEN_11", "HIDDEN_22",
               "ISSUE_15", "GAPS_62", "FIRST_54", "SECOND_48", "LIMIT_72", "DRAFT_79"}
    return marker, private.difference(expected.values())


def endpoint(request, prompt):
    # Always return a fixed message. No tool requests or outbound proxying.
    is_pi = request["engine"] == "pi"
    marker, forbidden = scripted_reply(request)

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_POST(self):
            self.server.calls += 1
            path = "/v1/chat/completions" if is_pi else "/v1/responses"
            size = int(self.headers.get("Content-Length", 0))
            if self.path != path or self.server.calls != 1 or not 0 < size < 1_000_000:
                self.send_error(400)
                return
            req = json.loads(self.rfile.read(size))
            messages = req["messages" if is_pi else "input"]
            body = json.dumps(req, ensure_ascii=False)
            # Compare the entire prepared user payload received by the model.
            users = [m.get("content") for m in messages if m.get("role") == "user"]
            content = users[-1] if users else ""
            if isinstance(content, list):
                content = "".join(part.get("text", "") for part in content)
            if (
                req["model"] != request["model"]
                or prompt not in content
                or any(item in body for item in forbidden)
                or (is_pi and req.get("tools"))
            ):
                self.send_error(400)
                return
            self.server.verified = True
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.end_headers()
            if is_pi:
                for delta, reason in [
                    (dict(role="assistant", content=marker), None),
                    ({}, "stop"),
                ]:
                    chunk = dict(
                        id="fixture", model="loopback", created=1,
                        object="chat.completion.chunk",
                        choices=[dict(index=0, delta=delta, finish_reason=reason)],
                    )
                    self.wfile.write(("data: " + json.dumps(chunk) + "\n\n").encode())
                self.wfile.write(b"data: [DONE]\n\n")
            else:
                def emit(name, **fields):
                    event = "response." + name
                    data = json.dumps(dict(type=event, **fields))
                    self.wfile.write(f"event: {event}\ndata: {data}\n\n".encode())

                item = dict(
                    type="message", id="msg_fixed", status="completed", role="assistant",
                    content=[dict(type="output_text", text=marker)],
                )
                emit("created", response=dict(id="resp_fixed"))
                emit("output_item.added", output_index=0, item=item)
                emit("output_item.done", output_index=0, item=item)
                emit("completed", response=dict(id="resp_fixed", status="completed", output=[item]))

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    server.calls, server.verified = 0, False
    return server


def configure(home, engine, url):
    if engine == "pi":
        provider = dict(
            api="openai-completions", apiKey="test-only", baseUrl=url,
            models=[dict(id="loopback")],
        )
        (home / "models.json").write_text(json.dumps({"providers": {"fixture": provider}}))
        return [
            "pi", "--mode", "rpc", "--offline", "--no-approve", "--no-context-files",
            "--no-mcp", "--no-session", "--no-extensions", "--no-tools", "--no-skills",
            "--no-prompt-templates", "--provider", "fixture", "--model", "loopback",
        ]
    (home / "config.toml").write_text(
        'model_provider="fixture"\nmodel="gpt-5.4"\nweb_search="disabled"\n'
        '[model_providers.fixture]\nname="Fixture"\n'
        f'base_url="{url}"\nwire_api="responses"\nrequest_max_retries=0\nstream_max_retries=0\n'
    )
    args = ["codex"]
    for feature in (
        "multi_agent", "multi_agent_v2", "shell_tool", "shell_snapshot", "apps",
        "hooks", "plugins", "memories", "skill_mcp_dependency_install", "remote_plugin",
    ):
        args.extend(["--disable", feature])
    return args + ["app-server"]


def exchange(proc, cwd, engine, prompt):
    inbox = queue.Queue()

    def pump():
        try:
            for line in proc.stdout:
                inbox.put(json.loads(line))
        finally:
            inbox.put(None)

    threading.Thread(target=pump, daemon=True).start()
    deadline = time.monotonic() + 30
    frames = []

    def receive():
        frame = inbox.get(timeout=max(0.01, deadline - time.monotonic()))
        check(frame is not None and time.monotonic() < deadline, "missing CLI event")
        return frame

    def send(**fields):
        proc.stdin.write(json.dumps(fields) + "\n")
        proc.stdin.flush()

    def rpc(i, method, **params):
        send(id=i, method=method, params=params)
        while True:
            event = receive()
            if "id" in event:
                check(event["id"] == i and "result" in event, "unexpected Codex request")
                return event["result"]
            if method == "turn/start":
                frames.append(event)

    if engine == "pi":
        send(type="set_auto_retry", id="no-retry", enabled=False)
        ack = receive()
        check(ack.get("id") == "no-retry" and ack["success"], "Pi setup failed")
        send(type="prompt", id="synthetic", message=prompt)
        while True:
            event = receive()
            frames.append(event)
            if event["type"] == "agent_settled":
                return dict(prompt="synthetic", frames=frames)

    rpc(1, "initialize", clientInfo=dict(name="pg_test", version="1"),
        capabilities=dict(experimentalApi=True))
    send(method="initialized")
    result = rpc(2, "thread/start", cwd=str(cwd), ephemeral=True,
                 sandbox="read-only", approvalPolicy="never", config={"mcp_servers": {}})
    check(result["sandbox"]["type"] == "readOnly" and result["modelProvider"] == "fixture",
          "unexpected Codex configuration")
    thread = result["thread"]["id"]
    turn = rpc(3, "turn/start", threadId=thread, input=[dict(type="text", text=prompt)])["turn"]["id"]
    while not frames or frames[-1].get("method") != "turn/completed":
        frames.append(receive())
    return dict(thread=thread, turn=turn, frames=frames)


def run(root, request):
    engine = request["engine"]
    check(request["model"] == {"pi": "loopback", "codex": "gpt-5.4"}[engine],
          "unexpected model")
    prompt = json.dumps({k: request[k] for k in ("agent", "task", "inputs")}, ensure_ascii=False)
    home, cwd = root / "profile", root / "empty"
    home.mkdir()
    cwd.mkdir()
    env = dict(
        HOME=str(home), PATH=os.environ["PATH"], TMPDIR=str(home), CODEX_HOME=str(home),
        PI_CODING_AGENT_DIR=str(home), PI_OFFLINE="1", XDG_CONFIG_HOME=str(home),
    )
    with endpoint(request, prompt) as server:
        args = configure(home, engine, f"http://127.0.0.1:{server.server_port}/v1")
        threading.Thread(target=server.serve_forever, args=(0.05,), daemon=True).start()
        try:
            with subprocess.Popen(
                args, cwd=cwd, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                stderr=subprocess.DEVNULL, text=True,
            ) as proc:
                try:
                    trace = exchange(proc, cwd, engine, prompt)
                finally:
                    proc.stdin.close()
                    try:
                        proc.wait(timeout=3)
                    except subprocess.TimeoutExpired:
                        proc.kill()
                        proc.wait()
        finally:
            server.shutdown()
        check(server.calls == 1 and server.verified, "fixture request not verified")
        return trace


if __name__ == "__main__":
    os.umask(0o077)
    with tempfile.TemporaryDirectory(prefix="pg-transport-") as tmp:
        print(json.dumps(run(Path(tmp).resolve(), json.load(sys.stdin))))
