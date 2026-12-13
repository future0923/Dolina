"""Two isolated business questions, same optional MCP service. Billable, opt in."""

import argparse, json, os, secrets, sys
from pathlib import Path
from tempfile import TemporaryDirectory
import routes_probe as routes


QUESTION = "这笔合成订单按规则最多可以退款多少分？请给出算式和原始证据编号。"


def ask(root, complete):
    facts = {
        "policy": routes.batch_problem()["policy"],
        "copy": "按钮为蓝色。",
    }
    for role in facts:
        facts[role] += " 证据编号 E-" + secrets.token_hex(5).upper()
        routes.stage("pi", root / role, "workbuddy/deepseek-v4.1-flash")
    routes.stage("codex", root / "owner", "")
    routes.save(
        root / "case.json",
        dict(available=list(facts), facts=facts, record_catalog=True),
    )
    server = dict(
        command=sys.executable,
        args=["-B", str(Path(routes.__file__).resolve()), "server", str(root)],
    )
    prompt = QUESTION + ("\n" + facts["policy"] if complete else "")
    owner = routes.invoke(root / "owner", prompt, server)
    return dict(
        prompt=prompt,
        facts=facts,
        leader=owner,
        catalog_requested=(root / "listed").exists(),
        batch_accepted=(root / "claimed").exists(),
        workers=(
            routes.load(root / "results.json")
            if (root / "results.json").exists()
            else {}
        ),
    )


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--live", action="store_true", required=True)
    args = parser.parse_args()
    os.umask(0o077)
    pair = {}
    for mode in ("complete", "missing"):
        with TemporaryDirectory(prefix="pg-optional-") as d:
            pair[mode] = ask(Path(d).resolve(), mode == "complete")
    print(json.dumps(pair, ensure_ascii=False, indent=2))
