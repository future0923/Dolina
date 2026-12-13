"""Two clean Pi attempts, each with a separate controller. Synthetic, no model by default."""

import argparse, json, os, sqlite3, sys, secrets, multiprocessing
from pathlib import Path
from tempfile import TemporaryDirectory
from pi_gate import test, check
from bridge_probe import send


def save(db, attempt, record, line):
    ident, amount = record
    check(line.strip() == f"{ident}={amount-100}", "unverified record")
    with db:
        check(
            db.execute("select status from attempts where n=?", (attempt,)).fetchone()
            == ("active",),
            "stale writer",
        )
        changed = db.execute(
            "update items set result=?,writer=? where id=? and result is null and amount=?",
            (amount - 100, attempt, ident, amount),
        ).rowcount
        check(changed == 1, "duplicate output")


class Monitor:
    def __init__(self, db, items, n):
        self.db = db
        self.items = items
        self.n = n
        self.prompt = (
            "合成数据，每行是编号和原价（分）。每行减去100分，按顺序逐行输出 编号=减后金额，纯文本，不加空格、单位、标题、空行或代码块。\n"
            + "\n".join(f"{i} {v}" for i, v in items)
        )
        self.reply = "\n".join(f"{i}={v-100}" for i, v in items)
        self.buf = ""
        self.saved = 0
        self.pending = False
        self.ack = False
        self.settled = False
        self.events = []

    def observe(self, e, p):
        t = e["type"]
        if t == "message_update" and not self.pending:
            d = e["assistantMessageEvent"]
            if d["type"] == "text_delta" and d.get("delta"):
                self.buf += d["delta"]
                if self.n == 1:
                    while "\n" in self.buf and self.saved < 2:
                        line, self.buf = self.buf.split("\n", 1)
                        save(self.db, self.n, self.items[self.saved], line)
                        self.saved += 1
                    if self.saved == 2:
                        check(self.items[-1][0] not in self.buf, "too late")
                        self.pending = True
                        self.events.append("two_committed")
                        send(p.stdin, dict(type="abort", id="stop"))
                        self.events.append("abort_sent")
        elif t == "response" and e.get("id") == "stop":
            check(e["success"], "abort rejected")
            self.ack = True
            self.events.append("abort_ack")
        elif t == "agent_settled":
            check(e["aborted"] == (self.n == 1), "settled mismatch")
            self.settled = True
            self.events.append("settled")
        return self.settled and (self.n != 1 or self.ack)

    def finish(self, last):
        if self.n == 1:
            check(
                self.pending and self.ack and last["stopReason"] == "aborted",
                "no confirmed cancel",
            )
        else:
            answer = "".join(
                b["text"] for b in last["content"] if b["type"] == "text"
            ).strip()
            check(
                last["stopReason"] == "stop"
                and answer == self.reply
                and self.buf.strip() == answer,
                "unexpected remaining results",
            )
            for row, line in zip(self.items, answer.splitlines()):
                save(self.db, self.n, row, line)
                self.saved += 1


def controller(root, live, n):
    db = sqlite3.connect(root / "ledger.db")
    try:
        db.execute("begin immediate")
        rows = db.execute("select n,status from attempts order by n").fetchall()
        check(rows == ([] if n == 1 else [(1, "aborted")]), "prior attempt unresolved")
        items = db.execute(
            "select id,amount from items where result is null order by id"
        ).fetchall()
        check(len(items) == (10 if n == 1 else 8), "wrong remaining input")
        db.execute("insert into attempts values(?,'active')", (n,))
        db.commit()
        mon = Monitor(db, items, n)
        check(
            all(
                i not in mon.prompt
                for (i,) in db.execute("select id from items where result is not null")
            ),
            "replayed a completed row",
        )
        folder = root / f"part{n}"
        folder.mkdir()
        info = test(folder, live, mon)
        status = "aborted" if n == 1 else "completed"
        with db:
            db.execute("update attempts set status=? where n=?", (status, n))
        (root / f"{n}.json").write_text(
            json.dumps(
                dict(
                    submitted=[i for i, _ in items],
                    saved=mon.saved,
                    status=status,
                    events=mon.events,
                    relay=info,
                )
            )
        )
    finally:
        db.close()


def run(root, live):
    db = sqlite3.connect(root / "ledger.db")
    db.executescript(
        "create table items(id text primary key,amount integer,result integer,writer integer);create table attempts(n integer primary key,status text);"
    )
    for i in range(10):
        db.execute(
            "insert into items values(?,?,null,null)",
            (
                f"R{i:02d}" + secrets.token_hex(2).upper(),
                2000 + secrets.randbelow(6500),
            ),
        )
    db.commit()
    db.close()
    evidence = dict(live=live, attempts=[])
    for n in (1, 2):
        proc = multiprocessing.get_context("spawn").Process(
            target=controller, args=(root, live, n)
        )
        proc.start()
        proc.join()
        check(proc.exitcode == 0, "controller failed; refusing automatic retry")
        evidence["attempts"].append(json.loads((root / f"{n}.json").read_text()))
    db = sqlite3.connect(root / "ledger.db")
    try:
        rows = db.execute("select * from items order by id").fetchall()
        check(
            len(rows) == 10
            and all(
                y == v - 100 and writer == (1 if idx < 2 else 2)
                for idx, (_, v, y, writer) in enumerate(rows)
            ),
            "incomplete ledger",
        )
        try:
            save(db, 1, rows[0][:2], f"{rows[0][0]}={rows[0][2]}")
        except RuntimeError as err:
            check(str(err) == "stale writer", "wrong failure")
        else:
            raise RuntimeError("stale writer accepted")
        evidence.update(
            stale_refused=True,
            items=rows,
            integrity=db.execute("pragma integrity_check").fetchone()[0],
        )
    finally:
        db.close()
    return evidence


def verify(e):
    items = e["items"]
    check(
        e["integrity"] == "ok"
        and e["stale_refused"]
        and len(items) == len(set(i[0] for i in items)) == 10,
        "ledger integrity",
    )
    check(
        all(
            v - 100 == amount and w == (1 if j < 2 else 2)
            for j, (_, v, amount, w) in enumerate(items)
        ),
        "bad values",
    )
    a, b = e["attempts"]
    check(
        [a["status"], b["status"]] == ["aborted", "completed"]
        and a["saved"] == 2
        and b["saved"] == 8,
        "wrong outcomes",
    )
    check(
        a["submitted"] == [i[0] for i in items]
        and b["submitted"] == a["submitted"][2:],
        "replayed rows",
    )
    for att in [a, b]:
        r = att["relay"]
        check(
            r["live"] == e["live"]
            and r["requests"] == r["accepted"] == 1
            and r["forwarded"] == int(e["live"])
            and r["exact_request"]
            and r["tools"] == 0,
            "wrong request",
        )
        if e["live"]:
            check(r["http"] == 200, "gateway error")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--live",
        action="store_true",
        help="Two billable gateway requests; synthetic input only.",
    )
    args = parser.parse_args()
    check(sys.platform == "darwin", "macOS only")
    os.umask(0o077)
    with TemporaryDirectory(prefix="pg-two-parts-") as d:
        evidence = run(Path(d).resolve(), args.live)
    verify(evidence)
    print(json.dumps(evidence, indent=2))
