"""Isolated real-model checks. Explicit --live opt-in. Only synthetic payloads."""

from concurrent.futures import ThreadPoolExecutor, as_completed
from pathlib import Path
from tempfile import TemporaryDirectory
from urllib.parse import urlsplit
import argparse, json, os, re, secrets, shutil, subprocess, sys, time
from bridge_probe import isolated, reader, send, stop


def require(test, why):
    if not test:
        raise RuntimeError(why)


def load(path):
    return json.loads(path.read_text())


def save(path, obj):
    path.write_text(json.dumps(obj, ensure_ascii=False, indent=2) + "\n")


def local(url):
    e = urlsplit(url)
    require(
        e.scheme == "http"
        and e.hostname in {"127.0.0.1", "localhost", "::1"}
        and not (e.username or e.password or e.query or e.fragment),
        "Expected a local gateway",
    )


def stage(engine, home, pi_model):
    home.mkdir()
    (home / "empty").mkdir()
    source = Path.home()
    if engine == "codex":
        cfg = source / ".codex"
        model = re.search(
            r'(?m)^model\s*=\s*"([a-zA-Z0-9.\-]+)"', (cfg / "config.toml").read_text()
        ).group(1)
        require(
            load(cfg / "auth.json").get("auth_mode") == "chatgpt",
            "Codex login required",
        )
        shutil.copyfile(cfg / "auth.json", home / "auth.json")
        (home / "config.toml").write_text(
            f'model="{model}"\ncli_auth_credentials_store="file"\nweb_search="disabled"\n'
        )
    elif engine == "pi":
        cfg = source / ".pi/agent"
        name = load(cfg / "settings.json")["defaultProvider"]
        settings = load(cfg / "models.json")["providers"][name]
        local(settings["baseUrl"])
        require(
            settings["api"] == "openai-completions"
            and not settings["apiKey"].startswith(("!", "$")),
            "Pi gateway unavailable",
        )
        selected = next(m for m in settings["models"] if m["id"] == pi_model)
        model = selected["id"]
        provider = {
            k: settings[k]
            for k in ("baseUrl", "api", "apiKey", "compat")
            if k in settings
        }
        provider["models"] = [
            {
                k: selected[k]
                for k in (
                    "id",
                    "name",
                    "reasoning",
                    "contextWindow",
                    "maxTokens",
                    "thinkingLevelMap",
                    "cost",
                    "input",
                )
                if k in selected
            }
        ]
        save(home / "models.json", {"providers": {name: provider}})
    elif engine == "claude":
        cfg = load(source / ".claude/settings.json")
        model = "auto/glm-5.3-flash[1m]"
        require(
            model in [o["model"] for o in cfg["modelPicker"]["options"]],
            "No configured Claude route",
        )
        fields = cfg["env"]
        local(fields["ANTHROPIC_BASE_URL"])
        save(
            home / "local.json",
            dict(
                ANTHROPIC_BASE_URL=fields["ANTHROPIC_BASE_URL"],
                ANTHROPIC_API_KEY=fields.get("ANTHROPIC_API_KEY")
                or fields["ANTHROPIC_AUTH_TOKEN"],
            ),
        )
    else:
        raise ValueError("unknown engine")
    save(
        home / "selection.json",
        dict(engine=engine, model=model, exe=shutil.which(engine)),
    )


def proc(home, cmd, extra=None):
    return subprocess.Popen(
        cmd,
        cwd=home / "empty",
        env={**isolated(home), **(extra or {})},
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL,
        text=True,
    )


