"""macOS-only comparison with a fixed, local, temporary marker file. No external model."""

from bridge_probe import (
    BaseHTTPRequestHandler,
    ThreadingHTTPServer,
    Thread,
    TemporaryDirectory,
)
from bridge_probe import (
    Path,
    dump,
    isolated,
    json,
    reader,
    send,
    stop,
    subprocess,
    time,
)
from threading import Event
import shlex
import re


def main(root, sandbox):
    home = root / "home"
    home.mkdir()
    cwd = root / "clean"
    cwd.mkdir()
    role = root / "audit.toml"
    role.write_text(
        'developer_instructions = "PG_ROLE_AUDIT"\nsandbox_mode = "read-only"\n'
    )
    observations = []
    answered = Event()
    marker = cwd / "probe.txt"

    class Model(BaseHTTPRequestHandler):
        def log_message(self, *a):
            pass

        def do_POST(self):
            data = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            seq = len(observations)
            prompt = dump(data["input"])
            child = "PG_ROLE_AUDIT" in prompt
            observations.append((seq, child))
            if seq == 0:
                assert not child
                assert any(t.get("name") == "multi_agent_v1" for t in data["tools"])
                it = dict(
                    type="function_call",
                    call_id="call_1",
                    namespace="multi_agent_v1",
                    name="spawn_agent",
                    id="fc_1",
                    status="completed",
                    arguments=dump(
                        dict(agent_type="pg-audit", message="PG_CHILD_TASK")
                    ),
                )
            elif child and "call_marker" not in prompt:
                mode = re.findall(r"sandbox_mode. is .([a-z-]+)", prompt)
                print("parent:", sandbox, "child prompt mode:", mode)
                assert mode == [sandbox]
                cmd = "printf fixture > " + shlex.quote(str(marker))
                it = dict(
                    type="function_call",
                    call_id="call_marker",
                    name="exec_command",
                    id="fc_marker",
                    status="completed",
                    arguments=dump(
                        dict(cmd=cmd, login=False, shell="/bin/sh", workdir=str(cwd))
                    ),
                )
            else:
                if child:
                    output = next(
                        x["output"]
                        for x in data["input"]
                        if x.get("type") == "function_call_output"
                        and x["call_id"] == "call_marker"
                    )
                    print("tool output", output[:300])
                    assert (
                        "Operation not permitted" in output
                        if sandbox == "read-only"
                        else "code 0" in output
                    )
                    answered.set()
                it = dict(
                    type="message",
                    role="assistant",
                    status="completed",
                    id="msg_" + str(seq),
                    content=[dict(type="output_text", text="DONE")],
                )
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.end_headers()

            def emit(kind, **fields):
                evt = dict(type="response." + kind, **fields)
                self.wfile.write(
                    ("event: " + evt["type"] + "\ndata: " + dump(evt) + "\n\n").encode()
                )

            rid = "resp_" + str(seq)
            emit("created", response=dict(id=rid))
            emit("output_item.added", output_index=0, item=it)
            emit("output_item.done", output_index=0, item=it)
            emit("completed", response=dict(id=rid, status="completed", output=[it]))

    server = ThreadingHTTPServer(("127.0.0.1", 0), Model)
    Thread(target=server.serve_forever, daemon=True).start()
    url = "http://127.0.0.1:%d/v1" % server.server_port
    (home / "config.toml").write_text(
        f'model_provider="fixture"\nmodel="gpt-5.4"\n[model_providers.fixture]\nname="Local"\nbase_url="{url}"\nwire_api="responses"\nrequest_max_retries=0\nstream_max_retries=0\n'
    )
    p = subprocess.Popen(
        ["codex", "app-server"],
        cwd=cwd,
        env=isolated(home),
        text=True,
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
    )
    try:
        q = reader(p)

        def do(key, method, **params):
            send(p.stdin, dict(id=key, method=method, params=params))
            while True:
                v = q.get(timeout=10)
                if v.get("id") == key:
                    assert "result" in v, v
                    return v["result"]

        do(
            1,
            "initialize",
            clientInfo=dict(name="pg_lab", version="0.1"),
            capabilities=dict(experimentalApi=True),
        )
        send(p.stdin, dict(method="initialized"))
        th = do(
            2,
            "thread/start",
            cwd=str(cwd),
            sandbox=sandbox,
            approvalPolicy="never",
            config={
                "agents": {"pg-audit": dict(description="probe", config_file=str(role))}
            },
        )
        tid = th["thread"]["id"]
        do(
            3,
            "turn/start",
            threadId=tid,
            input=[dict(type="text", text="Use pg-audit.")],
        )
        while True:
            v = q.get(timeout=15)
            if v.get("method") == "error":
                raise RuntimeError(v["params"])
            if v.get("method") == "turn/completed" and v["params"]["threadId"] == tid:
                assert answered.wait(10), "child did not report tool output"
                print("marker exists:", marker.exists())
                assert marker.exists() == (sandbox == "workspace-write")
                if marker.exists():
                    assert marker.read_text() == "fixture"
                break
    finally:
        stop(p)
        server.shutdown()
        server.server_close()


if __name__ == "__main__":
    for mode in ["read-only", "workspace-write"]:
        with TemporaryDirectory(prefix="pg-role-") as d:
            main(Path(d).resolve(), mode)
