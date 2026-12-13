"""Isolated Pi RPC interruption and native continuation. Default is offline verification."""

import argparse
from contextlib import contextmanager
import http.client
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import secrets
import signal
import sys
from tempfile import TemporaryDirectory
from threading import Lock, Thread
import time
from urllib.parse import urlsplit

from resume_probe import PI_MODEL, check, client, configure, digest, send


def text(message):
    content = message.get("content", [])
    if isinstance(content, str):
        return content
    return "".join(c.get("text", "") for c in content if c.get("type") == "text")


@contextmanager
def meter(root, log, prompts):
    """Constrain requests to one per synthetic question and never log raw messages."""
    path = root / "home/models.json"
    settings = json.loads(path.read_text())
    (provider,) = settings["providers"].values()
    endpoint = urlsplit(provider["baseUrl"])
    check(
        endpoint.hostname in ("localhost", "127.0.0.1") and endpoint.scheme == "http",
        "require local configured gateway",
    )
    secret = provider["apiKey"]
    token = secrets.token_hex(24)
    lock = Lock()

    class Relay(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_POST(self):
            length = int(self.headers.get("Content-Length", "0"))
            if (
                self.headers.get("Authorization") != "Bearer " + token
                or self.path != "/v1/chat/completions"
                or not 0 < length <= 120000
            ):
                self.send_error(403)
                return
            raw = self.rfile.read(length)
            obj = json.loads(raw)
            convo = [
                m for m in obj.get("messages", []) if m["role"] in ("user", "assistant")
            ]
            with lock:
                n = len(log["requests"])
                if (
                    n >= 3
                    or n >= len(prompts)
                    or not convo
                    or convo[-1]["role"] != "user"
                    or prompts[n] not in text(convo[-1])
                    or obj.get("tools")
                    or obj.get("model") != PI_MODEL
                    or not obj.get("stream")
                ):
                    log["denied"] += 1
                    self.send_error(409)
                    return
                rec = dict(
                    roles=[m["role"] for m in convo],
                    prompts=[
                        sum(q in text(m) for m in convo if m["role"] == "user")
                        for q in prompts
                    ],
                    stream=True,
                    tools=0,
                )
                log["requests"].append(rec)
            connection = http.client.HTTPConnection(
                endpoint.hostname, endpoint.port, timeout=45
            )
            try:
                connection.request(
                    "POST",
                    endpoint.path.rstrip("/") + "/chat/completions",
                    raw,
                    {
                        "Authorization": "Bearer " + secret,
                        "Content-Type": "application/json",
                        "Accept": "text/event-stream",
                    },
                )
                response = connection.getresponse()
                rec["status"] = response.status
                if response.status != 200:
                    self.send_error(400)
                    return
                self.send_response(200)
                self.send_header("Content-Type", "text/event-stream")
                self.end_headers()
                for line in response:
                    self.wfile.write(line)
                    if line.strip() == b"data: [DONE]":
                        rec["done_forwarded"] = True
            except (ConnectionError, TimeoutError, http.client.HTTPException):
                rec["relay_disconnect"] = True
            finally:
                connection.close()

    server = ThreadingHTTPServer(("127.0.0.1", 0), Relay)
    server.daemon_threads = False
    provider.update(baseUrl="http://127.0.0.1:%d/v1" % server.server_port, apiKey=token)
    path.write_text(json.dumps(settings))
    thread = Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        yield
    finally:
        server.shutdown()
        server.server_close()
        thread.join()


def rpc(p, receive, command, **opts):
    send(p.stdin, dict(type=command, id=command, **opts))
    while True:
        v = receive()
        if v["type"] == "response":
            check(v["success"] and v["id"] == command, "unexpected RPC response")
            return v.get("data")
        check(
            v["type"]
            not in (
                "agent_start",
                "message_update",
                "auto_retry_start",
                "tool_execution_start",
                "extension_ui_request",
            ),
            "unexpected activity",
        )


def state(c):
    s = rpc(*c, "get_state")
    check(
        s["model"]["id"] == PI_MODEL
        and not s["isStreaming"]
        and not s["pendingMessageCount"],
        "not idle or wrong model",
    )
    return s


def history(c):
    return [
        m
        for m in rpc(*c, "get_messages")["messages"]
        if m["role"] in ("user", "assistant")
    ]


def summary(messages):
    return [
        dict(role=m["role"], stop=m.get("stopReason"), chars=len(text(m)))
        for m in messages
    ]


def persisted(path):
    rows = [json.loads(line) for line in path.read_text().splitlines() if line.strip()]
    return [
        r["message"]
        for r in rows
        if r.get("type") == "message" and r["message"]["role"] in ("user", "assistant")
    ]


def turn(c, query, log, prompts, interrupt=False):
    p, receive = c
    prompts.append(query)
    events = []
    record = dict(events=events, deltas=0, chars=0)
    log["turns"].append(record)
    begin = time.monotonic()

    def mark(name):
        events.append([name, round((time.monotonic() - begin) * 1000)])

    send(p.stdin, dict(id="go", type="prompt", message=query))
    acks = set()
    last = settled = None
    while (
        settled is None
        or not ({"go", "clear", "stop"} if interrupt else {"go"}) <= acks
    ):
        ev = receive()
        kind = ev["type"]
        if kind == "response":
            check(ev.get("success") and ev["id"] not in acks, "RPC rejected")
            acks.add(ev["id"])
            mark("ack_" + ev["id"])
            if ev["id"] == "go":
                check(ev["data"]["disposition"] == "started", "prompt not started")
            if ev["id"] == "clear":
                mark("abort_sent")
                send(p.stdin, dict(id="stop", type="abort"))
        elif kind == "message_update":
            delta = ev.get("assistantMessageEvent", {})
            chunk = delta.get("delta") if delta.get("type") == "text_delta" else None
            if chunk:
                record["deltas"] += 1
                record["chars"] += len(chunk)
                if record["deltas"] == 1:
                    mark("first_text")
                    if interrupt:
                        mark("clear_sent")
                        send(p.stdin, dict(id="clear", type="clear_queue"))
        elif kind == "agent_end":
            last = ev["messages"][-1]
            check(
                last["role"] == "assistant" and last["model"] == PI_MODEL,
                "wrong model or role",
            )
            record["stop"] = last.get("stopReason")
            record["end_chars"] = len(text(last))
            mark("agent_end")
        elif kind == "agent_settled":
            settled = record["aborted"] = ev["aborted"]
            mark("settled")
            check(not interrupt or record["deltas"] > 0, "no partial stream")
        elif kind in (
            "auto_retry_start",
            "tool_execution_start",
            "extension_ui_request",
        ):
            raise RuntimeError("unexpected action")
    check(
        last is not None
        and last["stopReason"] == ("aborted" if interrupt else "stop")
        and settled is interrupt,
        "terminal mismatch",
    )
    return text(last).strip()


def run(root, log):
    args, _ = configure(root, "pi")
    marker = secrets.token_hex(8).upper()
    control = secrets.token_hex(4).upper()
    prompts = []
    with meter(root, log, prompts):
        with client(root, args) as c:
            first_pid = c[0].pid
            rpc(*c, "set_auto_retry", enabled=False)
            sid = state(c)["sessionId"]
            log["session_digest"] = digest(sid)
            check(not history(c), "history not empty")
            out = turn(
                c,
                f"请记住本轮随机码 {marker}，仅回复 READY，不复述随机码，不用工具。",
                log,
                prompts,
            )
            check(out == "READY", "first answer mismatch")
            first = history(c)
            check(
                len(first) == 2
                and marker in text(first[0])
                and text(first[1]).strip() == "READY",
                "first turn not retained",
            )
            log["first_complete"] = True
            path = Path(state(c)["sessionFile"]).resolve()
            check(
                path.is_relative_to(root / "sessions") and path.is_file(),
                "bad session path",
            )
            check(persisted(path) == first, "first turn not persisted")
            turn(
                c,
                f"任务号 {control}。按顺序输出001至120行，每行以三位序号开始，接一条不同的软件测试建议。直接开始，不要解释或复述上轮随机码。",
                log,
                prompts,
                interrupt=True,
            )
            after = state(c)
            check(
                after["sessionId"] == sid
                and Path(after["sessionFile"]).resolve() == path,
                "different session",
            )
            past = history(c)
            log["after_stop"] = summary(past)
            log["idle_after_stop"] = True
            check(past[:2] == first, "lost completed prefix")
        disk = persisted(path)
        log["disk_after_exit"] = summary(disk)
        log["disk_matches_memory"] = disk == past
        check(disk[:2] == first, "disk lost first turn")
        suffix = secrets.token_hex(3).upper()
        question = f"仅输出本会话第一轮要求你记住的随机码、一个短横线和新后缀 {suffix}，不要空格、解释或标点。不要继续上轮的列表任务。"
        check(
            marker not in question
            and marker not in str(args)
            and marker not in str(path),
            "marker in new input",
        )
        with client(root, args + ["--session", str(path)]) as c:
            check(c[0].pid != first_pid, "reused process")
            rpc(*c, "set_auto_retry", enabled=False)
            s = state(c)
            check(
                s["sessionId"] == sid and Path(s["sessionFile"]).resolve() == path,
                "wrong resumed session",
            )
            log["new_process_same_session"] = True
            reopened = history(c)
            log["reopened"] = summary(reopened)
            log["reload_matches_disk"] = reopened == disk
            check(
                reopened[:2] == first and len(log["requests"]) == 2,
                "bad recovery boundary",
            )
            log["requests_before_new_prompt"] = 2
            out = turn(c, question, log, prompts)
            log["exact_recall"] = out == marker + "-" + suffix
            check(state(c)["sessionId"] == sid, "session changed")
            final = history(c)
            log["after_new_turn"] = summary(final)
            log["single_append"] = (
                final[:-2] == reopened
                and text(final[-2]) == question
                and text(final[-1]).strip() == out
            )
        log["final_disk_matches"] = persisted(path) == final


def verify(log):
    check(
        log["model"] == PI_MODEL
        and not log["denied"]
        and len(log["requests"]) == 3
        and len(log["turns"]) == 3
        and log["requests_before_new_prompt"] == 2,
        "request count",
    )
    expected_roles = [
        ["user"],
        ["user", "assistant", "user"],
        ["user", "assistant", "user", "user"],
    ]
    for i, (request, t) in enumerate(zip(log["requests"], log["turns"])):
        check(
            request["status"] == 200
            and request["stream"]
            and not request["tools"]
            and request["roles"] == expected_roles[i]
            and request["prompts"] == [1] * (i + 1),
            "unexpected gateway request",
        )
        check(
            t["stop"] == ("aborted" if i == 1 else "stop")
            and t["aborted"] == (i == 1)
            and t["chars"] > 0
            and t["deltas"] > 0,
            "bad terminal",
        )
        check(
            [name for name, _ in t["events"]].count("ack_go") == 1
            and [ms for _, ms in t["events"]] == sorted(ms for _, ms in t["events"]),
            "event order",
        )
    events = [e[0] for e in log["turns"][1]["events"]]
    for a, b in (
        ("first_text", "clear_sent"),
        ("clear_sent", "ack_clear"),
        ("ack_clear", "abort_sent"),
        ("abort_sent", "agent_end"),
        ("abort_sent", "ack_stop"),
        ("agent_end", "settled"),
    ):
        check(events.index(a) < events.index(b), "unexpected abort sequence")
    for field in (
        "first_complete",
        "idle_after_stop",
        "new_process_same_session",
        "exact_recall",
        "single_append",
        "final_disk_matches",
        "disk_matches_memory",
        "reload_matches_disk",
    ):
        check(log[field] is True, "incomplete verification: " + field)
    final = log["after_new_turn"]
    check(
        [row["role"] for row in final] == ["user", "assistant"] * 3
        and [row["stop"] for row in final[1::2]] == ["stop", "aborted", "stop"]
        and [row["chars"] for row in final[1::2]]
        == [t["end_chars"] for t in log["turns"]]
        and final[3]["chars"] == log["turns"][1]["chars"]
        and final[-1]["chars"] >= 23,
        "unexpected persisted messages",
    )
    check(
        log["disk_after_exit"] == log["after_stop"] == log["reopened"]
        and log["reopened"] == log["after_new_turn"][:-2],
        "history mismatch",
    )


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--live", action="store_true", help="Up to three billable model turns"
    )
    args = parser.parse_args()
    if not args.live:
        verify(
            json.loads(
                (
                    Path(__file__).resolve().parents[1] / "pi-interrupt-evidence.json"
                ).read_text()
            )
        )
        print("Pi interruption evidence OK (offline)")
    else:
        os.umask(0o077)
        signal.signal(signal.SIGTERM, lambda *_: sys.exit(1))
        log = dict(model=PI_MODEL, requests=[], denied=0, turns=[])
        try:
            with TemporaryDirectory(prefix="pg-pi-stop-") as temp:
                run(Path(temp).resolve(), log)
            verify(log)
        except Exception as e:
            print(
                str(e) if isinstance(e, RuntimeError) else type(e).__name__,
                file=sys.stderr,
            )
            sys.exit(1)
        finally:
            print(json.dumps(log, ensure_ascii=False, indent=2))
