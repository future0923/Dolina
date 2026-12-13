"""Two real CLIs, local model fixtures only. No access to repository or user sessions."""

from concurrent.futures import ThreadPoolExecutor
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from tempfile import TemporaryDirectory
from threading import Barrier, Event, Thread
from collections import Counter
import os, re, json, sqlite3, subprocess, sys, time, secrets

from bridge_probe import reader, send, stop, isolated

ENGINES = ("codex", "pi")


def require(value, msg):
    if not value:
        raise RuntimeError(msg)


def pi_run(home, url, key, cancel):
    model = {
        "baseUrl": url,
        "api": "openai-completions",
        "apiKey": "test-only",
        "models": [{"id": "loopback"}],
    }
    (home / "models.json").write_text(json.dumps({"providers": {"fixture": model}}))
    cmd = [
        "pi",
        "--mode",
        "rpc",
        "--offline",
        "--no-session",
        "--no-approve",
        "--no-context-files",
        "--no-mcp",
        "--no-extensions",
        "--no-tools",
        "--no-skills",
        "--no-prompt-templates",
        "--model",
        "fixture/loopback",
    ]
    p = subprocess.Popen(
        cmd,
        env=isolated(home),
        cwd=home,
        text=True,
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
    )
    try:
        q = reader(p)
        send(p.stdin, dict(type="prompt", id="go", message=key))
        events = []
        output = ""
        requested = False
        ack = set()
        settled = None
        reason = None
        deadline = time.monotonic() + 16
        while time.monotonic() < deadline:
            ev = q.get(timeout=12)
            require(ev, "pi exited early")
            kind = ev["type"]
            if kind == "response":
                require(ev["success"], "pi rejected command")
                ack.add(ev["id"])
                events.append("ack_" + ev["id"])
            if kind == "message_update":
                delta = ev.get("assistantMessageEvent", {})
                if (
                    delta.get("type") == "text_delta"
                    and delta.get("delta")
                    and cancel
                    and not requested
                ):
                    requested = True
                    events.append("partial")
                    send(p.stdin, dict(id="clear", type="clear_queue"))
            if "clear" in ack and "abort_sent" not in events:
                events.append("abort_sent")
                send(p.stdin, dict(id="stop", type="abort"))
            if kind == "agent_end":
                last = ev["messages"][-1]
                reason = last.get("stopReason")
                events.append("agent_end_" + str(reason))
                output = "".join(
                    x.get("text", "") for x in last["content"] if x["type"] == "text"
                )
            if kind == "agent_settled":
                settled = ev["aborted"]
                events.append("settled_" + str(settled))
            if settled is not None and (not cancel or "stop" in ack):
                break
        require(
            settled is cancel and reason == ("aborted" if cancel else "stop"),
            "unexpected pi final " + repr(events),
        )
        if cancel:
            require(requested and {"clear", "stop"} <= ack, "missing pi confirmation")
        return (None if cancel else output), events
    finally:
        stop(p)


def codex_run(home, url, key, cancel):
    (home / "config.toml").write_text(
        f'model_provider="fixture"\nmodel="gpt-5.4"\n[model_providers.fixture]\nname="Local"\nbase_url="{url}"\nwire_api="responses"\nrequest_max_retries=0\nstream_max_retries=0\n'
    )
    cmd = [
        "codex",
        "--disable",
        "multi_agent",
        "--disable",
        "multi_agent_v2",
        "--disable",
        "hooks",
        "--disable",
        "plugins",
        "--disable",
        "shell_tool",
        "app-server",
    ]
    p = subprocess.Popen(
        cmd,
        env=isolated(home),
        cwd=home,
        text=True,
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
    )
    try:
        q = reader(p)

        def receive():
            v = q.get(timeout=12)
            require(
                v and "error" not in v and v.get("method") != "error",
                "codex error " + str(v)[:240],
            )
            require(not ("id" in v and "method" in v), "unexpected request")
            return v

        def call(i, method, **params):
            send(p.stdin, dict(id=i, method=method, params=params))
            while True:
                v = receive()
                if v.get("id") == i:
                    return v["result"]

        call(
            1,
            "initialize",
            clientInfo=dict(name="recovery_probe", version="0.1"),
            capabilities=dict(experimentalApi=True),
        )
        send(p.stdin, dict(method="initialized"))
        tid = call(
            2,
            "thread/start",
            cwd=str(home),
            ephemeral=True,
            sandbox="read-only",
            approvalPolicy="never",
        )["thread"]["id"]
        turn = call(3, "turn/start", threadId=tid, input=[dict(type="text", text=key)])[
            "turn"
        ]["id"]
        events = []
        output = None
        status = None
        requested = False
        ack = False
        deadline = time.monotonic() + 16
        while time.monotonic() < deadline:
            v = receive()
            if v.get("id") == 4:
                ack = True
                events.append("interrupt_ack")
            method = v.get("method")
            params = v.get("params", {})
            if (
                method == "item/agentMessage/delta"
                and params.get("delta")
                and cancel
                and not requested
            ):
                require(
                    params["threadId"] == tid and params["turnId"] == turn,
                    "wrong delta",
                )
                requested = True
                events.extend(["partial", "interrupt_sent"])
                send(
                    p.stdin,
                    dict(
                        id=4,
                        method="turn/interrupt",
                        params=dict(threadId=tid, turnId=turn),
                    ),
                )
            if method == "item/completed" and params["item"]["type"] == "agentMessage":
                require(
                    params["threadId"] == tid and params["turnId"] == turn,
                    "wrong message",
                )
                output = params["item"]["text"]
            if method == "turn/completed":
                require(
                    params["threadId"] == tid and params["turn"]["id"] == turn,
                    "wrong turn",
                )
                status = params["turn"]["status"]
                events.append("turn_" + status)
            if status and (not cancel or ack):
                break
        require(
            status == ("interrupted" if cancel else "completed"),
            "unexpected Codex final " + repr(events),
        )
        if cancel:
            require(requested and ack, "missing interrupt")
        return (None if cancel else output), events
    finally:
        stop(p)


