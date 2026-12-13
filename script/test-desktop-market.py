#!/usr/bin/env python3
"""Exercise the actual Git HTTPS client and signed market on loopback only."""
import json
import os
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
import ssl
import subprocess
import tempfile
import threading

ROOT = Path(__file__).resolve().parents[1]


class Git(BaseHTTPRequestHandler):
    def serve(self):
        route, _, query = self.path.partition("?")
        if route not in ("/catalog/info/refs", "/catalog/git-upload-pack"):
            return self.send_error(404)
        if (self.server.root / "catalog/.git/offline").exists():
            return self.send_error(503)
        count = int(self.headers.get("Content-Length", 0))
        if not 0 <= count <= 1024 * 1024:
            return self.send_error(413)
        env = dict(self.server.git_env, GIT_PROJECT_ROOT=str(self.server.root),
                   GIT_HTTP_EXPORT_ALL="1", REQUEST_METHOD=self.command,
                   CONTENT_TYPE=self.headers.get("Content-Type", ""),
                   CONTENT_LENGTH=str(count), PATH_INFO=route, QUERY_STRING=query,
                   REMOTE_ADDR="127.0.0.1")
        body = subprocess.check_output(["git", "http-backend"], env=env,
                                       input=self.rfile.read(count), timeout=15)
        headers, data = body.split(b"\r\n\r\n", 1)
        self.send_response(200)
        for line in headers.decode().splitlines():
            key, value = line.split(":", 1)
            self.send_header(key, value.strip())
        self.end_headers()
        self.wfile.write(data)

    do_POST = do_GET = serve


def check(work, binary):
    cert, key = work / "server.pem", work / "server.key"
    conf = work / "openssl.cnf"
    conf.write_text("""[req]
prompt=no
distinguished_name=dn
x509_extensions=ext
[dn]
CN=127.0.0.1
[ext]
subjectAltName=IP:127.0.0.1
basicConstraints=critical,CA:TRUE
""")
    subprocess.run(["openssl", "req", "-newkey", "rsa:2048", "-nodes", "-x509",
                    "-days", "1", "-sha256", "-config", conf, "-keyout", key, "-out", cert],
                   check=True, stderr=subprocess.PIPE)
    repo = work / "catalog"
    env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
    env.update(GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull,
               GIT_SSL_CAINFO=str(cert), NO_PROXY="127.0.0.1", no_proxy="127.0.0.1")
    subprocess.run(["git", "init", "-q", str(repo)], env=env, check=True)
    (repo / ".git/isolated-market-test").touch()
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    ctx.load_cert_chain(cert, key)
    with HTTPServer(("127.0.0.1", 0), Git) as server:
        server.socket = ctx.wrap_socket(server.socket, server_side=True)
        server.git_env, server.root = env, work
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            env.update(PEREGRINE_MARKET_TEST_REPO=str(repo),
                       PEREGRINE_MARKET_TEST_URL=f"https://127.0.0.1:{server.server_port}/catalog",
                       PEREGRINE_DATA_DIR=str(work / "profile"), PEREGRINE_NO_KEYCHAIN="1")
            name = "extensions::catalog::archive_tests::desktop_market_over_https"
            result = subprocess.run([binary, "--exact", name, "--ignored"], cwd=ROOT,
                                    env=env, stdout=subprocess.PIPE, text=True)
            print(result.stdout, end="")
            result.check_returncode()
            if "1 passed;" not in result.stdout:
                raise SystemExit("Expected exactly one HTTPS market test")
        finally:
            server.shutdown()
            thread.join()


if __name__ == "__main__":
    artifacts = subprocess.check_output([
        "cargo", "test", "--offline", "-p", "peregrine", "--lib", "--no-run",
        "--message-format=json-render-diagnostics"
    ], cwd=ROOT, text=True)
    binary, = (item["executable"] for item in map(json.loads, artifacts.splitlines())
               if item.get("executable") and item["target"]["name"] == "peregrine")
    with tempfile.TemporaryDirectory(prefix="peregrine-market-") as d:
        check(Path(d).resolve(), binary)
