"""Narrow example transport. Accept only the pinned, synthetic review inputs."""
import json
import os
from pathlib import Path
import re
import sys
import tempfile

docs = Path(__file__).resolve().parents[3] / "docs/multi-agent"
sys.path.insert(0, str(docs / "lab"))
from pi_gate import PI_MODEL, check, test

class Monitor:
    def __init__(self, req):
        plan = json.loads((docs / "generated-review.json").read_text())
        item = req["inputs"]
        match = re.fullmatch(
            r"只有超时才重试，最多重试两次，每次重试都生成新 UUID 作为幂等键。证据编号 (R-[a-f0-9]{12})",
            item.get("patch", ""),
        )
        check(
            match and set(item) == {"requirements", "patch"}
            and item["requirements"] == "退款超时最多重试两次，同一笔退款每次尝试必须复用同一幂等键。"
            and req["agent"] == plan["agents"][0]["instructions"]
            and req["task"] == plan["workflow"]["tasks"][0]["instructions"]
            and req["model"] == PI_MODEL,
            "unexpected synthetic request",
        )
        self.prompt = "\n".join([
            req["agent"], req["task"], json.dumps(item, ensure_ascii=False),
            "用一句中文指出最重要的重试幂等性问题，使用“重试”和“幂等”两词，附证据编号原文。"
        ])
        self.reply = "重试时幂等键变化，存在重复退款风险。" + match.group(1)
        self.events = []

    def observe(self, event, proc):
        kind = event["type"]
        if kind in ("response", "agent_settled"):
            self.events.append(event)
        elif kind == "agent_end":
            message = event["messages"][-1]
            # Discard provider reasoning, request ids, paths and headers.
            visible = [dict(type="text", text=b["text"]) for b in message["content"] if b["type"] == "text"]
            fields = {k: message[k] for k in ("role", "model", "stopReason")}
            self.events.append(dict(type=kind, messages=[dict(**fields, content=visible)]))
        return kind == "agent_settled"

    def finish(self, last):
        check(last["stopReason"] == "stop", "unconfirmed Pi completion")


if __name__ == "__main__":
    os.umask(0o077)
    check(sys.platform == "darwin" and sys.argv[1:] in ([], ["--live"]), "invalid invocation")
    monitor = Monitor(json.load(sys.stdin))
    with tempfile.TemporaryDirectory(prefix="pg-rust-pi-") as folder:
        log = test(Path(folder).resolve(), "--live" in sys.argv, monitor)
    check(log["exact_request"] and not log["tools"], "invalid relay trace")
    print(json.dumps(dict(requests=log["requests"], forwarded=log["forwarded"], events=monitor.events)))
