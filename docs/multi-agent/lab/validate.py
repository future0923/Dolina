"""Validate the closed research subset and mutation tests. Requires jsonschema 4.x."""

from pathlib import Path
import copy, json
from jsonschema import Draft202012Validator, ValidationError

root = Path(__file__).resolve().parent.parent
schema = json.loads((root / "bundle.schema.json").read_text())
Draft202012Validator.check_schema(schema)
validator = Draft202012Validator(schema)


def require(ok, reason):
    if not ok:
        raise ValueError(reason)


def index(items, key):
    result = {item[key]: item for item in items}
    require(len(result) == len(items), "duplicate id")
    return result


def validate(bundle):
    validator.validate(bundle)
    agents = index(bundle["agents"], "id")
    team = bundle["team"]
    members = index(team["members"], "agent")
    for key, m in members.items():
        require(
            key in agents and agents[key]["revision"] == m["revision"], "agent revision"
        )
    f = bundle["workflow"]
    require(
        (team["id"], team["revision"]) == (f["team"], f["teamRevision"]),
        "team revision",
    )
    nodes = index(f["tasks"], "id")
    require(len(nodes) <= team["maxTasks"], "task budget")
    deps = {k: set(t["after"]) for k, t in nodes.items()}
    for k, t in nodes.items():
        require(t["agent"] in members, "agent not allowed")
        require(t["timeoutSeconds"] <= team["timeoutSeconds"], "deadline")
        require(set(t["input"]) <= set(f["inputs"]), "missing input")
        require(deps[k] <= nodes.keys(), "unknown dependency")
    done = set()
    while done != nodes.keys():
        ready = {k for k in nodes if k not in done and deps[k] <= done}
        require(ready, "cycle")
        done.update(ready)
    leaves = set(nodes) - set().union(*deps.values())
    require(set(f["finish"]["after"]) == leaves, "finish misses leaf")


if __name__ == "__main__":
    good = json.loads((root / "review.json").read_text())
    validate(good)
    seq = copy.deepcopy(good)
    seq["workflow"]["tasks"][1]["after"] = ["spec"]
    seq["workflow"]["finish"]["after"] = ["tests"]
    validate(seq)
    validate(json.loads((root / "three-engine-review.json").read_text()))
    edits = [
        ("agents/0/engine", "unknown"),
        ("agents/0/access", "write"),
        ("agents/0/tools", ["read"]),
        ("agents/1/command", "sh"),
        ("team/members/0/revision", 4),
        ("team/maxTasks", 1),
        ("workflow/teamRevision", 2),
        ("workflow/tasks/0/agent", "outsider"),
        ("workflow/tasks/0/after", ["spec"]),
        ("workflow/tasks/1/after", ["nope"]),
        ("workflow/tasks/1/id", "spec"),
        ("workflow/tasks/0/input", ["unknown"]),
        ("workflow/tasks/1/timeoutSeconds", 900),
        ("workflow/finish/after", ["spec"]),
    ]
    for path, value in edits:
        bad = copy.deepcopy(good)
        node = bad
        parts = path.split("/")
        for p in parts[:-1]:
            node = node[int(p)] if isinstance(node, list) else node[p]
        node[parts[-1]] = value
        try:
            validate(bad)
        except (ValidationError, ValueError):
            continue
        raise AssertionError(path)
    print("PASS: schema, 3 valid graphs,", len(edits), "invalid mutations")