def accept(db, role, n, value):
    with db:
        return db.execute(
            "update task set state='ok', result=? where role=? and attempt=? and state='running'",
            (value, role, n),
        ).rowcount


def phase(root, url, target, recover):
    require(
        re.fullmatch(r"http://127\.0\.0\.1:\d+/v1", url) and target in ENGINES,
        "unexpected scope",
    )
    db = sqlite3.connect(root / "jobs.db")
    other = next(x for x in ENGINES if x != target)

    def execute(role, n):
        home = root / f"{role}-{n}"
        home.mkdir()
        fn = pi_run if role == "pi" else codex_run
        return fn(home, url, "TASK_" + role + "_" + str(n), role == target and n == 1)

    if not recover:
        db.executescript(
            """
            create table task(role text primary key, attempt integer, state text, result text);
            create table evidence(role text, attempt integer, events text,primary key(role,attempt));
            create table inbox(id text primary key, body text);
            insert into task values ('codex',1,'running',null),('pi',1,'running',null);
        """
        )
        with ThreadPoolExecutor(max_workers=2) as pool:
            pending = {role: pool.submit(execute, role, 1) for role in ENGINES}
            for role, f in pending.items():
                value, events = f.result()
                with db:
                    db.execute(
                        "insert into evidence values(?,1,?)", (role, json.dumps(events))
                    )
                    if role == target:
                        require(value is None, "partial result used")
                        db.execute(
                            "update task set state='interrupted' where role=?", (role,)
                        )
                    else:
                        require(
                            value
                            and db.execute(
                                "update task set state='ok', result=? where role=? and attempt=1 and state='running'",
                                (value, role),
                            ).rowcount
                            == 1,
                            "missing successful branch",
                        )
        # Abrupt exit after both child processes stopped and the receipts committed.
        os._exit(41)
    db.row_factory = sqlite3.Row
    rows = {r["role"]: dict(r) for r in db.execute("select * from task")}
    require(
        rows[other]["state"] == "ok" and rows[target]["state"] == "interrupted",
        "unexpected restored state",
    )
    require(
        rows[target]["result"] is None
        and db.execute("select count(*) from inbox").fetchone()[0] == 0,
        "premature delivery",
    )
    with db:
        require(
            db.execute(
                "update task set attempt=2,state='running' where state='interrupted' and role=?",
                (target,),
            ).rowcount
            == 1,
            "wrong retry",
        )
    require(not accept(db, target, 1, "STALE"), "accepted stale result")
    value, events = execute(target, 2)
    require(value and accept(db, target, 2, value), "missing retry")
    require(not accept(db, target, 2, "DUPLICATE"), "duplicate completion accepted")
    with db:
        db.execute("insert into evidence values(?,2,?)", (target, json.dumps(events)))
        for _ in range(2):
            final = {
                r["role"]: r["result"]
                for r in db.execute("select * from task where state='ok'")
            }
            if len(final) == 2:
                db.execute(
                    "insert or ignore into inbox values('summary',?)",
                    (json.dumps(final),),
                )
    db.close()


