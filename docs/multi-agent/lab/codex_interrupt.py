"""Live, isolated Codex interruption and explicit new turns. No user sessions."""

import argparse, json, os, secrets, signal, time
from pathlib import Path
from tempfile import TemporaryDirectory
from resume_probe import check, client, configure, digest, send


def focus(turns, target):
    for entry in turns:
        if entry["id"] == target:
            return entry["status"]
    return "not_listed"


class Session:
    def __init__(self, root, model, io, previous):
        self.p, self.receive = io
        self.seq = 0
        self.call(
            "initialize",
            clientInfo=dict(name="pg_interrupt", version="1.0"),
            capabilities=dict(experimentalApi=True),
        )
        send(self.p.stdin, dict(method="initialized"))
        opts = dict(
            cwd=str(root / "empty"),
            model=model,
            sandbox="read-only",
            approvalPolicy="never",
            config={"mcp_servers": {}},
        )
        if previous:
            th = self.call(
                "thread/resume", threadId=previous, excludeTurns=True, **opts
            )
        else:
            th = self.call("thread/start", ephemeral=False, **opts)
        self.tid = th["thread"]["id"]
        check(
            self.tid
            and (not previous or self.tid == previous)
            and th["sandbox"]["type"] == "readOnly"
            and th["model"] == model
            and th["modelProvider"] == "openai",
            "configuration or identity mismatch",
        )

    def request(self, method, **params):
        self.seq += 1
        send(self.p.stdin, dict(id=self.seq, method=method, params=params))
        return self.seq

    def call(self, method, **params):
        req = self.request(method, **params)
        while True:
            e = self.receive()
            if "id" in e:
                check(e.get("id") == req and "result" in e, method + " not accepted")
                return e["result"]
            check(
                e.get("method") not in ("turn/started", "item/agentMessage/delta"),
                "unexpected automatic generation",
            )

    def history(self):
        rows = self.call("thread/turns/list", threadId=self.tid, limit=12)["data"]
        check(len(rows) == len(set(t["id"] for t in rows)), "duplicate turn")
        return rows

    def turn(self, mode, prompt, record):
        t0 = time.monotonic()

        def ms():
            return round((time.monotonic() - t0) * 1000)

        turn = self.call(
            "turn/start",
            threadId=self.tid,
            effort="low",
            input=[dict(type="text", text=prompt)],
        )["turn"]["id"]
        record.update(
            mode=mode,
            turn=digest(turn),
            trace=[],
            text_chars=0,
            delta_count=0,
            completed_text_items=0,
        )
        stop_id = None
        answer = ""
        status = None
        ack = False
        while True:
            ev = self.receive()
            if "id" in ev:
                check(
                    stop_id and ev["id"] == stop_id and "result" in ev,
                    "unexpected RPC or interrupt rejected",
                )
                record["trace"].append(["interrupt_ack", ms()])
                ack = True
                if status:
                    break
                continue
            key = ev.get("method")
            if key not in (
                "item/agentMessage/delta",
                "item/completed",
                "turn/completed",
            ):
                continue
            par = ev["params"]
            check(par["threadId"] == self.tid, "foreign thread")
            if key == "turn/completed":
                check(par["turn"]["id"] == turn, "foreign final")
                status = par["turn"]["status"]
                record["trace"].append([status, ms()])
                if not stop_id or ack:
                    break
                continue
            check(par["turnId"] == turn, "foreign turn")
            if key == "item/completed":
                item = par["item"]
                check(
                    item["type"] in ("reasoning", "userMessage", "agentMessage"),
                    "unexpected tool",
                )
                if item["type"] == "agentMessage":
                    answer = item["text"].strip()
                    record["completed_text_items"] += 1
                continue
            delta = par.get("delta", "")
            if not delta:
                continue
            record["text_chars"] += len(delta)
            record["delta_count"] += 1
            if record["delta_count"] != 1:
                continue
            record["trace"].append(["first_text", ms()])
            if mode in ("interrupt", "kill"):
                check(
                    not answer and not status and "END_OF_LIST" not in delta,
                    "too late to interrupt",
                )
                if mode == "kill":
                    self.p.kill()
                    rc = self.p.wait(timeout=6)
                    check(rc == -signal.SIGKILL, "no forced exit observed")
                    record["trace"].append(["exit_sigkill", ms()])
                    record.update(terminal="unknown", exit=rc)
                    return turn, None
                stop_id = self.request("turn/interrupt", threadId=self.tid, turnId=turn)
                record["trace"].append(["interrupt_sent", ms()])
        record.update(terminal=status)
        if mode in ("interrupt", "kill"):
            check(
                mode == "interrupt" and ack and status == "interrupted",
                "no confirmed stop",
            )
            return turn, None
        check(status == "completed" and answer, "incomplete answer")
        return turn, answer


