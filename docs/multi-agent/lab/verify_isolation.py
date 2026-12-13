"""Evidence consistency and counterexamples. Offline, no processes or accounts."""

from copy import deepcopy
import json
from pathlib import Path
import checkpoint, codex_interrupt
from pi_gate import negative, check

ROOT = Path(__file__).resolve().parents[1]


def read(stem):
    return json.loads((ROOT / (stem + "-evidence.json")).read_text())


def check_reject(fn, trace, edits):
    for path, value in edits:
        item = deepcopy(trace)
        cursor = item
        for key in path[:-1]:
            cursor = cursor[key]
        cursor[path[-1]] = value
        try:
            fn(item)
        except RuntimeError:
            continue
        raise RuntimeError("corrupt evidence accepted")


def main():
    negative()
    pi = read("pi-boundary")
    check(
        pi["control"]["operations"] == ["ok"] * 4
        and pi["control"]["peer_returned"]
        and pi["control"]["created"],
        "no control",
    )
    a = pi["guarded"]
    check(
        a["operations"] == ["ok"] + ["EPERM"] * 3
        and a["input_returned"]
        and not a["peer_returned"]
        and not a["created"],
        "Pi access",
    )
    check(
        pi["no_tools"]["operations"] == ["tool_absent"] * 4
        and not pi["no_tools"]["tools"]
        and not pi["no_tools"]["created"],
        "Pi catalog",
    )
    check(
        pi["wrong_port"] == dict(blocked="EPERM", allowed_requests=0, other_requests=0),
        "port restriction",
    )
    cx = read("codex-boundary")
    check(
        cx["read_only"]["peer_text_returned"]
        and cx["read_only"]["operation_not_permitted"]
        and not cx["read_only"]["created"],
        "read-only control",
    )
    check(
        cx["no_shell"]["unsupported"] and not cx["no_shell"]["peer_text_returned"],
        "shell check",
    )
    check(
        cx["no_shell_image"]["exact_image_returned"]
        and cx["guarded_allowed"]["exact_image_returned"]
        and not cx["guarded_denied"]["exact_image_returned"]
        and cx["guarded_denied"]["operation_not_permitted"],
        "image control",
    )
    w = read("strict-worker")
    check(
        len(w["strict"]["denied"]) == 9
        and len(w["inheritance"]["denied"]) == 12
        and w["bad-policy"]["policy_rejected"]
        and not w["bad-policy"]["started_probes"],
        "strict worker",
    )
    for k in ["inherited_file_readable", "parent_marker_visible"]:
        check(w["preloaded"][k] and not w["strict"][k], "resource inheritance")
    g = read("pi-gate")
    check(
        g["live"]
        and g["http"] == 200
        and g["forwarded"] == g["accepted"] == g["requests"] == 1
        and g["exact_request"]
        and g["exact_answer"]
        and g["model_roles"] == ["user"]
        and g["tools"] == g["worker_tool_events"] == 0
        and g["worker_config"] == "single_use",
        "gate",
    )
    ck = read("checkpoint")
    check(ck["live"], "expected saved live case")
    checkpoint.verify(ck)
    check_reject(
        checkpoint.verify,
        ck,
        [
            (["attempts", 1, "submitted", 0], ck["items"][0][0]),
            (["items", 0, 3], 2),
            (["items", 9, 2], 0),
            (["attempts", 0, "relay", "forwarded"], 2),
        ],
    )
    cxstop = read("codex-interrupt")
    codex_interrupt.verify(cxstop)
    check_reject(
        codex_interrupt.verify,
        cxstop,
        [
            (["runs", 1, "thread"], "another"),
            (["runs", 2, "on_resume"], {}),
            (["runs", 1, "stop", "terminal"], "completed"),
            (["runs", 2, "complete", "exact"], False),
        ],
    )
    print(
        "PASS: saved boundaries, ticket scope and eight corrupted recovery records rejected"
    )


if __name__ == "__main__":
    main()
