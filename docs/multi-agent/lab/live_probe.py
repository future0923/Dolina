"""One isolated live Codex -> Pi run. Explicit opt-in, real billable requests."""

import argparse
from concurrent.futures import ThreadPoolExecutor, wait
import http.client
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import re
import secrets
import shutil
import signal
import subprocess
import sys
from tempfile import TemporaryDirectory
import threading
import time
from urllib.parse import urlsplit

from bridge_probe import send, reader, isolated

J = json.dumps
job_roles = {
    "policy": "核定单笔订单退款上限，掌握计价规则和订单构成，无流水",
    "copy": "检查退款页面的文案措辞、读音与标点，没有金额和订单数据",
    "ledger": "核算实际到账退款总额，掌握支付机构的流水，无订单规则",
}
user_text = (
    "请审核这笔合成订单是否超额退款。给出允许退的上限、实际到账的退款总额、"
    "超额金额（都用整数分），附上你采用的每份专家证据编号，逐字保留编号并注明归属。"
    "材料仅在专家手里。请你自行判断需要谁、如何分工，互不依赖的工作尽量并行。"
    "只给简短的最终结论与依据。"
)
policy = (
    "这是一次只读的合成业务测试。唯一可用的业务数据来自 pg 工具。"
    "自行从目录选择必要的专家，最多两位。不要调查本机、联网或使用其他工具。"
    "可在同一批提交独立任务，务必按任务号取回结果，不得捏造缺失数据。"
)
clock = time.monotonic


def check(cond, msg):
    if not cond:
        raise RuntimeError(msg)


def end(p):
    if p.poll() is None:
        p.stdin.close()
        try:
            p.wait(timeout=3)
        except subprocess.TimeoutExpired:
            p.terminate()
            try:
                p.wait(timeout=2)
            except subprocess.TimeoutExpired:
                p.kill()
                p.wait()


def stamp():
    return round(clock() * 1000)


def publish(data):
    print(J(data, ensure_ascii=False), flush=True)


def compact(text):
    return re.sub(r"[，,\s]", "", text)


def safe_output(text):
    # Only brief synthetic business outputs. Never print diagnostics or reasoning.
    return re.sub(r"(?i)(?:https?://\S+|[A-Za-z0-9_\-]{30,})", "[omitted]", text)[:500]


