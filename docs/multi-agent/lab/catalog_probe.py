"""Inspect local CLI tool declarations against disposable loopback endpoints."""

from pathlib import Path
from tempfile import TemporaryDirectory
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from threading import Thread
from unittest.mock import patch
import json, sys, shutil, subprocess
import routes_probe as p


def probe(root, engine, leader, disabled=False, codex_label="gpt-5.4"):
    with TemporaryDirectory(dir=root) as h:
        home = Path(h)
        (home / "empty").mkdir()
        samples = []

        class Capture(BaseHTTPRequestHandler):
            def log_message(self, *a):
                pass

            def do_POST(self):
                req = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
                offered = []
                for t in req.get("tools", []):
                    if "tools" in t:
                        offered.extend(
                            t["name"] + "." + sub["name"] for sub in t["tools"]
                        )
                    else:
                        offered.append(
                            t.get("name")
                            or t.get("function", {}).get("name")
                            or t["type"]
                        )
                samples.append(sorted(offered))
                self.send_response(400)
                self.end_headers()
                self.wfile.write(b'{"error":{"message":"catalog captured"}}')

        s = ThreadingHTTPServer(("127.0.0.1", 0), Capture)
        Thread(target=s.serve_forever, args=(0.05,), daemon=True).start()
        try:
            url = "http://127.0.0.1:%d" % s.server_port
            if engine == "pi":
                model = "fixture-id"
                p.save(
                    home / "models.json",
                    dict(
                        providers=dict(
                            fixture=dict(
                                baseUrl=url + "/v1",
                                api="openai-completions",
                                apiKey="test-only",
                                models=[dict(id=model)],
                            )
                        )
                    ),
                )
            if engine == "codex":
                model = codex_label
                (home / "config.toml").write_text(
                    f'model_provider="fixture"\nweb_search="disabled"\nmodel="{model}"\n[model_providers.fixture]\nname="Local"\nbase_url="{url}/v1"\nwire_api="responses"\nrequest_max_retries=0\nstream_max_retries=0\n'
                )
            if engine == "claude":
                model = "sonnet"
                p.save(
                    home / "local.json",
                    dict(ANTHROPIC_BASE_URL=url, ANTHROPIC_API_KEY="test-only"),
                )
            p.save(
                home / "selection.json",
                dict(engine=engine, exe=shutil.which(engine), model=model),
            )
            p.save(
                home / "case.json",
                dict(available=["policy"], facts={"policy": "test data"}),
            )
            mcp = (
                dict(
                    command=sys.executable,
                    args=["-B", str(Path(p.__file__).resolve()), "server", str(home)],
                )
                if leader
                else None
            )
            base = p.proc

            def launch(directory, cmd, extra=None):
                if disabled:
                    cmd = cmd + ["--no-extensions"]
                return base(directory, cmd, extra)

            with patch.object(p, "proc", launch):
                result = p.invoke(home, "test", mcp)
            p.require(
                "failed" in result and samples,
                "mock endpoint did not capture a request",
            )
            p.require(
                all(x == samples[0] for x in samples), "inconsistent tools on retries"
            )
            return samples[0]
        finally:
            s.shutdown()
            s.server_close()


def exercise_scope(root):
    """A rejected or repeated task must never create a second worker."""
    p.save(root / "case.json", dict(available=["policy"], facts={"policy": "test"}))

    def request(roles, extra=False):
        args = dict(roles=roles)
        if extra:
            args["mode"] = "write"
        return (
            json.dumps(
                dict(
                    id=1,
                    method="tools/call",
                    params=dict(name="consult", arguments=args),
                )
            )
            + "\n"
        )

    def denied(raw):
        out = subprocess.run(
            [
                sys.executable,
                "-B",
                str(Path(p.__file__).resolve()),
                "server",
                str(root),
            ],
            input=raw,
            capture_output=True,
            cwd=root,
            text=True,
            env=p.isolated(root),
            check=True,
            timeout=6,
        )
        p.require(
            json.loads(out.stdout)["result"]["isError"],
            "request should have been rejected",
        )
        p.require(not (root / "results.json").exists(), "unexpected dispatch")

    for data in [
        request([]),
        request(["ledger"]),
        request(["policy", "policy"]),
        request(["policy"], True),
    ]:
        denied(data)
    p.require(not (root / "claimed").exists(), "invalid call consumed slot")
    (root / "claimed").touch()
    denied(request(["policy"]))
    print("PASS: empty, outside scope, duplicate, extra field, replay refused")


if __name__ == "__main__":
    with TemporaryDirectory(prefix="pg-catalog-") as t:
        root = Path(t).resolve()
        for engine in ["pi", "claude", "codex"]:
            child, owner = (probe(root, engine, v) for v in (False, True))
            print(engine, dict(child=child, owner=owner))
            p.require(
                not any("consult" in x for x in child)
                and sum("consult" in x for x in owner) == 1,
                "wrong delegation surface",
            )
            if engine in ("pi", "claude"):
                p.require(
                    child == [] and owner == ["mcp__pg__consult"], "unplanned tools"
                )
        # Some local custom-provider requests omit tool declarations.
        # Measure rather than inferring a security property from absence.
        print(
            "Codex, local 6.3 label",
            [
                probe(root, "codex", v, codex_label="gpt-6.3-astra")
                for v in (False, True)
            ],
        )
        noext = probe(root, "pi", True, True)
        p.require(noext == [], "Pi --no-extensions behavior has changed")
        print("Pi owner --no-extensions", noext)
        exercise_scope(root)
