"""Native CLI continuation smoke test. Requires --live and uses two billable turns per CLI."""

import argparse, hashlib, json, os, re, secrets, shutil, signal, subprocess, sys, time
from contextlib import contextmanager
from pathlib import Path
from tempfile import TemporaryDirectory
from urllib.parse import urlsplit

from bridge_probe import isolated, reader, send

PI_MODEL = "workbuddy/deepseek-v4.1-flash"


def check(ok, why):
    if not ok:
        raise RuntimeError(why)


def digest(v):
    return hashlib.sha256(v.encode()).hexdigest()[:12]


@contextmanager
def client(root, args, *, loopback=False):
    env = isolated(root / "home")
    if loopback:
        # Omitted proxy variables can select the macOS system proxy even
        # for 127.0.0.1. Apply this only to local fixtures, never live runs.
        env.update(HTTP_PROXY="", HTTPS_PROXY="", ALL_PROXY="", NO_PROXY="127.0.0.1,localhost")
    p = subprocess.Popen(
        args,
        cwd=root / "empty",
        env=env,
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL,
        text=True,
    )
    try:
        inbox = reader(p)
        deadline = time.monotonic() + 100

        def receive():
            check(time.monotonic() < deadline, "event deadline")
            v = inbox.get(timeout=max(0.01, deadline - time.monotonic()))
            check(v is not None, "early process exit")
            return v

        yield p, receive
    finally:
        try:
            p.stdin.close()
            p.wait(timeout=5)
        except (BrokenPipeError, subprocess.TimeoutExpired):
            p.terminate()
            try:
                p.wait(timeout=2)
            except subprocess.TimeoutExpired:
                p.kill()
                p.wait()
        check(p.poll() is not None, "process still running")


def configure(root, engine):
    home = root / "home"
    home.mkdir()
    (root / "empty").mkdir()
    if engine == "codex":
        cfg = Path.home() / ".codex"
        model = re.search(
            r'(?m)^model\s*=\s*"([a-zA-Z0-9.\-]+)"', (cfg / "config.toml").read_text()
        ).group(1)
        check(
            json.loads((cfg / "auth.json").read_text()).get("auth_mode") == "chatgpt",
            "Codex login required",
        )
        shutil.copyfile(cfg / "auth.json", home / "auth.json")
        (home / "config.toml").write_text(
            f'model="{model}"\ncli_auth_credentials_store="file"\nweb_search="disabled"\n'
        )
        args = ["codex"]
        for f in (
            "multi_agent",
            "multi_agent_v2",
            "shell_tool",
            "shell_snapshot",
            "apps",
            "hooks",
            "plugins",
            "memories",
            "skill_mcp_dependency_install",
            "remote_plugin",
        ):
            args.extend(["--disable", f])
        return args + ["app-server"], model
    cfg = Path.home() / ".pi/agent"
    key = json.loads((cfg / "settings.json").read_text())["defaultProvider"]
    provider = json.loads((cfg / "models.json").read_text())["providers"][key]
    url = urlsplit(provider["baseUrl"])
    check(
        url.scheme == "http"
        and url.hostname in ("localhost", "127.0.0.1")
        and url.path.rstrip("/").endswith("/v1")
        and not url.username
        and not url.query
        and not url.fragment,
        "expected local gateway",
    )
    check(
        provider["api"] == "openai-completions"
        and not provider["apiKey"].startswith(("!", "$")),
        "provider not supported",
    )
    config = {
        x: provider[x] for x in ["api", "baseUrl", "apiKey", "compat"] if x in provider
    }
    model = next(m for m in provider["models"] if m["id"] == PI_MODEL)
    config["models"] = [
        {
            k: v
            for k, v in model.items()
            if k
            in (
                "id",
                "name",
                "input",
                "cost",
                "contextWindow",
                "maxTokens",
                "reasoning",
                "thinkingLevelMap",
            )
        }
    ]
    (home / "models.json").write_text(json.dumps({"providers": {key: config}}))
    (root / "sessions").mkdir()
    args = [
        "pi",
        "--mode",
        "rpc",
        "--offline",
        "--no-approve",
        "--no-context-files",
        "--no-mcp",
        "--no-extensions",
        "--no-tools",
        "--no-skills",
        "--no-prompt-templates",
        "--session-dir",
        str(root / "sessions"),
        "--provider",
        key,
        "--model",
        PI_MODEL,
        "--thinking",
        "low",
    ]
    return args, PI_MODEL