def codex(home, sel, prompt, server, info):
    cmd = [sel["exe"]]
    for name in (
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
    ):
        cmd.extend(["--disable", name])
    p = proc(home, cmd + ["app-server"])
    try:
        q = reader(p)

        def receive():
            v = q.get(timeout=110)
            require(
                v and "error" not in v and not ("method" in v and "id" in v),
                "unexpected Codex request or error",
            )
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
            clientInfo=dict(name="pg_lab", version="0.1"),
            capabilities=dict(experimentalApi=True),
        )
        send(p.stdin, dict(method="initialized"))
        servers = {}
        if server:
            servers["pg"] = dict(
                **server,
                required=True,
                tool_timeout_sec=90,
                default_tools_approval_mode="approve",
            )
        th = call(
            2,
            "thread/start",
            cwd=str(home / "empty"),
            sandbox="read-only",
            approvalPolicy="never",
            model=sel["model"],
            ephemeral=True,
            config=dict(mcp_servers=servers),
        )
        tid = th["thread"]["id"]
        require(
            th["model"] == sel["model"] and th["sandbox"]["type"] == "readOnly",
            "Codex preflight",
        )
        turn = call(
            3,
            "turn/start",
            threadId=tid,
            effort="low",
            input=[dict(type="text", text=prompt)],
        )["turn"]["id"]
        deadline = time.monotonic() + 140
        text = ""
        while time.monotonic() < deadline:
            v = receive()
            method = v.get("method")
            a = v.get("params", {})
            if (
                method == "thread/tokenUsage/updated"
                and a["threadId"] == tid
                and a["turnId"] == turn
            ):
                info["usage"] = a["tokenUsage"]["total"]
            if method == "item/completed":
                item = a["item"]
                if item["type"] == "agentMessage":
                    text = item["text"]
                elif item["type"] == "mcpToolCall":
                    require(server and item.get("server") == "pg", "wrong service")
                    info["tools"].append(item["tool"])
                else:
                    require(
                        item["type"] in {"reasoning", "userMessage"}, "unexpected item"
                    )
            if method == "turn/completed":
                require(
                    a["turn"]["id"] == turn
                    and a["threadId"] == tid
                    and a["turn"]["status"] == "completed"
                    and text,
                    "Codex not completed",
                )
                return text
        raise RuntimeError("Codex timeout")
    finally:
        stop(p)


def invoke(home, prompt, server=None):
    sel = load(home / "selection.json")
    info = dict(engine=sel["engine"], model=sel["model"], tools=[])
    started = time.monotonic()
    try:
        text = {"codex": codex, "claude": claude, "pi": pi}[sel["engine"]](
            home, sel, prompt, server, info
        )
        require(
            not re.search(r"(?i)https?://|/Users/|/private/|[a-zA-Z0-9_-]{45,}", text),
            "unsafe reply",
        )
        info["answer"] = text
    except Exception as e:
        info["failed"] = type(e).__name__
        if isinstance(e, RuntimeError):
            info["reason"] = str(e)[:70]
    info["ms"] = round((time.monotonic() - started) * 1000)
    return info


def pi(home, sel, prompt, server, info):
    name = next(iter(load(home / "models.json")["providers"]))
    cmd = [
        sel["exe"],
        "--mode",
        "rpc",
        "--offline",
        "--no-approve",
        "--no-context-files",
        "--no-session",
        "--no-extensions",
        "--no-skills",
        "--no-prompt-templates",
        "--provider",
        name,
        "--model",
        sel["model"],
        "--thinking",
        "low",
    ]
    if server:
        save(
            home / "mcp.json",
            dict(
                mcpServers={
                    "pg": dict(
                        **server,
                        exposure="hidden",
                        toolExposure={"consult": "direct"},
                        timeout=90,
                    )
                }
            ),
        )
        # Pi 1.7.0 ships MCP as an extension. Allow it only in a new,
        # private profile with a single explicitly named tool.
        cmd.remove("--no-extensions")
        cmd += ["--no-builtin-tools", "--tools", "mcp__pg__consult"]
    else:
        cmd += ["--no-mcp", "--no-tools"]
    p = proc(home, cmd)
    try:
        q = reader(p)
        send(p.stdin, dict(type="prompt", id="once", message=prompt))
        last = None
        totals = {}
        deadline = time.monotonic() + (130 if server else 55)
        while time.monotonic() < deadline:
            ev = q.get(timeout=max(0.01, deadline - time.monotonic()))
            require(ev, "Pi exited")
            if ev["type"] == "response":
                require(ev["success"], "Pi rejected request")
            if ev["type"] == "auto_retry_start":
                raise RuntimeError("Pi provider retry")
            if ev["type"] == "tool_execution_start":
                require(
                    server and ev["toolName"] == "mcp__pg__consult",
                    "unexpected Pi tool",
                )
                info["tools"].append(ev["toolName"])
            if ev["type"] == "message_end" and ev["message"]["role"] == "assistant":
                last = ev["message"]
                for k, n in last.get("usage", {}).items():
                    if k in (
                        "input",
                        "output",
                        "cacheRead",
                        "cacheWrite",
                        "totalTokens",
                    ) and isinstance(n, int):
                        totals[k] = totals.get(k, 0) + n
            if ev["type"] == "agent_settled":
                require(
                    not ev["aborted"] and last and last["stopReason"] == "stop",
                    "Pi failed",
                )
                info["usage"] = totals
                require(last["model"] == sel["model"], "Pi selected a different model")
                return "".join(
                    x["text"] for x in last["content"] if x["type"] == "text"
                )
        raise RuntimeError("Pi timeout")
    finally:
        stop(p)


