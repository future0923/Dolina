#!/usr/bin/env python3
"""Repeat the macOS containment probes used by the B0 design.

The script creates every fixture in a temporary directory. It does not read
user repositories, call a model, or start the desktop app. Exit status is 0
only when every required probe behaves as expected.

Usage:
    python3 docs/multi-agent/lab/sandbox_probe.py [--json]
"""

from __future__ import annotations

import json
import os
import shutil
import socket
import subprocess
import sys
import tempfile
from pathlib import Path


class ProbeFailure(Exception):
    pass


def run(args: list[str], *, cwd: Path | None = None, env: dict[str, str] | None = None,
        check: bool = False, timeout: float = 30) -> subprocess.CompletedProcess[str]:
    result = subprocess.run(
        args, cwd=cwd, env=env, capture_output=True, text=True, timeout=timeout
    )
    if check and result.returncode != 0:
        raise ProbeFailure(
            f"{' '.join(args)} failed ({result.returncode}): "
            f"{(result.stderr or result.stdout).strip()[:400]}"
        )
    return result


def profile(root: Path, *, writes: list[Path], reads_denied: list[Path] | None = None,
            network: str | None = None) -> Path:
    lines = [
        "(version 1)",
        "(deny default)",
        "(allow process*)",
        "(allow sysctl-read)",
        "(allow file-read*)",
    ]
    for path in reads_denied or []:
        lines.append(f'(deny file-read* (subpath "{path}"))')
    for path in writes:
        lines.append(f'(allow file-write* (subpath "{path}"))')
    lines.append('(allow file-write* (subpath "/dev"))')
    if network:
        lines.append(network)
    path = root / "probe.sb"
    path.write_text("\n".join(lines) + "\n")
    return path


def sandbox(policy: Path, argv: list[str], *, cwd: Path | None = None,
            env: dict[str, str] | None = None) -> subprocess.CompletedProcess[str]:
    return run(["sandbox-exec", "-f", str(policy), *argv], cwd=cwd, env=env)


def git(cwd: Path, *args: str, env: dict[str, str] | None = None,
        check: bool = True) -> subprocess.CompletedProcess[str]:
    return run(["git", *args], cwd=cwd, env=env, check=check)


def repo_fixture(root: Path) -> Path:
    repo = root / "repo"
    repo.mkdir()
    git(repo, "init", "-q")
    git(repo, "config", "user.name", "Probe")
    git(repo, "config", "user.email", "probe@example.invalid")
    (repo / "a.txt").write_text("one\n")
    git(repo, "add", "a.txt")
    git(repo, "commit", "-qm", "base")
    return repo


def object_dir(repo: Path) -> Path:
    common = git(repo, "rev-parse", "--git-common-dir").stdout.strip()
    path = Path(common)
    if not path.is_absolute():
        path = repo / path
    return (path / "objects").resolve()


def snapshot(repo: Path, objects: Path) -> str:
    index = objects.parent / f"index-{os.getpid()}-{repo.name}"
    env = os.environ.copy()
    env.update({
        "GIT_OBJECT_DIRECTORY": str(objects / "dolina"),
        "GIT_ALTERNATE_OBJECT_DIRECTORIES": str(object_dir(repo)),
        "GIT_INDEX_FILE": str(index),
    })
    (objects / "dolina").mkdir(exist_ok=True)
    git(repo, "read-tree", "HEAD", env=env)
    git(repo, "add", "-A", env=env)
    tree = git(repo, "write-tree", env=env).stdout.strip()
    index.unlink(missing_ok=True)
    return tree


def tree_diff(repo: Path, objects: Path, before: str, after: str) -> str:
    env = os.environ.copy()
    env["GIT_OBJECT_DIRECTORY"] = str(objects / "dolina")
    env["GIT_ALTERNATE_OBJECT_DIRECTORIES"] = str(object_dir(repo))
    return git(repo, "diff", "--no-ext-diff", "--no-color",
               "--no-renames", "--stat", before, after, env=env).stdout


