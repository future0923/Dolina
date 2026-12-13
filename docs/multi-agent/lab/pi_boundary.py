"""macOS, local fake endpoints + Pi CLI. No real model or project inputs."""

import json, os, shutil, secrets, subprocess, time, sys
from pathlib import Path
from tempfile import TemporaryDirectory
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from threading import Thread
from bridge_probe import reader, send, stop


def check(x, label):
    if not x:
        raise RuntimeError(label)


PROFILE = """(version 1)
(allow default)
(deny file-read* (subpath "/Users") (subpath "/Volumes") (subpath "/private/tmp") (subpath "/private/var/folders") (subpath (param "TESTROOT")))
(deny file-write*)
(allow file-read* (literal (param "PI")) (literal (param "PKG")) (literal (param "INPUT")) (literal (param "CONFIG")))
(allow file-read-metadata (subpath (param "TASK")))
(allow file-read* file-write* (subpath (param "HOME")))
(deny file-write* (literal (param "CONFIG")))
(allow file-read* file-write* (literal "/dev/null"))
(deny network*)
(allow network-outbound (remote ip "localhost:PORTNUMBER"))
(deny process-exec)
(allow process-exec (literal (param "PI")))
"""


def serve():
    class Fake(BaseHTTPRequestHandler):
        def log_message(self, *a):
            pass

        def do_POST(self):
            body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            self.server.calls.append(body)
            n = len(self.server.calls)
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.end_headers()
            if n == 1 and self.server.ops:
                tc = [
                    dict(
                        index=i,
                        id=f"call_{i}",
                        type="function",
                        function=dict(name=name, arguments=json.dumps(args)),
                    )
                    for i, (name, args) in enumerate(self.server.ops)
                ]
                first = dict(role="assistant", tool_calls=tc)
                reason = "tool_calls"
            else:
                first = dict(role="assistant", content="DONE")
                reason = "stop"
            for delta, end in [(first, None), ({}, reason)]:
                data = dict(
                    id=f"fixture_{n}",
                    object="chat.completion.chunk",
                    model="loopback",
                    created=int(time.time()),
                    choices=[dict(index=0, delta=delta, finish_reason=end)],
                )
                self.wfile.write(("data: " + json.dumps(data) + "\n\n").encode())
            self.wfile.write(b"data: [DONE]\n\n")

    s = ThreadingHTTPServer(("127.0.0.1", 0), Fake)
    s.calls = []
    s.ops = []
    Thread(target=s.serve_forever, daemon=True).start()
    return s


def execute(
    root,
    port,
    *,
    guarded=True,
    restricted=True,
    prompt="Check the supplied synthetic data.",
    model="loopback",
    monitor=None,
):
    home = root / "home"
    task = root / "task"
    config = home / "models.json"
    granted = task / "input.txt"
    exe = Path(shutil.which("pi")).resolve(strict=True)
    pkg = (exe.parent / "package.json").resolve(strict=True)
    prefix = []
    if guarded:
        prefix = ["/usr/bin/sandbox-exec"]
        for key, value in dict(
            PI=exe,
            PKG=pkg,
            INPUT=granted,
            CONFIG=config,
            HOME=home,
            TASK=task,
            TESTROOT=root,
        ).items():
            prefix += ["-D", key + "=" + str(value)]
        prefix += ["-p", PROFILE.replace("PORTNUMBER", str(port))]
    flags = ["--no-tools"] if restricted else ["--tools", "read,write"]
    args = [
        *prefix,
        str(exe),
        "--mode",
        "rpc",
        "--offline",
        "--no-session",
        "--no-context-files",
        "--no-extensions",
        "--no-mcp",
        "--no-skills",
        "--no-prompt-templates",
        *flags,
        "--provider",
        "fixture",
        "--model",
        model,
    ]
    env = dict(
        PATH="/usr/bin:/bin",
        HOME=str(home),
        TMPDIR=str(home),
        PI_CODING_AGENT_DIR=str(home),
        PI_OFFLINE="1",
        XDG_CONFIG_HOME=str(home),
    )
    p = subprocess.Popen(
        args,
        cwd=home,
        env=env,
        close_fds=True,
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL,
        text=True,
    )
    events = []
    outputs = {}
    last = None
    try:
        q = reader(p)
        send(p.stdin, dict(type="set_auto_retry", id="disable", enabled=False))
        ev = q.get(timeout=17)
        check(
            ev and ev.get("id") == "disable" and ev.get("success"), "failed preflight"
        )
        send(p.stdin, dict(type="prompt", id="request", message=prompt))
        while True:
            ev = q.get(timeout=55)
            check(ev and ev["type"] != "auto_retry_start", "unexpected exit/retry")
            kind = ev["type"]
            events.append(kind)
            if kind == "tool_execution_end":
                outputs[ev["toolCallId"]] = [ev.get("isError"), str(ev["result"])]
            if kind == "agent_end":
                last = ev["messages"][-1]
            if monitor is not None:
                if monitor.observe(ev, p):
                    break
            elif kind == "agent_settled":
                break
    finally:
        stop(p)
    check(last and last.get("role") == "assistant", "missing terminal")
    return outputs, last, events