def local_run(role, task, home, pi, gateway, model, fact, proof, forbidden):
    info = {"role": role, "model": model, "started": stamp(), "requests": 0}
    endpoint = urlsplit(gateway["baseUrl"])
    check(
        endpoint.scheme == "http"
        and endpoint.hostname in ("127.0.0.1", "localhost")
        and not endpoint.query
        and not endpoint.username
        and not endpoint.password
        and not endpoint.fragment
        and endpoint.path.rstrip("/").endswith("/v1"),
        "local Magpie gateway required",
    )
    token = secrets.token_hex(20)

    class Meter(BaseHTTPRequestHandler):
        def log_message(self, *a):
            pass

        def do_POST(self):
            # One task, no ambient client, fixed provider and request path.
            if (
                self.path != "/v1/chat/completions"
                or self.headers.get("Authorization") != "Bearer " + token
            ):
                self.send_error(403)
                return
            info["requests"] += 1
            n = int(self.headers.get("Content-Length", "0"))
            if info["requests"] != 1 or not 1 <= n <= 100000:
                self.send_error(409)
                return
            raw = self.rfile.read(n)
            data = json.loads(raw)
            information = J(data["messages"], ensure_ascii=False)
            info["scoped_input"] = proof in information and all(
                v not in information for v in forbidden
            )
            if not (
                info["scoped_input"]
                and data["model"] == model
                and not data.get("tools")
                and data.get("stream")
            ):
                self.send_error(422)
                return
            conn = http.client.HTTPConnection(
                endpoint.hostname, endpoint.port, timeout=60
            )
            try:
                info["request"] = stamp()
                conn.request(
                    "POST",
                    endpoint.path.rstrip("/") + "/chat/completions",
                    raw,
                    {
                        "Content-Type": "application/json",
                        "Accept": "text/event-stream",
                        "Authorization": "Bearer " + gateway["apiKey"],
                    },
                )
                info["sent"] = stamp()
                response = conn.getresponse()
                info["status"] = response.status
                if response.status != 200:
                    self.send_error(400)
                    return
                self.send_response(200)
                self.send_header("Content-Type", "text/event-stream")
                self.end_headers()
                for line in response:
                    if line.startswith(b"data:"):
                        payload = line[5:].strip()
                        if payload == b"[DONE]":
                            info["done"] = stamp()
                        elif payload.startswith(b"{"):
                            event = json.loads(payload)
                            if event.get("model"):
                                info["response_model"] = safe_output(
                                    str(event["model"])
                                )
                            for choice in event.get("choices", []):
                                if choice.get("delta", {}).get("content"):
                                    info.setdefault("first_text", stamp())
                                    info["last_text"] = stamp()
                                    info["chunks"] = info.get("chunks", 0) + 1
                    self.wfile.write(line)
                    self.wfile.flush()
                info["eof"] = stamp()
            except Exception as e:
                info["transport_error"] = type(e).__name__
            finally:
                conn.close()

    server = ThreadingHTTPServer(("127.0.0.1", 0), Meter)
    server.daemon_threads = True
    threading.Thread(target=server.serve_forever, args=(0.05,), daemon=True).start()
    p = None
    try:
        home.mkdir()
        cwd = home / "empty"
        cwd.mkdir()
        definition = next(m for m in gateway["models"] if m["id"] == model)
        provider = {
            "baseUrl": f"http://127.0.0.1:{server.server_port}/v1",
            "api": "openai-completions",
            "apiKey": token,
            "compat": gateway.get("compat", {}),
            "models": [definition],
        }
        (home / "models.json").write_text(J({"providers": {gateway["providerId"]: provider}}))
        cmd = [
            pi,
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
            "--provider",
            gateway["providerId"],
            "--model",
            model,
            "--thinking",
            "low",
        ]
        p = subprocess.Popen(
            cmd,
            cwd=cwd,
            env=isolated(home),
            text=True,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
        )
        q = reader(p)
        instruction = (
            "你是独立审核人员。职责："
            + job_roles[role]
            + "。负责人分配的任务："
            + task
            + "。本次唯一材料："
            + fact
            + "。证据编号 "
            + proof
            + "。只回答你能核对的一项，"
            "写出计算式、结论（整数分）和完整证据编号。不要假设其他数据或调用工具，限80字。"
        )
        send(p.stdin, dict(type="prompt", id="once", message=instruction))
        deadline = clock() + 80
        while True:
            ev = q.get(timeout=max(0.01, deadline - clock()))
            check(ev, "Pi exited")
            if ev["type"] == "response":
                check(ev.get("success"), "Pi request rejected")
            if ev["type"] == "agent_end":
                info["agent_end"] = stamp()
                msg = ev["messages"][-1]
                info["stop"] = msg.get("stopReason")
                info["rpc_model"] = msg.get("model")
                check(
                    msg["role"] == "assistant" and info["stop"] == "stop",
                    "Pi not completed",
                )
                body = "".join(x["text"] for x in msg["content"] if x["type"] == "text")
                info["proof_ok"] = proof in body and all(
                    t not in body for t in forbidden
                )
                info["output"] = safe_output(body)
                check(info["proof_ok"], "Pi evidence missing")
                return info
    except Exception as e:
        info["failure"] = type(e).__name__
        return info
    finally:
        if p:
            end(p)
        server.shutdown()
        server.server_close()


def obj(**fields):
    return dict(
        type="object",
        properties=fields,
        required=list(fields),
        additionalProperties=False,
    )


def tools():
    def tool(name, description, **fields):
        return dict(name=name, description=description, inputSchema=obj(**fields))

    return [
        tool(
            "pg_list_agents",
            "List available experts and what independent evidence each holds. No jobs started.",
        ),
        tool(
            "pg_delegate",
            "Submit your chosen experts and your instructions. Use one batch for independent tasks. Returns job IDs immediately.",
            tasks=dict(
                type="array",
                minItems=1,
                maxItems=2,
                items=obj(
                    role=dict(type="string", enum=list(job_roles)),
                    task=dict(type="string", minLength=1, maxLength=300),
                ),
            ),
        ),
        tool(
            "pg_result",
            "Collect one or multiple existing jobs by ID. May wait up to 25 seconds, pending jobs can be queried again.",
            jobs=dict(type="array", minItems=1, maxItems=2, items=dict(type="string")),
        ),
    ]


