"""Recheck the saved synthetic traces with no CLI, credentials or model calls."""

import json
from pathlib import Path
import re


def check(value):
    if not value:
        raise ValueError("unexpected evidence")


def verify(data):
    expected_order = ["audit", "limit", "static"]
    check([r["case"] for r in data["runs"]] == expected_order)
    ids = set()
    seen = set()
    for run in data["runs"]:
        jobs = run["jobs"]
        check(len(jobs) == len(set(j["job"] for j in jobs)))
        check(run["roles_actual"] == [j["role"] for j in jobs])
        check(run["status"] == "completed" and run["sandbox"] == "readOnly")
        tools = [
            (x["tool"], x["status"])
            for x in run["parent_events"]
            if x["item"] == "mcpToolCall"
        ]
        check(
            tools
            == [
                (x, "completed") for x in ("pg_list_agents", "pg_delegate", "pg_result")
            ]
        )
        check(sorted(run["returned_ids"]) == sorted(j["job"] for j in jobs))
        for a, b, k in [
            ("started", "agent_end", "rpc"),
            ("sent", "last_text", "http"),
            ("first_text", "last_text", "text"),
        ]:
            span = None
            if len(jobs) == 2:
                span = max(
                    0,
                    min(j["relative_ms"][b] for j in jobs)
                    - max(j["relative_ms"][a] for j in jobs),
                )
            check(span == run["overlap_ms"][k])
        if len(jobs) == 2:
            check(run["overlap_ms"]["http"] > 0)
        for job in jobs:
            check(job["job"] not in ids)
            ids.add(job["job"])
            check(
                job["status"] == 200
                and job["requests"] == 1
                and job["stop"] == "stop"
                and job["chunks"] > 0
            )
            check(
                job["scoped_input"]
                and job["proof_ok"]
                and job["model"] == job["rpc_model"]
            )
            t = job["relative_ms"]
            check(
                0
                <= t["started"]
                <= t["sent"]
                <= t["first_text"]
                <= t["last_text"]
                <= t["done"]
                <= t["agent_end"]
                <= run["query_ms"]
            )
            (token,) = re.findall(r"E-[A-F0-9]{12}", job["output"])
            check(
                token not in seen
                and token not in run["prompt"]
                and token not in job["assignment"]
            )
            seen.add(token)
            check(
                any(
                    token in line and job["role"] in line
                    for line in run["answer"].splitlines()
                )
            )
            if job["role"] in run["expected_markers"]:
                check(token == run["expected_markers"][job["role"]])
                check(str(run["expected"][job["role"]]) in job["output"])
        check(all(str(n) in run["answer"] for n in run["expected"].values()))
        exact = set(run["roles_actual"]) == set(run["roles_expected"])
        print(
            run["case"],
            "exact roles" if exact else "EXTRA ROLE",
            run["roles_actual"],
            run["overlap_ms"],
        )
        check(exact == (run["case"] != "limit"))
    print(
        "Evidence consistent:",
        len(ids),
        "distinct job IDs,",
        len(seen),
        "attributed proofs. One over-delegation reproduced in records.",
    )


if __name__ == "__main__":
    verify(
        json.loads(
            (Path(__file__).resolve().parent.parent / "live-evidence.json").read_text()
        )
    )
