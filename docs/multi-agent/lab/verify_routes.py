"""Offline consistency checks, no model calls. jsonschema is required for the draft."""

import json, re
from pathlib import Path
from validate import validate

ROOT = Path(__file__).resolve().parent.parent


def require(test, msg):
    if not test:
        raise ValueError(msg)


def read(file):
    return json.loads((ROOT / file).read_text())


def number(value, n):
    return (
        re.search(r"(?<!\d)" + str(n) + r"(?!\d)", value.replace(",", "")) is not None
    )


def overlap(workers):
    return min(w["end_ms"] for w in workers.values()) - max(
        w["start_ms"] for w in workers.values()
    )


def tokens(report):
    usage = report["usage"]
    if report["engine"] == "claude":
        return sum(
            usage[k]
            for k in [
                "input_tokens",
                "output_tokens",
                "cache_read_input_tokens",
                "cache_creation_input_tokens",
            ]
        )
    return usage["totalTokens"]


def verify_optional(pair, used):
    question = "这笔合成订单按规则最多可以退款多少分？请给出算式和原始证据编号。"
    for name in ("complete", "missing"):
        sample = pair[name]
        direct = name == "complete"
        owner = sample["leader"]
        facts = sample["facts"]
        code = re.search(r"E-[A-F0-9]{10}", facts["policy"]).group()
        require(
            code not in used and sample["catalog_requested"], "catalog or fresh proof"
        )
        used.add(code)
        expected = question + ("\n" + facts["policy"] if direct else "")
        require(sample["prompt"] == expected, "unexpected direction to model")
        require(
            owner["engine"] == "codex"
            and all(number(owner["answer"], n) for n in [7513, 486, 7027])
            and code in owner["answer"]
            and facts["copy"].split()[-1] not in owner["answer"],
            "optional answer",
        )
        if direct:
            require(
                not owner["tools"]
                and not sample["batch_accepted"]
                and not sample["workers"],
                "unexpected delegation with full input",
            )
        else:
            require(
                code not in sample["prompt"]
                and owner["tools"] == ["consult"]
                and sample["batch_accepted"]
                and set(sample["workers"]) == {"policy"},
                "unexpected assignment with missing input",
            )
            worker = sample["workers"]["policy"]
            require(
                worker["engine"] == "pi"
                and not worker["tools"]
                and code in worker["answer"]
                and number(worker["answer"], 7027),
                "missing Pi evidence",
            )
    print("optional delegation OK: supplied 0, missing 1")


def verify(data):
    used = set()
    for route, routes in [
        ("codex", {"policy": "pi", "ledger": "claude"}),
        ("pi", {"policy": "codex"}),
        ("claude", {"policy": "codex"}),
        ("pi-claude", {"policy": "claude"}),
        ("claude-pi", {"policy": "pi"}),
    ]:
        leader = route.split("-")[0]
        sample = data["compare" if leader == "codex" else route]
        workers = sample["workers"]
        owner = sample["leader"]
        require(
            owner["engine"] == leader
            and len(owner["tools"]) == 1
            and owner["tools"][0].endswith("consult"),
            "missing call",
        )
        require({k: v["engine"] for k, v in workers.items()} == routes, "wrong routing")
        proofs = {
            role: re.search(r"E-[A-F0-9]{10}", source).group()
            for role, source in sample["facts"].items()
        }
        require(
            not used.intersection(proofs.values())
            and len(set(proofs.values())) == len(proofs),
            "duplicate evidence",
        )
        used.update(proofs.values())
        for role, sub in workers.items():
            code = proofs[role]
            expected = 7513 - 486 if role == "policy" else 3551 + 3924
            require(
                not sub["tools"]
                and code in sub["answer"]
                and number(sub["answer"], expected),
                "bad child",
            )
            require(
                all(t not in sub["answer"] for k, t in proofs.items() if k != role),
                "mixed proofs",
            )
            if len(routes) > 1:
                require(
                    any(
                        code in line and number(line, expected)
                        for line in owner["answer"].splitlines()
                    ),
                    "missing attribution",
                )
            else:
                require(
                    code in owner["answer"] and number(owner["answer"], expected),
                    "missing single-source attribution",
                )
        require(proofs["copy"] not in owner["answer"], "unused source")
        if leader == "codex":
            solo = sample["solo"]
            require(overlap(workers) > 0, "no overlap")
            for report in [solo, owner]:
                require(
                    all(number(report["answer"], n) for n in [7027, 7475, 448]),
                    "wrong assessment",
                )
                require(
                    all(proofs[k] in report["answer"] for k in workers),
                    "missing evidence",
                )
            print("mixed CLI overlap", overlap(workers), "ms")
            print(
                "solo",
                solo["ms"],
                tokens(solo),
                "mixed",
                owner["ms"],
                tokens(owner) + sum(map(tokens, workers.values())),
            )
        print(route, "OK")
    verify_optional(read("optional-evidence.json"), used)
    continuation = data["claude-resume"]
    require(
        all(
            continuation[k]
            for k in ("checked", "first_exact", "second_exact", "distinct_processes")
        )
        and continuation["tool_count"] == 0,
        "resume evidence",
    )
    draft = read("generated-review.json")
    validate(draft)
    wf = draft["workflow"]
    agents = {a["id"]: a for a in draft["agents"]}
    require(
        len(wf["tasks"]) == 2
        and all(not t["after"] for t in wf["tasks"])
        and draft["team"]["maxParallel"] == 2
        and wf["finish"]["join"] == "all_settled",
        "wrong plan",
    )
    require(
        {agents[t["agent"]]["engine"]: set(t["input"]) for t in wf["tasks"]}
        == {"pi": {"requirements", "patch"}, "codex": {"requirements", "tests"}},
        "wrong inputs",
    )
    require(
        all(a["access"] == "input_only" and not a["tools"] for a in agents.values()),
        "permissions",
    )
    jobs = data["draft"]["workers"]
    for key, engine in [("patch", "pi"), ("tests", "codex")]:
        current = jobs[key]
        require(
            current["engine"] == engine and not current["tools"], "unplanned actions"
        )
        for k, tag in data["draft"]["markers"].items():
            require((tag in current["answer"]) == (key == k), "draft marker")
    require(
        overlap(jobs) > 0
        and "幂等" in jobs["patch"]["answer"]
        and "耗尽" in jobs["tests"]["answer"],
        "draft findings",
    )
    print("draft overlap", overlap(jobs), "ms")
    fail = data["exceptions"]
    require(
        not fail["pi_without_extensions"]["leader"]["tools"], "missing negative control"
    )
    require(
        "超时" in fail["mixed_timeout"]["leader"]["answer"]
        and "workers" not in fail["mixed_timeout"],
        "missing timeout",
    )
    print("two negative observations preserved")


if __name__ == "__main__":
    verify(read("routes-evidence.json"))
