"""Local-only acceptance of the standalone Rust crate on macOS. No live mode.

Run with an isolated Python 3.9+ containing jsonschema 4.x. Machine-readable
summary on stdout, progress on stderr. Never edits evidence or app settings.
"""
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys

LAB = Path(__file__).resolve().parent
ROOT = LAB.parents[2]
CRATE = ROOT / "crates" / "agent_orchestration"
ENV = dict(os.environ, CARGO_TARGET_DIR=str(ROOT / "target"), PYTHONDONTWRITEBYTECODE="1")
ENV.setdefault("CARGO_BUILD_JOBS", "3")
ENV.pop("PYTHONOPTIMIZE", None)


def run(*args):
    print("+", *map(str, args), file=sys.stderr, flush=True)
    proc = subprocess.run(args, cwd=ROOT, env=ENV, stdout=subprocess.PIPE,
                          stderr=subprocess.STDOUT, text=True, check=False)
    if proc.returncode:
        print(proc.stdout[-3000:], file=sys.stderr)
        raise SystemExit(proc.returncode)
    return proc.stdout


def cargo(command, *args):
    return run("cargo", command, "--offline", "--locked", "--quiet", "-p",
               "agent_orchestration", *args)


def count(*args):
    result = cargo("test", *args)
    amounts = re.findall(r"test result: ok\. (\d+) passed; 0 failed; (\d+) ignored", result)
    assert amounts and sum(int(n) for n, _ in amounts)
    return dict(passed=sum(int(n) for n, _ in amounts), ignored=sum(int(n) for _, n in amounts))


def example(name, *args):
    features = ("--features", "driver-session") if name in ("driver_session", "parent_review") else ()
    return cargo("run", *features, "--example", name, "--", *args)


def document(name, *args):
    value = json.loads(example(name, *args))
    assert not value.get("live") and value.get("provider_requests", 0) == 0
    return value


def main():
    if sys.argv[1:] or sys.platform != "darwin" or not __debug__:
        raise SystemExit("Use macOS with assertions enabled. No arguments accepted.")
    for binary in ["cargo", "git", "python3", "pi", "codex", "claude", "/usr/bin/sandbox-exec"]:
        if not shutil.which(binary):
            raise SystemExit("Missing executable: " + binary)
    run("cargo", "fmt", "-p", "agent_orchestration", "--", "--check")
    cargo("clippy", "--all-targets", "--", "-D", "warnings")
    cargo("clippy", "--all-features", "--all-targets", "--no-deps", "--", "-D", "warnings")
    summary = dict(default=count(), full=count("--all-features", "--", "--include-ignored"),
                   bridge=count("--example", "project_review"))
    assert summary["full"]["ignored"] == 0

    tests = 0
    for suite in ["managed/test_relay.py", "driver_session/test_gateway.py", "claude_review/test_worker.py"]:
        log = run(sys.executable, "-I", "-B", CRATE / "examples" / suite)
        tests += int(re.search(r"Ran (\d+) tests?", log).group(1))
    summary["python"] = tests

    research = run(sys.executable, "-B", LAB / "check_offline.py", "--with-cli")
    assert "20/20 checks passed." in research
    summary["research_suites"] = 20
    for flags, marker in [((), "fix-plan Succeeded"), (("--pass",), "summary Succeeded"),
                          (("--limit",), "fix-plan Exhausted"), (("--reject",), "fix-plan Declined")]:
        assert marker in example("flow_review", *flags)
    for flags, marker in [((), "未选择"), (("--choose-pi",), "选定 Pi"),
                          (("--choose-codex",), "选定 Codex")]:
        assert marker in example("compare_review", *flags)
    assert "loopback /" in example("pi_review")
    assert document("fair_queue")["order"] == ["A", "B", "A", "B"]
    assert document("managed_review")["acknowledged_once"]
    assert document("managed_review", "--interrupt")["interrupted_then_retried"]
    assert document("managed_review", "--revoke")["cancelled"]
    assert document("project_review")["source_unchanged"]
    assert document("driver_session")["queued_resume_before_competitor"]
    assert document("parent_review")["confirmed_once"]
    # The dedicated fake gateway emits its own audited request count.
    assert "confirmed_once" in example("parent_review", "--gateway-fake")

    review = document("claude_review")
    assert review["simultaneous_local_requests"] == 3 and review["retry_new_session"]
    assert review["local_requests"] == {"claude": 2, "pi": 1, "codex": 1}
    assert review["peer_reused"] and review["budget_fixture"]["retry_blocked_until_receipt"]
    stopped = document("claude_review", "--stop-group")
    assert stopped["drained"] and stopped["cancelled"] == 3 and stopped["reports"] == 0
    assert stopped["held_before_receipts_microusd"] == 300 and stopped["final_held_microusd"] == 0
    summary.update(review=review, stop=stopped, upstream_model_calls=0)
    print(json.dumps(summary, ensure_ascii=False, indent=2))


if __name__ == "__main__":
    main()
