"""Exercise Git worktree coordination on synthetic data only. No repository arguments."""
import json
import os
import subprocess
import sys
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
from hashlib import sha256
from pathlib import Path
from tempfile import TemporaryDirectory
from threading import Barrier

# The queue budget is shared. No branch may individually or jointly exceed it.
PROGRAM = """from left import slots as left
from right import slots as right
print(left + right)
raise SystemExit(int(left + right > 10))
"""
SCOPE = ("left.py", "right.py", "test_budget.py", "report.txt")


def require(ok, message):
    if not ok:
        raise RuntimeError(message)


class Lab:
    def __init__(self, root):
        self.root = root
        self.repo = root / "fixture"
        self.repo.mkdir()
        self.env = {
            "PATH": os.defpath,
            "HOME": str(root),
            "TMPDIR": str(root),
            "GIT_CEILING_DIRECTORIES": str(root),
            "GIT_CONFIG_GLOBAL": os.devnull,
            "GIT_CONFIG_NOSYSTEM": "1",
            "LC_ALL": "C",
        }
        self.git(self.repo, "init", "-q", "-b", "main")
        for name in ("left.py", "right.py"):
            (self.repo / name).write_text("slots = 4\n")
        (self.repo / "test_budget.py").write_text(PROGRAM)
        (self.repo / "notes.txt").write_text("committed\n")
        self.git(self.repo, "add", ".")
        self.git(self.repo, "-c", "user.name=Fixture", "-c", "user.email=local@example.invalid",
                 "commit", "-qm", "synthetic baseline")
        self.base = self.git(self.repo, "rev-parse", "HEAD").strip().decode()
        self.origin = self.snapshot(self.repo)
        # Simulate simultaneous staged, unstaged and untracked user data.
        (self.repo / "notes.txt").write_text("staged\n")
        self.git(self.repo, "add", "notes.txt")
        (self.repo / "notes.txt").write_text("unstaged\n")
        (self.repo / "draft.txt").write_text("untracked\n")

    def git(self, cwd, *args, data=None, must_fail=False):
        require(cwd.resolve().parent == self.root, "outside temporary workspace")
        proc = subprocess.run(["git", *args], cwd=cwd, env=self.env, input=data,
                              capture_output=True, timeout=20)
        if must_fail:
            require(proc.returncode == 1 and b"patch does not apply" in proc.stderr,
                    "expected a patch conflict")
        else:
            proc.check_returncode()
        return proc.stdout

    @contextmanager
    def checkout(self, label):
        dest = self.root / label
        self.git(self.repo, "worktree", "add", "--quiet", "--detach", str(dest), self.base)
        try:
            require(self.git(dest, "rev-parse", "HEAD").strip().decode() == self.base,
                    "checkout does not match baseline")
            require((dest / "notes.txt").read_text() == "committed\n"
                    and not (dest / "draft.txt").exists(), "unexpected local inputs")
            yield dest
        finally:
            # Only discard this script's own detached, synthetic worker or test checkout.
            self.git(self.repo, "worktree", "remove", "--force", str(dest))

    def snapshot(self, cwd, names=SCOPE):
        def read(name):
            p = cwd / name
            if p.is_symlink():
                return ("symlink", os.readlink(p))
            if not p.exists():
                return ("absent",)
            return ("regular", p.stat().st_mode, sha256(p.read_bytes()).hexdigest())

        return (self.git(cwd, "rev-parse", "HEAD"),
                self.git(cwd, "ls-files", "--stage", "-z", "--", *names),
                tuple(read(path) for path in names))

    def local_data(self):
        return (self.snapshot(self.repo, ("draft.txt", "notes.txt")),
                self.git(self.repo, "status", "--porcelain=v1", "-z", "--",
                         "notes.txt", "draft.txt"))

    def test(self, cwd, total):
        result = subprocess.run([sys.executable, "-B", "-S", "-E", "test_budget.py"],
                                cwd=cwd, env=self.env, capture_output=True, timeout=10)
        require(result.stdout == f"{total}\n".encode() and not result.stderr,
                "fixture output mismatch")
        require(result.returncode == int(total > 10), "budget test outcome mismatch")

    def pair(self, mode):
        rendezvous = Barrier(2, timeout=12)

        def worker(cwd, path, slots, add_report):
            (cwd / path).write_text(f"slots = {slots}\n")
            if add_report:
                (cwd / "report.txt").write_text("generated\n")
            # Both workers must be active before either may produce a patch.
            rendezvous.wait()
            self.test(cwd, 4 + slots)
            self.git(cwd, "add", ".")
            return self.git(cwd, "diff", "--cached", "--binary", self.base)

        with self.checkout("one") as a, self.checkout("two") as b:
            with ThreadPoolExecutor(max_workers=2) as pool:
                first = pool.submit(worker, a, "left.py", 6 if mode == "budget" else 5, False)
                second = pool.submit(worker, b, "left.py" if mode == "line" else "right.py",
                                     5 if mode == "clean" else 6, mode == "clean")
                patches = (first.result(), second.result())
        with self.checkout("candidate") as candidate:
            self.git(candidate, "apply", "--index", "-", data=patches[0])
            if mode == "line":
                prior = self.snapshot(candidate)
                self.git(candidate, "apply", "--check", "--index", "-",
                         data=patches[1], must_fail=True)
                require(self.snapshot(candidate) == prior, "conflict changed candidate")
                return None
            self.git(candidate, "apply", "--index", "-", data=patches[1])
            self.test(candidate, 12 if mode == "budget" else 10)
            if mode == "budget":
                return None
            return self.git(candidate, "diff", "--cached", "--binary", self.base)

    def apply_if_current(self, dest, previous, patch, digest):
        if sha256(patch).digest() != digest:
            return "changed-patch"
        if previous != self.origin:
            return "preexisting-drift"
        if previous != self.snapshot(dest):
            return "changed-target"
        self.git(dest, "apply", "--check", "-", data=patch)
        if previous != self.snapshot(dest):
            return "changed-target"
        # In this fixture the target is single-writer. Git offers no transaction
        # across the snapshot and an unrelated editor's concurrent filesystem IO.
        self.git(dest, "apply", "-", data=patch)
        return "applied"

    def run(self):
        local = self.local_data()
        start = self.snapshot(self.repo)
        self.test(self.repo, 8)
        for mode in ("line", "budget"):
            require(self.pair(mode) is None, "unsafe candidate escaped")
            require(self.snapshot(self.repo) == start, "target unexpectedly changed")
        patch = self.pair("clean")
        digest = sha256(patch).digest()
        statuses = {}
        for case in ("unstaged", "index-only", "new-file", "symlink", "patch", "dirty-start"):
            with self.checkout("delivery") as dest:
                target = dest / "left.py"
                approved = self.snapshot(dest)
                candidate = patch
                if case == "unstaged":
                    target.write_text("slots = 3\n")
                elif case in ("index-only", "dirty-start"):
                    target.write_text("slots = 3\n")
                    self.git(dest, "add", "left.py")
                    target.write_text("slots = 4\n")
                    if case == "dirty-start":
                        approved = self.snapshot(dest)
                elif case == "new-file":
                    (dest / "report.txt").write_text("created by someone else\n")
                elif case == "symlink":
                    target.unlink()
                    target.symlink_to("right.py")
                else:
                    candidate = patch.replace(b"+slots = 5", b"+slots = 8")
                before = self.snapshot(dest)
                statuses[case] = self.apply_if_current(dest, approved, candidate, digest)
                expected = {"patch": "changed-patch", "dirty-start": "preexisting-drift"}.get(
                    case, "changed-target"
                )
                require(statuses[case] == expected and before == self.snapshot(dest),
                        f"drift case failed: {case}")
        require(self.local_data() == local, "local changes lost before delivery")
        index = self.git(self.repo, "ls-files", "--stage", "-z")
        require(self.apply_if_current(self.repo, start, patch, digest) == "applied",
                "clean candidate blocked")
        self.test(self.repo, 10)
        for path in ("left.py", "right.py"):
            require((self.repo / path).read_text() == "slots = 5\n", "wrong final content")
        require((self.repo / "report.txt").read_text() == "generated\n", "new file missing")
        require(self.local_data() == local, "unrelated changes overwritten")
        require(index == self.git(self.repo, "ls-files", "--stage", "-z"), "index changed")
        require(self.git(self.repo, "worktree", "list", "--porcelain").count(b"worktree ") == 1,
                "linked checkout not removed")
        return {"branch_tests": 6, "combined": {"clean": 10, "budget_rejected": 12,
                "line_conflict_blocked": True}, "guards": statuses,
                "dirty_data_preserved": True, "linked_worktrees_left": 0}


if __name__ == "__main__":
    require(len(sys.argv) == 1, "no project paths or arguments accepted")
    with TemporaryDirectory(prefix="pg-worktree-") as temp:
        root = Path(temp).resolve()
        evidence = Lab(root).run()
    require(not root.exists(), "temporary repository left behind")
    print(json.dumps(evidence, sort_keys=True))
