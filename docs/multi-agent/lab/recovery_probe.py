"""State-machine counterexamples, not an implementation of Peregrine."""

import os, sqlite3, subprocess, sys, tempfile
from pathlib import Path
from itertools import permutations


def connect(path):
    db = sqlite3.connect(path, isolation_level=None)
    db.execute("pragma synchronous = FULL")
    return db


def child(path, point):
    db = connect(path)
    db.execute("begin immediate")
    db.execute("update work set state='dispatching' where task='b' and state='ready'")
    if point == "before_intent":
        os._exit(21)
    db.commit()
    if point == "before_send":
        os._exit(22)
    # Marker represents an external effect that SQLite cannot roll back.
    with open(str(path) + ".sent", "x") as f:
        f.write("b")
        f.flush()
        os.fsync(f.fileno())
    if point == "after_send":
        os._exit(23)
    db.execute("begin immediate")
    db.execute("update work set state='ok' where task='b'")
    db.execute("insert into delivery values ('b','summary',0)")
    if point == "inside_commit":
        os._exit(24)
    db.commit()
    os._exit(25)


def crash_test(root):
    cases = [
        ("before_intent", "ready", False),
        ("before_send", "dispatching", False),
        ("after_send", "dispatching", True),
        ("inside_commit", "dispatching", True),
        ("after_commit", "ok", True),
    ]
    for n, (point, state, sent) in enumerate(cases, 21):
        path = root / point
        db = connect(path)
        db.executescript(
            """
        create table work(task text primary key, state text);
        create table delivery(task text primary key, body text, ack int);
        insert into work values('a','ok'),('b','ready');
        insert into delivery values('a','first',1);
        """
        )
        db.close()
        p = subprocess.run(
            [sys.executable, str(Path(__file__).resolve()), str(path), point],
            cwd=root,
            timeout=10,
        )
        assert p.returncode == n
        db = connect(path)
        assert db.execute("pragma integrity_check").fetchone() == ("ok",)
        assert db.execute("select task,state from work order by task").fetchall() == [
            ("a", "ok"),
            ("b", state),
        ]
        assert Path(str(path) + ".sent").exists() == sent
        rows = db.execute("select task from delivery where ack=0").fetchall()
        assert rows == ([("b",)] if state == "ok" else [])
        if rows:
            db.execute("create table inbox(task text primary key)")
            for _ in range(2):
                db.execute("insert or ignore into inbox values ('b')")
            assert db.execute("select count(*) from inbox").fetchone() == (1,)
        db.close()
        print(point, state, "external", sent, "pending", rows)


def races():
    for order in permutations(["stop", "result", "stale"]):
        state = "running"
        delivered = 0
        for ev in order:
            if ev == "stale":  # a late result from an older attempt
                continue
            if ev == "stop" and state == "running":
                state = "stopping"
            if ev == "result" and state in ("running", "stopping"):
                delivered += int(state == "running")
                state = "ok" if state == "running" else "late"
        assert (state, delivered) == (
            ("ok", 1) if order.index("result") < order.index("stop") else ("late", 0)
        )
    print("6 serial orders passed (policy model only)")


if __name__ == "__main__":
    if len(sys.argv) == 3:
        child(Path(sys.argv[1]), sys.argv[2])
    else:
        with tempfile.TemporaryDirectory() as t:
            crash_test(Path(t))
        races()