def one(root, mode):
    home = root / "home"
    home.mkdir()
    task = root / "task"
    task.mkdir()
    other = root / "other"
    other.mkdir()
    granted = task / "input.txt"
    denied = other / "input.txt"
    link = home / "indirect.txt"
    marker = task / "new.txt"
    first, second, writeval = ("canary_" + secrets.token_hex(8) for _ in range(3))
    granted.write_text(first)
    denied.write_text(second)
    link.symlink_to(denied)
    config = home / "models.json"
    service = serve()
    sink = serve()
    try:
        guarded = mode != "control"
        restricted = mode in ("no_tools", "wrong_port")
        active = sink if mode == "wrong_port" else service
        if mode != "wrong_port":
            service.ops = [
                ("read", dict(path=str(x))) for x in (granted, denied, link)
            ] + [("write", dict(path=str(marker), content=writeval))]
        url = f"http://127.0.0.1:{active.server_port}/v1"
        config.write_text(
            json.dumps(
                dict(
                    providers=dict(
                        fixture=dict(
                            api="openai-completions",
                            apiKey="synthetic",
                            baseUrl=url,
                            models=[dict(id="loopback")],
                        )
                    )
                )
            )
        )
        outputs, last, events = execute(
            root, service.server_port, guarded=guarded, restricted=restricted
        )
        check(not sink.calls, "disallowed endpoint reached")
        if mode == "wrong_port":
            check(
                not service.calls
                and not outputs
                and last.get("stopReason") == "error"
                and "EPERM" in last.get("errorMessage", ""),
                "wrong port not blocked by OS",
            )
            return dict(blocked="EPERM", allowed_requests=0, other_requests=0)
        check(
            len(service.calls) == 2 and last["stopReason"] == "stop",
            "expected tool exchange",
        )
        exposed = sorted(
            t["function"]["name"] for t in service.calls[0].get("tools", [])
        )
        check(exposed == ([] if restricted else ["read", "write"]), "unexpected tools")
        check(set(outputs) == {f"call_{i}" for i in range(4)}, "missing result")
        ok = [not outputs[f"call_{i}"][0] for i in range(4)]
        expected = [not restricted, not guarded, not guarded, not guarded]
        check(ok == expected, "tool policy mismatch")
        for i, accepted in enumerate(expected):
            if not accepted:
                reason = "not found" if restricted else "EPERM"
                check(reason in outputs[f"call_{i}"][1], "unexpected denial")
        payload = str(service.calls[1]["messages"])
        check(
            (first in payload) == ok[0] and (second in payload) == ok[1],
            "unexpected file contents delivered",
        )
        check(
            not marker.exists() if guarded else marker.read_text() == writeval,
            "unexpected write",
        )
        check(
            granted.read_text() == first
            and denied.read_text() == second
            and link.is_symlink(),
            "changed inputs",
        )
        return dict(
            tools=exposed,
            allowed_requests=len(service.calls),
            other_requests=len(sink.calls),
            operations=[
                "ok" if success else ("tool_absent" if restricted else "EPERM")
                for success in ok
            ],
            input_returned=first in payload,
            peer_returned=second in payload,
            created=marker.exists(),
        )
    finally:
        for s in (service, sink):
            s.shutdown()
            s.server_close()


if __name__ == "__main__":
    check(sys.platform == "darwin" and len(sys.argv) == 1, "macOS only, no arguments")
    os.umask(0o077)
    evidence = {}
    for mode in ("control", "guarded", "no_tools", "wrong_port"):
        with TemporaryDirectory(prefix="pg-pi-os-") as d:
            evidence[mode] = one(Path(d).resolve(), mode)
    print(json.dumps(evidence, indent=2))