def test(root, target):
    meet = Barrier(2, timeout=8)
    release = Event()
    tokens = {r + "1": secrets.token_hex(10) for r in ENGINES}
    tokens[target + "2"] = secrets.token_hex(10)
    seen = Counter()

    class Fixture(BaseHTTPRequestHandler):
        def log_message(self, *a):
            pass

        def do_POST(self):
            engine = {"/v1/responses": "codex", "/v1/chat/completions": "pi"}[self.path]
            raw = self.rfile.read(int(self.headers["Content-Length"])).decode()
            keys = re.findall(r"TASK_(codex|pi)_([12])", raw)
            require(len(keys) == 1 and keys[0][0] == engine, "input mismatch")
            n = keys[0][1]
            k = engine + n
            seen[k] += 1
            if n == "1":
                meet.wait()
            abort = engine == target and n == "1"
            token = tokens[k]
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.end_headers()

            def emit(value):
                self.wfile.write(("data: " + json.dumps(value) + "\n\n").encode())
                self.wfile.flush()

            if engine == "pi":

                def chunk(delta, reason=None):
                    emit(
                        dict(
                            id="fixture",
                            object="chat.completion.chunk",
                            model="loopback",
                            created=int(time.time()),
                            choices=[dict(index=0, delta=delta, finish_reason=reason)],
                        )
                    )

                chunk(dict(role="assistant", content=token))
                if abort:
                    release.wait(timeout=20)
                    return
                chunk({}, "stop")
                self.wfile.write(b"data: [DONE]\n\n")
            else:
                item = dict(
                    type="message",
                    role="assistant",
                    id="msg_1",
                    status="in_progress",
                    content=[],
                )
                emit(dict(type="response.created", response=dict(id="r")))
                emit(dict(type="response.output_item.added", output_index=0, item=item))
                emit(
                    dict(
                        type="response.output_text.delta",
                        output_index=0,
                        content_index=0,
                        item_id="msg_1",
                        delta=token,
                    )
                )
                if abort:
                    release.wait(timeout=20)
                    return
                item.update(
                    status="completed", content=[dict(type="output_text", text=token)]
                )
                emit(dict(type="response.output_item.done", output_index=0, item=item))
                emit(
                    dict(
                        type="response.completed",
                        response=dict(id="r", status="completed", output=[item]),
                    )
                )

    root.mkdir()
    server = ThreadingHTTPServer(("127.0.0.1", 0), Fixture)
    Thread(target=server.serve_forever, args=(0.05,), daemon=True).start()
    try:
        args = [
            sys.executable,
            "-B",
            str(Path(__file__).resolve()),
            str(root),
            f"http://127.0.0.1:{server.server_port}/v1",
            target,
        ]
        for mode, code in [("initial", 41), ("recover", 0)]:
            result = subprocess.run(
                args + [mode], env=isolated(root), cwd=root, timeout=32
            )
            require(result.returncode == code, "unexpected exit " + mode)
            if mode == "initial":
                require(
                    seen == Counter(["codex1", "pi1"]), "unexpected first-phase calls"
                )
                db = sqlite3.connect(root / "jobs.db")
                before = dict(db.execute("select role,result from task"))
                db.close()
                require(
                    before
                    == {r: None if r == target else tokens[r + "1"] for r in ENGINES},
                    "wrong checkpoint",
                )
            release.set()
        require(seen == Counter(tokens.keys()), "unexpected model calls")
        db = sqlite3.connect(root / "jobs.db")
        inbox = db.execute("select body from inbox").fetchall()
        require(
            len(inbox) == 1
            and json.loads(inbox[0][0])
            == {r: tokens[r + ("2" if r == target else "1")] for r in ENGINES},
            "misrouted output",
        )
        ev = {
            r + str(n): json.loads(e)
            for r, n, e in db.execute("select * from evidence")
        }
        db.close()
        print(
            json.dumps(
                dict(
                    interrupted=target,
                    requests=seen,
                    events=ev,
                    summary_count=len(inbox),
                )
            )
        )
    finally:
        release.set()
        server.shutdown()
        server.server_close()


if __name__ == "__main__":
    if len(sys.argv) == 1:
        with TemporaryDirectory(prefix="pg-mixed-") as d:
            for engine in ENGINES:
                test(Path(d).resolve() / engine, engine)
    else:
        if len(sys.argv) != 5 or sys.argv[4] not in {"initial", "recover"}:
            raise SystemExit("Run without arguments to start the isolated test.")
        phase(Path(sys.argv[1]), sys.argv[2], sys.argv[3], sys.argv[4] == "recover")
