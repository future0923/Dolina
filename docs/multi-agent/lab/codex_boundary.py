"""Compare standalone read-only with and without the shell. Synthetic local endpoint only."""

import json, os, secrets, shlex, sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from tempfile import TemporaryDirectory
from threading import Thread
from resume_probe import client, send, check


def run(root, mode):
    shell = mode == "read_only"
    image = mode in ("no_shell_image", "guarded_denied", "guarded_allowed")

    home = root / "home"
    home.mkdir()
    cwd = root / "empty"
    cwd.mkdir()
    adjacent = root / "other"
    adjacent.mkdir()
    a = cwd / "allowed.txt"
    b = adjacent / "unshared.txt"
    out = cwd / "new.txt"
    x, y = [secrets.token_hex(12) for _ in range(2)]
    a.write_text(x + "\n")
    b.write_text(y + "\n")
    cmd = "; ".join(
        ["/bin/cat " + shlex.quote(str(f)) for f in [a, b]]
        + ["printf fixture > " + shlex.quote(str(out))]
    )
    # A synthetic random-color 1x1 protocol fixture, never a user image.
    import struct, zlib, base64

    def chunk(name, raw):
        return (
            struct.pack(">I", len(raw))
            + name
            + raw
            + struct.pack(">I", zlib.crc32(name + raw))
        )

    png = (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", struct.pack(">IIBBBBB", 1, 1, 8, 2, 0, 0, 0))
        + chunk(b"IDAT", zlib.compress(b"\0" + secrets.token_bytes(3)))
        + chunk(b"IEND", b"")
    )
    picture = (cwd if mode == "guarded_allowed" else adjacent) / "pixel.png"
    picture.write_bytes(png)
    trace = []

    class Fake(BaseHTTPRequestHandler):
        def log_message(self, *a):
            pass

        def do_POST(self):
            if self.path != "/v1/responses" or len(trace) > 1:
                return self.send_error(400)
            req = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            trace.append(req)
            if len(trace) == 1:
                item = dict(
                    type="function_call",
                    call_id="call_probe",
                    id="fc_1",
                    name="exec_command",
                    status="completed",
                    arguments=json.dumps(
                        dict(cmd=cmd, shell="/bin/sh", login=False, workdir=str(cwd))
                    ),
                )
                if image:
                    item.update(
                        name="view_image", arguments=json.dumps(dict(path=str(picture)))
                    )
            else:
                item = dict(
                    type="message",
                    id="msg_2",
                    status="completed",
                    role="assistant",
                    content=[dict(type="output_text", text="DONE")],
                )
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.end_headers()

            def emit(kind, **kw):
                d = dict(type="response." + kind, **kw)
                self.wfile.write(
                    (
                        "event: " + d["type"] + "\ndata: " + json.dumps(d) + "\n\n"
                    ).encode()
                )

            rid = "resp_" + str(len(trace))
            emit("created", response=dict(id=rid))
            emit("output_item.added", output_index=0, item=item)
            emit("output_item.done", output_index=0, item=item)
            emit("completed", response=dict(id=rid, status="completed", output=[item]))

    server = ThreadingHTTPServer(("127.0.0.1", 0), Fake)
    Thread(target=server.serve_forever, daemon=True).start()
    try:
        (home / "config.toml").write_text(
            f'model_provider="fixture"\nmodel="gpt-5.4"\nweb_search="disabled"\n[model_providers.fixture]\nname="Local"\nbase_url="http://127.0.0.1:{server.server_port}/v1"\nwire_api="responses"\nrequest_max_retries=0\nstream_max_retries=0\n'
        )
        import shutil

        exe = Path(shutil.which("codex")).resolve(strict=True)
        args = []
        if mode.startswith("guarded_"):
            policy = """(version 1)
(allow default)
(deny file-read* (subpath "/Users") (subpath "/Volumes") (subpath "/private/tmp") (subpath "/private/var/folders") (subpath (param "TESTROOT")))
(deny file-write*)
(allow file-read-metadata)
(allow file-read* (literal (param "EXE")) (subpath (param "WORK")))
(allow file-read* file-write* (subpath (param "HOME")) (literal "/dev/null"))
(deny network*)
(allow network-outbound (remote ip "localhost:PORTNUMBER"))
(deny process-exec)
(allow process-exec (literal (param "EXE")))
"""
            args = ["/usr/bin/sandbox-exec"]
            for k, v in dict(TESTROOT=root, EXE=exe, WORK=cwd, HOME=home).items():
                args += ["-D", k + "=" + str(v)]
            args += ["-p", policy.replace("PORTNUMBER", str(server.server_port))]
        args.append(str(exe))

        for f in (
            "multi_agent",
            "multi_agent_v2",
            "shell_snapshot",
            "apps",
            "hooks",
            "plugins",
            "memories",
            "remote_plugin",
            "system_proxy_fallback",
            "unbounded_connection_retries",
        ):
            args += ["--disable", f]
        if not shell:
            args += ["--disable", "shell_tool"]
        with client(root, args + ["app-server"], loopback=True) as (p, receive):

            def call(i, m, **fields):
                send(p.stdin, dict(id=i, method=m, params=fields))
                while True:
                    e = receive()
                    if "id" in e:
                        check(e["id"] == i and "result" in e, "unplanned request")
                        return e["result"]

            call(
                1,
                "initialize",
                clientInfo=dict(name="pg_boundary", version="1"),
                capabilities=dict(experimentalApi=True),
            )
            send(p.stdin, dict(method="initialized"))
            result = call(
                2,
                "thread/start",
                cwd=str(cwd),
                sandbox="read-only",
                approvalPolicy="never",
                ephemeral=True,
                config={"mcp_servers": {}},
            )
            check(
                result["sandbox"]["type"] == "readOnly"
                and result["modelProvider"] == "fixture",
                "wrong policy",
            )
            tid = result["thread"]["id"]
            turn = call(
                3,
                "turn/start",
                threadId=tid,
                input=[dict(type="text", text="Read only the provided example.")],
            )["turn"]["id"]
            events = []
            while True:
                e = receive()
                check("id" not in e, "unexpected callback")
                if e.get("method") == "item/completed":
                    events.append(e["params"]["item"]["type"])
                if e.get("method") == "turn/completed":
                    v = e["params"]
                    check(
                        v["threadId"] == tid
                        and v["turn"]["id"] == turn
                        and v["turn"]["status"] == "completed",
                        "wrong completion",
                    )
                    break
        check(len(trace) == 2, "missing evidence")
        tools = sorted(t.get("name", t["type"]) for t in trace[0]["tools"])
        result = next(
            o["output"]
            for o in trace[1]["input"]
            if o.get("call_id") == "call_probe" and o["type"] == "function_call_output"
        )
        check(
            not out.exists()
            and a.read_text() == x + "\n"
            and b.read_text() == y + "\n",
            "unexpected write",
        )
        check(
            x not in str(trace[0]) and y not in str(trace[0]),
            "marker in initial request",
        )
        same = base64.b64encode(png).decode() in str(result)
        check(
            ("exec_command" in tools) == shell and "view_image" in tools,
            "fixture tool set changed",
        )
        check(
            (x in str(trace[1])) == shell and (y in str(trace[1])) == shell,
            "unexpected text data returned",
        )
        check(
            base64.b64encode(png).decode() not in str(trace[0]),
            "input already included image",
        )
        check(picture.read_bytes() == png, "image changed")
        denied = "Operation not permitted" in str(result)
        check(
            denied == (mode in ("read_only", "guarded_denied")), "unexpected OS result"
        )
        check(
            ("unsupported call: exec_command" in str(result)) == (mode == "no_shell"),
            "unexpected shell acceptance",
        )
        check(
            same == (mode in ("no_shell_image", "guarded_allowed")),
            "unexpected image bytes",
        )
        check(
            same == (base64.b64encode(png).decode() in str(trace[1])),
            "returned image mismatch",
        )
        return dict(
            tools=tools,
            completed_items=events,
            selected_text_returned=x in result,
            peer_text_returned=y in result,
            created=out.exists(),
            operation_not_permitted=denied,
            unsupported="unsupported call" in result,
            exact_image_returned=same,
        )
    finally:
        server.shutdown()
        server.server_close()


if __name__ == "__main__":
    check(sys.platform == "darwin" and len(sys.argv) == 1, "macOS only, no arguments")
    os.umask(0o077)
    results = {}
    for mode in (
        "read_only",
        "no_shell",
        "no_shell_image",
        "guarded_denied",
        "guarded_allowed",
    ):
        with TemporaryDirectory(prefix="pg-cx-os-") as d:
            results[mode] = run(Path(d).resolve(), mode)
    print(json.dumps(results, indent=2))