def claude(home, sel, prompt, server, info):
    extra = dict(
        **load(home / "local.json"),
        CLAUDE_CONFIG_DIR=str(home),
        CLAUDE_CODE_MAX_RETRIES="0",
        DISABLE_AUTOUPDATER="1",
        CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC="1",
        ENABLE_TOOL_SEARCH="false",
    )
    cmd = [
        sel["exe"],
        "--bare",
        "--no-session-persistence",
        "--strict-mcp-config",
        "--tools",
        "",
        "--permission-mode",
        "dontAsk",
        "--model",
        sel["model"],
        "--output-format",
        "stream-json",
        "--verbose",
        "--max-turns",
        "4",
    ]
    if server:
        save(home / "mcp.json", dict(mcpServers={"pg": server}))
        cmd += [
            "--mcp-config",
            str(home / "mcp.json"),
            "--allowedTools",
            "mcp__pg__consult",
        ]
    cmd += ["-p", prompt]
    p = proc(home, cmd, extra)
    try:
        stdout, _ = p.communicate(timeout=115 if server else 50)
        result = None
        for line in stdout.splitlines():
            if not line.strip().startswith("{"):
                continue
            ev = json.loads(line)
            if ev["type"] == "system" and ev.get("subtype") == "init":
                info["toolCount"] = len(ev.get("tools", []))
                info["catalogOK"] = set(ev.get("tools", [])) == (
                    {"mcp__pg__consult"} if server else set()
                )
            if ev["type"] == "assistant":
                for part in ev["message"]["content"]:
                    if part["type"] == "tool_use":
                        require(
                            server and part["name"] == "mcp__pg__consult",
                            "unexpected Claude tool",
                        )
                        info["tools"].append(part["name"])
            if ev["type"] == "result":
                result = ev
        require(result is not None, "Claude returned no result")
        info["usage"] = {
            k: v
            for k, v in result.get("usage", {}).items()
            if k
            in (
                "input_tokens",
                "output_tokens",
                "cache_read_input_tokens",
                "cache_creation_input_tokens",
            )
        }
        info["reported"] = list(result.get("modelUsage", {}))
        if result.get("is_error"):
            info["errorType"] = [
                s
                for s in (
                    "401",
                    "403",
                    "auth",
                    "rate",
                    "invalid",
                    "model",
                    "limit",
                    "timeout",
                    "connection",
                    "denied",
                )
                if s in str(result.get("result", "")).lower()
            ]
        require(not result.get("is_error") and p.returncode == 0, "Claude failed")
        return result["result"]
    finally:
        if p.poll() is None:
            p.kill()
            p.wait()


def batch_problem():
    return {
        "policy": "商品标价7513分，配送费另计500分不退；退款上限为标价减486分优惠券。",
        "ledger": "三笔不同的退款流水：到账3551分，失败590分，到账3924分。只累计实际到账。",
    }


QUESTION = "核查一笔合成订单是否超额退款。给出上限、实际到账、超额金额，全部用整数分。按角色标注证据编号原文。用三行简短答复。"