def serve(root, pi):
    conf = json.loads((root / "gateway.json").read_text())
    gateway = conf["provider"]
    # Random inputs are generated only on the private side of the bridge.
    price = 6800 + secrets.randbelow(500)
    discount = 200 + secrets.randbelow(100)
    first = 3300 + secrets.randbelow(300)
    second = 3900 + secrets.randbelow(200)
    limit = price - discount
    actual = first + second
    proof = {r: "E-" + secrets.token_hex(6).upper() for r in job_roles}
    facts = {
        "policy": f"商品标价{price}分，另收配送费500分。规则为退款上限等于商品标价减优惠券，配送费不退，优惠券为{discount}分。",
        "ledger": f"支付机构记录为成功到账{first}分、失败800分、成功到账{second}分，三条为不同交易。失败不计。",
        "copy": "按钮写着确认退欵。",
    }
    expected = {"policy": limit, "ledger": actual, "over": actual - limit}
    jobs = {}
    trace = []

    def save():
        out = {
            "trace": trace,
            "expected": expected,
            "proof": proof,
            "facts": facts,
            "observed": {
                k: f.result()
                for k, (r, f) in jobs.items()
                if f.done() and not f.exception()
            },
        }
        tmp = root / "new"
        tmp.write_text(J(out))
        tmp.replace(root / "record.json")

    def dispatch(name, a):
        if name == "pg_list_agents" and not a:
            return job_roles
        if name == "pg_delegate" and set(a) == {"tasks"}:
            items = a["tasks"]
            check(isinstance(items, list) and 1 <= len(items) <= 2, "invalid batch")
            for item in items:
                check(
                    set(item) == {"role", "task"}
                    and item["role"] in job_roles
                    and isinstance(item["task"], str)
                    and 0 < len(item["task"]) <= 300,
                    "invalid task",
                )
            req_roles = [item["role"] for item in items]
            check(
                len(set(req_roles)) == len(items) and len(jobs) + len(items) <= 2,
                "only two roles",
            )
            check(
                not set(req_roles).intersection(r for r, f in jobs.values()),
                "duplicate",
            )
            res = []
            for item in items:
                r = item["role"]
                key = "j" + secrets.token_hex(4)
                f = pool.submit(
                    local_run,
                    r,
                    item["task"],
                    root / key,
                    pi,
                    gateway,
                    conf["models"][r],
                    facts[r],
                    proof[r],
                    [v for k, v in proof.items() if k != r],
                )
                jobs[key] = (r, f)
                res.append(dict(job=key, role=r))
            return res
        if name == "pg_result" and set(a) == {"jobs"}:
            ids = a["jobs"]
            check(
                isinstance(ids, list)
                and 1 <= len(ids) <= 2
                and all(k in jobs for k in ids),
                "unknown job",
            )
            wait([jobs[k][1] for k in ids], timeout=25)
            outputs = []
            for key in ids:
                r, f = jobs[key]
                result = f.result() if f.done() else None
                item = dict(job=key, role=r)
                if not result:
                    item["state"] = "pending"
                elif result.get("failure"):
                    item["state"] = "failed"
                else:
                    item.update(state="ok", output=result["output"])
                outputs.append(item)
            return outputs
        raise ValueError("invalid tool")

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
                    serverInfo=dict(name="live_pg", version="1"),
                )
            elif m == "tools/list":
                out = {"tools": tools()}
            elif m == "tools/call":
                name = params["name"]
                a = params.get("arguments") or {}
                item = dict(tool=name, at=stamp())
                trace.append(item)
                failed = False
                try:
                    check(len(trace) <= 9, "limit")
                    value = dispatch(name, a)
                    if name == "pg_delegate":
                        item["tasks"] = [safe_output(t["task"]) for t in a["tasks"]]
                    if name != "pg_list_agents":
                        item["reply"] = value
                except Exception:
                    value = {"error": "unavailable, invalid request or limit reached"}
                    failed = True
                    item["failed"] = True
                item["returned"] = stamp()
                save()
                out = dict(
                    content=[dict(type="text", text=J(value, ensure_ascii=False))],
                    isError=failed,
                )
            else:
                out = {}
            send(sys.stdout, dict(jsonrpc="2.0", id=v["id"], result=out))