def main() -> int:
    if sys.platform != "darwin":
        print("sandbox probe requires macOS", file=sys.stderr)
        return 2
    if shutil.which("sandbox-exec") is None:
        print("sandbox-exec is not available", file=sys.stderr)
        return 2

    results: list[dict[str, object]] = []

    def record(name: str, ok: bool, detail: str) -> None:
        results.append({"probe": name, "ok": ok, "detail": detail})
        if not ok:
            raise ProbeFailure(f"{name}: {detail}")

    with tempfile.TemporaryDirectory(prefix="dolina-sandbox-") as temp:
        root = Path(temp).resolve()
        allowed = root / "allowed"
        outside = root / "outside"
        allowed.mkdir()
        outside.mkdir()
        (outside / "secret.txt").write_text("keep\n")
        policy = profile(root, writes=[allowed])
        tmp_env = os.environ | {"TMPDIR": str(root)}

        result = sandbox(policy, ["/bin/sh", "-c",
                                  f"echo ok > {allowed}/a.txt"], env=tmp_env)
        record("write-allowed", result.returncode == 0 and (allowed / "a.txt").read_text() == "ok\n",
               "inside the work directory")

        result = sandbox(policy, ["/bin/sh", "-c",
                                  f"echo bad > {outside}/secret.txt"], env=tmp_env)
        record("write-outside", result.returncode != 0
               and (outside / "secret.txt").read_text() == "keep\n",
               (result.stderr or result.stdout).strip()[:200])

        result = sandbox(policy, ["/bin/sh", "-c",
                                  f"python3 -c \"open('{outside}/child.txt','w').write('x')\""],
                         env=tmp_env)
        record("child-write", result.returncode != 0 and not (outside / "child.txt").exists(),
               "a child process inherits the policy")

        result = sandbox(policy, ["/bin/sh", "-c",
                                  f"ln -s {outside} {allowed}/link && echo bad > {allowed}/link/secret.txt"],
                         env=tmp_env)
        record("symlink-escape", result.returncode != 0
               and (outside / "secret.txt").read_text() == "keep\n", "resolved path is checked")

        result = sandbox(policy, ["/bin/sh", "-c",
                                  f"ln {outside}/secret.txt {allowed}/hard && echo bad > {allowed}/hard"],
                         env=tmp_env)
        record("hardlink-escape", result.returncode != 0
               and (outside / "secret.txt").read_text() == "keep\n", "link creation is denied")

        secret = root / "secret"
        secret.mkdir()
        (secret / "key.txt").write_text("topsecret\n")
        read_policy = profile(root, writes=[allowed], reads_denied=[secret])
        result = sandbox(read_policy, ["/bin/sh", "-c", f"cat {secret}/key.txt"], env=tmp_env)
        record("read-denied", result.returncode != 0, "a denied subtree is unreadable")

        listener = socket.socket()
        listener.bind(("127.0.0.1", 0))
        listener.listen(1)
        port = listener.getsockname()[1]
        free = socket.socket()
        free.bind(("127.0.0.1", 0))
        blocked_port = free.getsockname()[1]
        free.close()
        net_policy = profile(root, writes=[allowed],
                             network=f'(allow network-outbound (remote tcp "*:{port}"))')
        probe = (
            "import socket,sys\n"
            f"ports=({port},{blocked_port})\n"
            "for p in ports:\n"
            " try:\n"
            "  s=socket.create_connection(('127.0.0.1',p),timeout=2); print(p,'ok'); s.close()\n"
            " except Exception as e: print(p,type(e).__name__)\n"
        )
        result = sandbox(net_policy, ["/usr/bin/python3", "-c", probe], env=tmp_env)
        record("network-port-filter",
               f"{port} ok" in result.stdout and f"{blocked_port} PermissionError" in result.stdout,
               result.stdout.strip().replace("\n", " / ")[:200])
        listener.close()

        domain = profile(root, writes=[allowed],
                          network='(allow network-outbound (remote tcp "api.openai.com:443"))')
        result = sandbox(domain, ["/usr/bin/true"], env=tmp_env)
        record("network-domain-rejected", result.returncode != 0,
               "sandbox profiles take IP and port, not host names")

        repo = repo_fixture(root)
        worktree = root / "linked"
        git(repo, "worktree", "add", "-q", "--detach", str(worktree), "HEAD")
        wt_policy = profile(root, writes=[worktree])
        (worktree / "b.txt").write_text("b\n")
        result = sandbox(wt_policy, ["git", "-C", str(worktree), "add", "b.txt"], env=tmp_env)
        record("worktree-git-denied", result.returncode != 0 and "index.lock" in result.stderr,
               "a linked worktree writes its index under the source .git")

        clone = root / "clone"
        run(["cp", "-cR", str(repo), str(clone)], check=True)
        clone_policy = profile(root, writes=[clone])
        (clone / "b.txt").write_text("b\n")
        result = sandbox(clone_policy, ["/bin/sh", "-c",
                                        "git add b.txt && git -c user.name=Probe "
                                        "-c user.email=probe@example.invalid commit -qm work"],
                         cwd=clone, env=tmp_env)
        source_head = git(repo, "rev-parse", "HEAD").stdout.strip()
        clone_head = git(clone, "rev-parse", "HEAD").stdout.strip()
        record("clone-git-works",
               result.returncode == 0 and source_head != clone_head
               and (repo / "b.txt").exists() is False,
               "a copy-on-write clone keeps Git writable and the source unchanged")

        before_head = git(repo, "rev-parse", "HEAD").stdout.strip()
        before_index = (repo / ".git" / "index").read_bytes()
        before_objects = git(repo, "count-objects", "-v").stdout
        objects = root / "snapshot-objects"
        objects.mkdir()
        first = snapshot(repo, objects)
        (repo / "a.txt").write_text("two\n")
        (repo / "c.txt").write_text("new\n")
        second = snapshot(repo, objects)
        stat = tree_diff(repo, objects, first, second)
        after_objects = git(repo, "count-objects", "-v").stdout
        record("snapshot-zero-write",
               "a.txt" in stat and "c.txt" in stat and before_objects == after_objects
               and before_index == (repo / ".git" / "index").read_bytes()
               and git(repo, "rev-parse", "HEAD").stdout.strip() == before_head,
               "tree snapshots live in a private object directory")

    for item in results:
        print(f"{'ok' if item['ok'] else 'FAIL':4}  {item['probe']:24}  {item['detail']}")
    if "--json" in sys.argv:
        print(json.dumps(results, ensure_ascii=False, indent=2))
    return 0


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except ProbeFailure as error:
        print(f"FAIL  {error}", file=sys.stderr)
        raise SystemExit(1)