def experiment(root, out):
    args, model = configure(root, "codex")
    out.update(model=model, engine="codex", runs=[])
    token = secrets.token_hex(8)
    unit = 101 + secrets.randbelow(380)
    tid = None
    expected = {}
    processes = set()
    last = None
    before = None
    for i, mode in enumerate(("interrupt", "kill", None)):
        row = {"part": i + 1}
        out["runs"].append(row)
        with client(root, args) as io:
            ses = Session(root, model, io, tid)
            check(ses.p.pid not in processes, "pid reused")
            processes.add(ses.p.pid)
            tid = ses.tid
            row.update(thread=digest(tid), new_process=True)
            if not i:
                row["complete"] = {}
                a, answer = ses.turn(
                    "baseline",
                    f"记住本次模拟清单的编号 {token}，每件单价 {unit} 分。仅答 READY，不重复数据。",
                    row["complete"],
                )
                check(answer == "READY", "initial format")
                row["complete"]["exact"] = True
                expected[a] = "completed"
            else:
                hist = ses.history()
                target = focus(hist, last)
                row["on_resume"] = {digest(h["id"]): h["status"] for h in hist}
                check(
                    all(focus(hist, k) == v for k, v in expected.items()),
                    "prior stable history changed",
                )
                check(
                    set(h["id"] for h in hist) <= set(expected) | {last},
                    "extra turn detected",
                )
                if before == "interrupt":
                    check(target == "interrupted", "lost confirmed interruption")
                check(
                    target
                    in (
                        "not_listed",
                        "interrupted",
                        "failed",
                        "completed",
                        "inProgress",
                    ),
                    "unknown native state",
                )
                row["stopped_turn_status"] = target
                if target != "interrupted":
                    row["withheld"] = "interruption unconfirmed"
                    break
                expected[last] = target
                suffix = secrets.token_hex(4)
                question = f"取消上一份逐行清单。请依据第一条单价，直接计算 {qty} 件总价。只输出最初清单编号、整数分总价、新后缀 {suffix}，三项用英文短横线连起来，不要逐行列举。"
                check(
                    token not in question and str(unit * qty) not in question,
                    "answer leaked",
                )
                row["complete"] = {}
                a, answer = ses.turn("new_summary", question, row["complete"])
                row["complete"]["exact"] = answer == f"{token}-{unit*qty}-{suffix}"
                check(row["complete"]["exact"], "summary mismatch")
                check(a not in expected and a != last, "turn reuse")
                expected[a] = "completed"
                history = ses.history()
                row["after_summary"] = {digest(h["id"]): h["status"] for h in history}
                check(
                    len(history) == len(expected)
                    and all(focus(history, k) == v for k, v in expected.items()),
                    "unexpected history after summary",
                )
            if mode:
                qty = 110 + i * 17
                row["stop"] = {}
                last, _ = ses.turn(
                    mode,
                    f"根据最初单价，从1件到{qty}件逐行输出每种件数和总价。每行写成“件数 x 单价 = 总价”，输出全部{qty}行，不省略，不写编号，最后单独附一行 END_OF_LIST。",
                    row["stop"],
                )
                check(last not in expected, "turn reused")
                before = mode
                if mode == "interrupt":
                    row["before_close"] = focus(ses.history(), last)
                    check(row["before_close"] == "interrupted", "stop not visible")
        row["exit"] = io[0].returncode
    out["decision"] = (
        "new_summary_verified"
        if "after_summary" in row and row["part"] == 3
        else "needs_reconciliation"
    )


def verify(data):
    rows = data["runs"]
    check(
        data["decision"] == "new_summary_verified"
        and len(rows) == 3
        and data["engine"] == "codex",
        "incomplete comparison",
    )
    check(
        len({r["thread"] for r in rows}) == 1 and all(r["new_process"] for r in rows),
        "identity mismatch",
    )
    expected = {}
    for i, row in enumerate(rows):
        check(row["part"] == i + 1, "order")
        if i:
            check(
                row["on_resume"] == expected
                and row["stopped_turn_status"] == "interrupted",
                "wrong or repeated history",
            )
        a = row["complete"]
        check(
            a["turn"] not in expected
            and a["terminal"] == "completed"
            and a["exact"]
            and a["text_chars"] > 0
            and a["completed_text_items"] >= 1,
            "new turn not verified",
        )
        expected[a["turn"]] = "completed"
        if i:
            check(
                row["after_summary"] == expected and a["mode"] == "new_summary",
                "summary not appended",
            )
        if i == 2:
            break
        partial = row["stop"]
        check(
            partial["turn"] not in expected
            and partial["text_chars"] > 0
            and partial["delta_count"] > 0
            and partial["completed_text_items"] == 0,
            "not partial",
        )
        expected[partial["turn"]] = "interrupted"
        trace, times = zip(*partial["trace"])
        check(
            sorted(times) == list(times) and trace[0] == "first_text", "bad event order"
        )
        if i == 0:
            check(
                partial["mode"] == "interrupt"
                and row["before_close"] == partial["terminal"] == "interrupted"
                and trace[1] == "interrupt_sent"
                and set(trace[2:]) == {"interrupt_ack", "interrupted"},
                "no confirmed stop",
            )
        else:
            check(
                partial["mode"] == "kill"
                and row["exit"] == partial["exit"] == -signal.SIGKILL
                and partial["terminal"] == "unknown"
                and trace == ("first_text", "exit_sigkill"),
                "forced stop evidence missing",
            )


if __name__ == "__main__":
    p = argparse.ArgumentParser()
    p.add_argument(
        "--live",
        action="store_true",
        help="Up to five real Codex turns in a new isolated thread.",
    )
    args = p.parse_args()
    if args.live:
        os.umask(0o077)
        out = {}
        try:
            with TemporaryDirectory(prefix="pg-real-stop-") as d:
                experiment(Path(d).resolve(), out)
        finally:
            print(json.dumps(out, indent=2))
        verify(out)
    else:
        out = json.loads(
            (
                Path(__file__).resolve().parents[1] / "codex-interrupt-evidence.json"
            ).read_text()
        )
        verify(out)
        print("Codex native cancel and abrupt exit evidence OK (offline)")