def generate(root):
    schema = load(Path(__file__).resolve().parent.parent / "bundle.schema.json")
    request = (
        "生成 Peregrine 0.1 的一个 JSON 对象，仅输出 JSON。创建负责需求和测试的两个只读智能体及一个团队。需求给 Pi、测试给 Codex，"
        "两位只接收输入，不用任何工具，模型写 engine-default。让它们独立并行审查退款重试，并把两份结果都送回主对话，允许部分失败。"
        "需求角色只看 requirements 和 patch，测试角色只看 requirements 和 tests。任务、团队、工作流都使用英文短 id。成员版本与定义严格相同。"
        "finish.after 引用两个任务 ID。所有键必须符合以下 JSON Schema："
        + json.dumps(schema, ensure_ascii=False)
    )
    result = invoke(root / "owner", request)
    if "answer" in result:
        try:
            from validate import validate

            bundle = json.loads(
                result.pop("answer").strip().removeprefix("```json").removesuffix("```")
            )
            validate(bundle)
            team, flow = bundle["team"], bundle["workflow"]
            agents = {a["id"]: a for a in bundle["agents"]}
            require(
                len(agents) == len(flow["tasks"]) == len(team["members"]) == 2
                and team["maxParallel"] == 2,
                "member count or parallelism",
            )
            require(
                flow["finish"]["join"] == "all_settled"
                and all(not t["after"] for t in flow["tasks"]),
                "workflow semantics",
            )
            require(
                all(
                    a["access"] == "input_only"
                    and not a["tools"]
                    and a["model"] == "engine-default"
                    for a in agents.values()
                ),
                "agent policy",
            )
            require(
                {agents[t["agent"]]["engine"]: set(t["input"]) for t in flow["tasks"]}
                == {
                    "pi": {"requirements", "patch"},
                    "codex": {"requirements", "tests"},
                },
                "scope mismatch",
            )
            result["draft"] = bundle
        except Exception as e:
            result["rejected"] = type(e).__name__
    return result


def pair(root, roles, questions):
    t0 = time.monotonic()

    def one(r):
        start = round((time.monotonic() - t0) * 1000)
        report = invoke(root / r, questions[r])
        report["start_ms"] = start
        report["end_ms"] = round((time.monotonic() - t0) * 1000)
        return report

    with ThreadPoolExecutor(max_workers=2) as pool:
        pending = {r: pool.submit(one, r) for r in roles}
        finished = {}
        for future in as_completed(pending.values()):
            r = next(r for r, f in pending.items() if f is future)
            finished[r] = future.result()
            save(root / "completed.tmp", finished)
            (root / "completed.tmp").replace(root / "results.json")
        return finished


def draft_test(root, pi_model):
    from validate import validate

    draft = load(Path(__file__).resolve().parent.parent / "generated-review.json")
    validate(draft)
    team = draft["team"]
    wf = draft["workflow"]
    require(
        len(wf["tasks"]) == len(team["members"]) == team["maxParallel"] == 2,
        "wrong workflow",
    )
    data = {
        "requirements": "退款超时最多重试两次。同一请求的所有尝试必须使用同一个幂等键。",
        "patch": "仅超时才重试，最多重试两次，但每次重试都使用新生成的 UUID 作为幂等键。",
        "tests": "当前仅有立即成功、首次超时后成功两例。均核对幂等键不变。",
    }
    tokens = {key: "R-" + secrets.token_hex(6).upper() for key in ("patch", "tests")}
    questions = {}
    for t in wf["tasks"]:
        a = next(a for a in draft["agents"] if a["id"] == t["agent"])
        key = {"pi": "patch", "codex": "tests"}[a["engine"]]
        require(
            set(t["input"]) == {"requirements", key}
            and not t["after"]
            and a["access"] == "input_only"
            and a["tools"] == []
            and a["model"] == "engine-default",
            "unsafe draft",
        )
        require(key not in questions, "duplicate input")
        stage(a["engine"], root / key, pi_model)
        questions[key] = (
            a["instructions"]
            + "\n"
            + t["instructions"]
            + "\n本次只报告一项最重要的问题和依据，80字内，逐字附上材料标记。\n"
            + json.dumps({i: data[i] for i in t["input"]}, ensure_ascii=False)
            + "\n标记 "
            + tokens[key]
        )
    result = pair(root, questions, questions)
    return dict(inputs=data, markers=tokens, workers=result)