def run_codex(root, args, model, prompt, prior):
    with client(root, args) as (p, receive):

        def call(i, method, **params):
            send(p.stdin, dict(id=i, method=method, params=params))
            while True:
                ev = receive()
                if ev.get("id") == i:
                    check("result" in ev, method + " rejected")
                    return ev["result"]
                check("id" not in ev, "unexpected server request")

        call(
            1,
            "initialize",
            clientInfo=dict(name="pg_native_probe", version="1.0"),
            capabilities=dict(experimentalApi=True),
        )
        send(p.stdin, dict(method="initialized"))
        opts = dict(
            cwd=str(root / "empty"),
            model=model,
            sandbox="read-only",
            approvalPolicy="never",
            config={"mcp_servers": {}},
        )
        if prior:
            result = call(
                2, "thread/resume", threadId=prior["id"], excludeTurns=True, **opts
            )
        else:
            result = call(2, "thread/start", ephemeral=False, **opts)
        check(
            result["sandbox"]["type"] == "readOnly"
            and result["model"] == model
            and result["modelProvider"] == "openai",
            "unexpected codex config",
        )
        tid = result["thread"]["id"]
        check(tid and (not prior or prior["id"] == tid), "wrong codex thread")
        if prior:
            history = call(3, "thread/turns/list", threadId=tid, limit=5)["data"]
            check(
                [(t["id"], t["status"]) for t in history]
                == [(prior["turn"], "completed")],
                "wrong turn history",
            )
        turn = call(
            4,
            "turn/start",
            threadId=tid,
            effort="low",
            input=[dict(type="text", text=prompt)],
        )["turn"]["id"]
        check(turn and (not prior or turn != prior["turn"]), "reused turn id")
        answer = None
        streamed = 0
        while True:
            ev = receive()
            check("id" not in ev, "unexpected permission request")
            kind = ev.get("method")
            if kind not in (
                "item/agentMessage/delta",
                "item/completed",
                "turn/completed",
            ):
                continue
            v = ev["params"]
            check(v["threadId"] == tid, "foreign thread")
            if kind == "turn/completed":
                check(
                    v["turn"]["id"] == turn and v["turn"]["status"] == "completed",
                    "turn incomplete",
                )
                break
            check(v["turnId"] == turn, "foreign turn")
            if kind == "item/agentMessage/delta":
                streamed += int(bool(v.get("delta")))
            else:
                item = v["item"]
                check(
                    item["type"] in ("reasoning", "userMessage", "agentMessage"),
                    "unexpected tool call",
                )
                if item["type"] == "agentMessage":
                    answer = item["text"].strip()
        return dict(id=tid, turn=turn, answer=answer, deltas=streamed, pid=p.pid)