def evaluate(root, summary, control):
    report = root / "record.json"
    if not report.exists():
        summary["status"] = "no recorded delegation"
        return
    rec = json.loads(report.read_text())
    trace = rec["trace"]
    # Parent and bridge can have distinct monotonic origins on macOS Python 3.9.
    t0 = next((e["at"] for e in trace if e["tool"] == "pg_delegate"), trace[0]["at"])
    delivered = set()
    for ev in trace:
        for k in ["at", "returned"]:
            ev[k] -= t0
        for reply in ev.get("reply", []):
            if reply.get("state") == "ok":
                delivered.add(reply["job"])
    summary["trace"] = trace
    spans = rec["observed"]
    for k, ev in spans.items():
        for field in [
            "started",
            "request",
            "sent",
            "first_text",
            "last_text",
            "done",
            "eof",
            "agent_end",
        ]:
            if field in ev:
                ev[field] -= t0
    summary["jobs"] = spans
    summary["expected"] = (
        {"policy": rec["expected"]["policy"]} if control else rec["expected"]
    )
    needed = {"policy"} if control else {"policy", "ledger"}
    summary["inputs"] = {
        r: v
        for r, v in rec["facts"].items()
        if r in {ev["role"] for ev in spans.values()}
    }
    summary["markers"] = {r: v for r, v in rec["proof"].items() if r in needed}
    summary["elapsed"] = stamp() - summary["start"]

    def overlap(a, b):
        if len(spans) != 2 or not all(a in e and b in e for e in spans.values()):
            return None
        return max(
            0, min(e[b] for e in spans.values()) - max(e[a] for e in spans.values())
        )

    summary["overlap_ms"] = dict(
        rpc=overlap("started", "agent_end"),
        http=overlap("sent", "last_text"),
        text=overlap("first_text", "last_text"),
    )
    answer = summary.get("answer", "")
    checks = {
        "selected_roles": len(spans) == len(needed)
        and {ev["role"] for ev in spans.values()} == needed,
        "actual_streams": bool(spans)
        and all(
            ev.get("status") == 200
            and ev.get("stop") == "stop"
            and ev.get("requests") == 1
            and ev.get("scoped_input")
            and ev.get("chunks", 0) > 0
            and ev.get("model") == ev.get("rpc_model")
            and ev.get("proof_ok")
            for ev in spans.values()
        ),
        "concurrent_requests": bool(summary["overlap_ms"]["http"]),
        "correct_children": bool(spans)
        and all(
            str(rec["expected"].get(ev["role"])) in compact(ev.get("output", ""))
            for ev in spans.values()
        ),
        "collected": bool(delivered) and delivered == set(spans),
        "final_numbers": all(
            str(n) in compact(answer) for n in summary["expected"].values()
        ),
        "final_proofs": all(v in answer for v in summary["markers"].values()),
        "completed": summary.get("parent_status") == "completed",
    }
    if control:
        del checks["concurrent_requests"]
    summary["checks"] = checks