def bridge(root):
    case = load(root / "case.json")
    available = case["available"]
    catalog = {
        "policy": "知道退款上限的计价规则与原始数据",
        "ledger": "知道支付流水及到账状态",
        "copy": "只知道按钮颜色和标题",
    }
    tool = dict(
        name="consult",
        description="Consult chosen expert(s) concurrently and return their evidence. "
        + json.dumps({k: catalog[k] for k in available}, ensure_ascii=False)
        + ". Submit one batch. One use only.",
        inputSchema=dict(
            type="object",
            properties=dict(
                roles=dict(
                    type="array",
                    items=dict(type="string", enum=available),
                    minItems=1,
                    maxItems=min(len(available), 2),
                    uniqueItems=True,
                )
            ),
            required=["roles"],
            additionalProperties=False,
        ),
    )
    for line in sys.stdin:
        v = json.loads(line)
        if "id" not in v:
            continue
        m = v["method"]
        if m == "initialize":
            out = dict(
                protocolVersion=v["params"]["protocolVersion"],
                capabilities={"tools": {}},
                serverInfo=dict(name="pg_lab", version="1"),
            )
        elif m == "tools/list":
            out = {"tools": [tool]}
            if case.get("record_catalog"):
                (root / "listed").touch()
        elif m == "tools/call":
            par = v["params"]
            a = par.get("arguments", {})
            roles = a.get("roles", [])
            if (
                par.get("name") != "consult"
                or set(a) != {"roles"}
                or not isinstance(roles, list)
                or not 1 <= len(roles) <= 2
                or not all(r in available for r in roles)
                or len(roles) != len(set(roles))
            ):
                out = dict(
                    isError=True, content=[dict(type="text", text="role denied")]
                )
            else:
                try:
                    with (root / "claimed").open("x") as f:
                        f.write("1")
                except FileExistsError:
                    out = dict(
                        isError=True,
                        content=[dict(type="text", text="already submitted")],
                    )
                else:
                    questions = {
                        r: "独立核算自己的数据，返回算式、结论和证据编号原文，不用工具，50字内。"
                        + case["facts"][r]
                        for r in roles
                    }
                    workers = pair(root, roles, questions)
                    out = dict(
                        content=[
                            dict(
                                type="text",
                                text=json.dumps(
                                    {
                                        r: w.get("answer", "unavailable")
                                        for r, w in workers.items()
                                    },
                                    ensure_ascii=False,
                                ),
                            )
                        ]
                    )
        else:
            out = {}
        send(sys.stdout, dict(jsonrpc="2.0", id=v["id"], result=out))


def run(case, root, pi_model):
    if case == "draft":
        return draft_test(root, pi_model)
    leader = "codex" if case in ("compare", "generate") else case.split("-")[0]
    child = case.split("-")[1] if "-" in case else "codex"
    stage(leader, root / "owner", pi_model)
    if case == "generate":
        return generate(root)
    mixed = case == "compare"
    routes = (
        {"policy": "pi", "ledger": "claude", "copy": "pi"}
        if mixed
        else {"policy": child, "copy": child}
    )
    for r, engine in routes.items():
        stage(engine, root / r, pi_model)
    facts = dict(**batch_problem(), copy="按钮为蓝色。")
    facts = {
        r: facts[r] + " 证据编号 E-" + secrets.token_hex(5).upper() for r in routes
    }
    save(root / "case.json", dict(available=list(routes), facts=facts))
    result = {"facts": facts}
    if mixed:
        stage("codex", root / "solo", pi_model)
        result["solo"] = invoke(
            root / "solo",
            QUESTION
            + "可用信息如下。"
            + json.dumps(
                {r: facts[r] for r in ("policy", "ledger")}, ensure_ascii=False
            ),
        )
    prompt = (
        QUESTION
        if mixed
        else "根据计价规则核定退款上限是多少分，引用原始证据编号。仅回答金额和证据编号。"
    )
    prompt += "这是隔离实验，所需数据只有专家持有。用 consult 工具从目录选择所需专家，一次提交，等待后仅依据返回的材料答复。"
    server = dict(
        command=sys.executable,
        args=["-B", str(Path(__file__).resolve()), "server", str(root)],
    )
    result["leader"] = invoke(root / "owner", prompt, server)
    if (root / "results.json").exists():
        result["workers"] = load(root / "results.json")
    return result


if __name__ == "__main__":
    os.umask(0o077)
    if len(sys.argv) == 3 and sys.argv[1] == "server":
        bridge(Path(sys.argv[2]))
    else:
        parser = argparse.ArgumentParser()
        parser.add_argument("--live", action="store_true", required=True)
        parser.add_argument(
            "case",
            choices=[
                "generate",
                "compare",
                "pi",
                "claude",
                "draft",
                "pi-claude",
                "claude-pi",
            ],
        )
        parser.add_argument("--pi-model", default="workbuddy/deepseek-v4.1-flash")
        args = parser.parse_args()
        with TemporaryDirectory(prefix="pg-routes-") as d:
            print(
                json.dumps(
                    run(args.case, Path(d).resolve(), args.pi_model),
                    ensure_ascii=False,
                    indent=2,
                )
            )
