"""Replay two recorded branch results, forward typed fields to an optional live reviewer."""

import argparse, json, os, re, tempfile
from pathlib import Path
import coordination_probe as graph
from routes_probe import invoke, stage, require

ROOT = Path(__file__).resolve().parent.parent


def recorded_fields():
    evidence = json.loads((ROOT / "routes-evidence.json").read_text())["compare"]
    values = {}
    for role, k, expected in (
        ("policy", "limit", 7513 - 486),
        ("ledger", "received", 3551 + 3924),
    ):
        answer = evidence["workers"][role]["answer"]
        proof = re.search(r"E-[A-F0-9]{10}", evidence["facts"][role]).group()
        require(
            proof in answer and proof in evidence["leader"]["answer"], "source missing"
        )
        # Only the known numeric fields in this specific synthetic case are admissible.
        m = re.search(r"(?<!\d)" + str(expected) + r"(?!\d)", answer)
        require(m, "amount not verified")
        values[k] = int(m.group())
    return values


def run(values, review):
    old = graph.ROLES["ledger"]
    graph.ROLES["ledger"] = ("claude", set())
    try:
        h = graph.Host(calls=4, messages=2)
        h.extend(h.owner, "initial", graph.SOURCES)
        a, b = [h.admit(h.owner, n.name) for n in graph.SOURCES]
        h.finish(b, values["received"], "private detail")
        h.finish(a, values["limit"], "private detail")
        if not h.branch(h.owner):
            require(len(h.graph) == 2, "unexpected expansion")
            return {"branch": "none"}
        require(not h.branch(h.owner), "duplicate graph expansion")
        target = h.admit(h.owner, "audit")
        for ch, field in [(b, "received"), (a, "limit")]:
            for _ in range(2):
                h.forward(h.owner, field, ch, target, field)
        mail = h.read(target)
        require(len(mail) == 2 and not h.read(target, after=2), "duplicate message")
        delivered = {field: amount for _, field, amount in mail}
        require(delivered == values, "input mismatch")
        response = review(delivered)
        require(
            response["tools"] == []
            and response["answer"].strip() == str(values["received"] - values["limit"]),
            "wrong result",
        )
        h.finish(target, int(response["answer"]))
        end = h.admit(h.owner, "conclude")
        require(h.read(end) == [], "implicit data permission")
        h.finish(end, 0)
        return dict(
            branch="audit", delivered=delivered, review=response, states=h.status
        )
    finally:
        graph.ROLES["ledger"] = old


if __name__ == "__main__":
    os.umask(0o077)
    parser = argparse.ArgumentParser()
    parser.add_argument("--live", action="store_true")
    args = parser.parse_args()

    def do_review(fields):
        if not args.live:
            return json.loads((ROOT / "review-branch-evidence.json").read_text())[
                "review"
            ]
        with tempfile.TemporaryDirectory(prefix="pg-audit-") as t:
            home = Path(t).resolve() / "review"
            stage("pi", home, "auto/glm-5.3-flash")
            return invoke(
                home,
                "独立复核：received 为到账，limit 为上限。请仅回复超出上限的金额，纯整数，不加单位或其他内容。"
                + json.dumps(fields),
            )

    for amount in (99, 100):
        check = run({"limit": 100, "received": amount}, lambda _: None)
        require(check == {"branch": "none"}, "negative control failed")
    print(json.dumps(run(recorded_fields(), do_review), indent=2, ensure_ascii=False))