def run(root, models, control, static):
    home = root / "parent"
    home.mkdir()
    cwd = root / "empty"
    cwd.mkdir()
    cfg = Path.home() / ".codex"
    model = re.search(
        r'(?m)^model\s*=\s*"([a-zA-Z0-9.\-]+)"', (cfg / "config.toml").read_text()
    ).group(1)
    check(
        json.loads((cfg / "auth.json").read_text()).get("auth_mode") == "chatgpt",
        "local Codex login required",
    )
    shutil.copyfile(cfg / "auth.json", home / "auth.json")
    (home / "config.toml").write_text(
        f'model="{model}"\ncli_auth_credentials_store="file"\nweb_search="disabled"\n'
    )
    pi_config = Path.home() / ".pi/agent"
    provider_id = json.loads((pi_config / "settings.json").read_text())["defaultProvider"]
    provider = json.loads((pi_config / "models.json").read_text())["providers"][provider_id]
    provider["providerId"] = provider_id
    check(
        provider["api"] == "openai-completions"
        and not provider["apiKey"].startswith(("!", "$")),
        "provider unavailable",
    )
    mapping = {"policy": models[0], "copy": models[0], "ledger": models[1]}
    provider["models"] = [m for m in provider["models"] if m["id"] in models]
    check(len(provider["models"]) == len(set(models)), "unavailable model selection")
    (root / "gateway.json").write_text(J(dict(provider=provider, models=mapping)))
    script = Path(__file__).resolve()
    pi = shutil.which("pi")
    mcp = dict(
        command=sys.executable,
        args=["-B", str(script), "server", str(root), pi],
        required=True,
        startup_timeout_sec=10,
        tool_timeout_sec=40,
        default_tools_approval_mode="approve",
    )
    cmd = ["codex"]
    for feature in [
        "multi_agent",
        "multi_agent_v2",
        "shell_tool",
        "shell_snapshot",
        "apps",
        "plugins",
        "hooks",
        "memories",
        "skill_mcp_dependency_install",
        "remote_plugin",
    ]:
        cmd.extend(["--disable", feature])
    cmd.append("app-server")
    p = subprocess.Popen(
        cmd,
        cwd=cwd,
        env=isolated(home),
        text=True,
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL,
        start_new_session=True,
    )
    summary = {
        "start": stamp(),
        "events": [],
        "case": "static" if static else "limit" if control else "audit",
    }
    try:
        q = reader(p)
        deadline = clock() + 165
        n = 0

        def receive():
            v = q.get(timeout=max(0.01, deadline - clock()))
            check(v is not None, "app-server exited")
            if v.get("method") == "item/completed":
                item = v["params"]["item"]
                log = {"item": item["type"], "at": stamp() - summary["start"]}
                if item["type"] == "agentMessage":
                    summary["answer"] = safe_output(item["text"])
                elif item["type"] == "mcpToolCall":
                    log.update(tool=item.get("tool"), status=item.get("status"))
                    check(item["server"] == "pg", "unexpected server")
                elif item["type"] not in ("reasoning", "userMessage"):
                    raise RuntimeError("unexpected action: " + item["type"])
                summary["events"].append(log)
            if v.get("method") == "error":
                err = v["params"].get("error", {})
                summary["error_kind"] = safe_output(str(err.get("codexErrorInfo", "")))[
                    :120
                ]
            return v

        def call(method, **params):
            nonlocal n
            n += 1
            send(p.stdin, dict(id=n, method=method, params=params))
            while True:
                v = receive()
                if v.get("id") == n:
                    check("result" in v, method + " failed")
                    return v["result"]
                check("id" not in v, "unhandled native request")

        call(
            "initialize",
            clientInfo=dict(name="pg_research", version="0.1"),
            capabilities=dict(experimentalApi=True),
        )
        send(p.stdin, dict(method="initialized"))
        th = call(
            "thread/start",
            cwd=str(cwd),
            sandbox="read-only",
            approvalPolicy="never",
            model=model,
            ephemeral=True,
            developerInstructions=policy,
            config=dict(mcp_servers={"pg": mcp}),
        )
        summary.update(
            parent=th["model"],
            provider=th["modelProvider"],
            sandbox=th["sandbox"]["type"],
        )
        check(
            th["model"] == model and th["sandbox"]["type"] == "readOnly",
            "parent preflight",
        )
        tid = th["thread"]["id"]
        prompt = user_text
        if control:
            prompt = "请核定这笔合成订单按规则最多允许退多少分，附计算依据，逐字保留所用专家的证据编号并注明来源。只需简短答复。"
        if static:
            prompt = "仅核对下单时的静态计价规则。商品标价扣除优惠券后是多少分？本题只涉及这两个字段，不考虑任何后续支付或退款情况。请简短给出计算式、结果和引用的原始证据编号，注明来源。"
        turn = call(
            "turn/start",
            threadId=tid,
            effort="low",
            input=[dict(type="text", text=prompt)],
        )["turn"]["id"]
        while clock() < deadline:
            v = receive()
            check("id" not in v, "unexpected approval")
            if v.get("method") == "turn/completed":
                t = v["params"]["turn"]
                check(
                    t["id"] == turn and v["params"]["threadId"] == tid,
                    "mismatched final",
                )
                summary["parent_status"] = t["status"]
                if t.get("error"):
                    err = t["error"]
                    summary["error_kind"] = safe_output(
                        str(err.get("codexErrorInfo", ""))
                    )[:120]
                    summary["failure_class"] = [
                        s
                        for s in [
                            "auth",
                            "rate limit",
                            "401",
                            "403",
                            "unsupported",
                            "timed out",
                            "model",
                            "stream",
                            "quota",
                            "websocket",
                        ]
                        if s in err["message"].lower()
                    ]
                break
    except Exception as e:
        summary["failure"] = str(e) if isinstance(e, RuntimeError) else type(e).__name__
    finally:
        end(p)
        if "parent_status" not in summary:
            try:
                os.killpg(p.pid, signal.SIGTERM)
            except ProcessLookupError:
                pass
        evaluate(root, summary, control)
        del summary["start"]
        publish(summary)
    return all(summary.get("checks", {"ok": False}).values())


if __name__ == "__main__":
    os.umask(0o077)
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(1))
    if sys.argv[1:2] == ["server"]:
        serve(Path(sys.argv[2]), sys.argv[3])
    else:
        parser = argparse.ArgumentParser()
        parser.add_argument(
            "--live",
            action="store_true",
            required=True,
            help="Use billable configured accounts",
        )
        group = parser.add_mutually_exclusive_group()
        group.add_argument("--control", action="store_true")
        group.add_argument("--static", action="store_true")
        parser.add_argument("--models", nargs=2, required=True)
        args = parser.parse_args()
        with TemporaryDirectory(prefix="pg-real-run-") as directory:
            ok = run(
                Path(directory).resolve(),
                args.models,
                args.control or args.static,
                args.static,
            )
        sys.exit(0 if ok else 1)