def run_pi(root, args, model, prompt, prior):
    if prior:
        check(
            prior["file"].is_file()
            and prior["file"].resolve().parent.is_relative_to(root / "sessions"),
            "untrusted Pi session",
        )
        args = args + ["--session", str(prior["file"])]
    with client(root, args) as (p, receive):

        def call(command, **opts):
            send(p.stdin, dict(type=command, id=command, **opts))
            while True:
                v = receive()
                if v["type"] == "response":
                    check(v["success"] and v["id"] == command, command + " rejected")
                    return v.get("data")

        call("set_auto_retry", enabled=False)
        state = call("get_state")
        check(
            state["model"]["id"] == model
            and not state["isStreaming"]
            and state["pendingMessageCount"] == 0,
            "unexpected Pi config",
        )
        sid = state["sessionId"]
        if prior:
            check(
                sid == prior["id"]
                and Path(state["sessionFile"]).resolve() == prior["file"],
                "wrong Pi session",
            )
        msgs = call("get_messages")["messages"]
        old = [m for m in msgs if m["role"] in ("user", "assistant")]
        check(
            [m["role"] for m in old] == (["user", "assistant"] if prior else []),
            "wrong Pi history",
        )
        send(p.stdin, dict(type="prompt", id="test", message=prompt))
        answer = None
        ack = False
        streamed = 0
        while True:
            v = receive()
            if v["type"] == "response":
                check(
                    v["success"]
                    and v["id"] == "test"
                    and v["data"]["disposition"] == "started",
                    "Pi prompt rejected",
                )
                ack = True
            elif v["type"] == "message_update":
                streamed += int(
                    v.get("assistantMessageEvent", {}).get("type") == "text_delta"
                )
            elif v["type"] == "agent_end":
                msg = v["messages"][-1]
                check(
                    msg["role"] == "assistant"
                    and msg["stopReason"] == "stop"
                    and msg["model"] == model,
                    "Pi abnormal stop",
                )
                answer = "".join(
                    b["text"] for b in msg["content"] if b["type"] == "text"
                ).strip()
            elif v["type"] == "agent_settled":
                check(ack and not v["aborted"], "Pi not settled")
                break
            elif v["type"] in ("tool_execution_start", "extension_ui_request"):
                raise RuntimeError("Pi unexpected tool")
        state = call("get_state")
        file = Path(state["sessionFile"]).resolve()
        check(
            state["sessionId"] == sid and file.is_relative_to(root / "sessions"),
            "Pi session changed",
        )
        msgs = [
            m
            for m in call("get_messages")["messages"]
            if m["role"] in ("user", "assistant")
        ]
        check(
            msgs[:-2] == old
            and [m["role"] for m in msgs[-2:]] == ["user", "assistant"],
            "wrong Pi turn",
        )
        return dict(id=sid, file=file, answer=answer, deltas=streamed, pid=p.pid)


def run(root, engine):
    args, model = configure(root, engine)
    send_turn = run_codex if engine == "codex" else run_pi
    marker = secrets.token_hex(8).upper()
    before = f"记住本轮随机码 {marker}，仅回复 READY，不要复述随机码，不要使用工具。"
    first = send_turn(root, args, model, before, None)
    check(first["answer"] == "READY", "missing acknowledgement")
    print(
        json.dumps(dict(engine=engine, stage="first_done", deltas=first["deltas"])),
        flush=True,
    )
    suffix = secrets.token_hex(3).upper()
    after = f"仅回复上一轮的随机码、一个短横线和后缀 {suffix}，不要空格、解释、引号或其他内容。不要使用工具。"
    check(marker not in after and marker not in str(args), "marker leaked")
    prior = {k: first[k] for k in ("id", "turn", "file") if k in first}
    resumed = send_turn(root, args, model, after, prior)
    check(resumed["pid"] != first["pid"] and resumed["id"] == first["id"], "no restart")
    check(resumed["answer"] == marker + "-" + suffix, "recall mismatch")
    print(
        json.dumps(
            dict(
                engine=engine,
                model=model,
                stage="resumed",
                sessionDigest=digest(first["id"]),
                different_process=True,
                deltas=[first["deltas"], resumed["deltas"]],
                recall="exact",
            )
        ),
        flush=True,
    )


if __name__ == "__main__":
    os.umask(0o077)
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(1))
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--live",
        action="store_true",
        required=True,
        help="Use configured credentials for two billable turns per engine",
    )
    parser.add_argument("engine", choices=("codex", "pi"))
    opts = parser.parse_args()
    try:
        with TemporaryDirectory(prefix="pg-native-test-") as tmp:
            run(Path(tmp).resolve(), opts.engine)
    except Exception as e:
        print(
            "Failed:",
            str(e) if isinstance(e, RuntimeError) else type(e).__name__,
            file=sys.stderr,
        )
        sys.exit(1)
