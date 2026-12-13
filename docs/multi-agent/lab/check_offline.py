"""Run the independent research checks. Does not request a live model."""
import argparse
from importlib.util import find_spec
from pathlib import Path
import shutil
import subprocess
import sys

LAB = Path(__file__).resolve().parent
BASE = ("validate", "verify_live", "verify_routes", "review_branch", "coordination_probe",
        "recovery_probe", "worktree_probe", "codex_interrupt", "pi_interrupt",
        "claude_interrupt", "verify_isolation")
CLI = ("catalog_probe", "bridge_probe", "mixed_recovery", "role_probe", "strict_worker",
       "codex_boundary", "pi_boundary", "pi_gate", "checkpoint")

if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--with-cli", action="store_true",
                        help="Also run macOS sandbox probes and CLIs against synthetic local endpoints.")
    args = parser.parse_args()
    if not find_spec("jsonschema"):
        parser.error("Install jsonschema 4.x in an isolated Python environment.")
    names = BASE
    if args.with_cli:
        if sys.platform != "darwin":
            parser.error("The role write test expects macOS sandbox results.")
        names += CLI
    for program in (("git", "codex", "pi", "claude", "/usr/bin/clang", "/usr/bin/sandbox-exec") if args.with_cli else ("git",)):
        if not shutil.which(program):
            parser.error(f"{program} is not installed")
    failed = []
    for name in names:
        print(f"\n--- {name} ---", flush=True)
        try:
            subprocess.run([sys.executable, "-B", str(LAB / f"{name}.py")],
                           cwd=LAB.parent, check=True, timeout=120)
        except (subprocess.CalledProcessError, subprocess.TimeoutExpired):
            failed.append(name)
    print(f"\n{len(names)-len(failed)}/{len(names)} checks passed.")
    if failed:
        raise SystemExit("Failed: " + ", ".join(failed))
