"""Interrupt Claude Code after live text, then ask a fresh question via --resume."""
import argparse
import hashlib
import json
import os
from pathlib import Path
from queue import Empty
import secrets
from tempfile import TemporaryDirectory
import time
import uuid
from bridge_probe import reader, send, stop
from routes_probe import stage, proc, load, require


def digest(text):
    return hashlib.sha256(text.encode()).hexdigest()[:12]


def history(home, session, token, partial="", suffix=""):
    paths = list((home / "projects").rglob(session + ".jsonl"))
    if not paths:
        return {"found": False}
    require(len(paths) == 1 and home in paths[0].resolve().parents, "wrong history")
    records, invalid = [], 0
    for line in paths[0].read_text(errors="replace").splitlines():
        try:
            records.append(json.loads(line))
        except ValueError:
            invalid += 1
    rows = [x for x in records if x.get("sessionId") == session]
    users, answers = [], []
    for r in rows:
        m = r.get("message", {})
        content = m.get("content", "")
        if isinstance(content, list):
            content = "".join(b.get("text", "") for b in content if b["type"] == "text")
        if m.get("role") == "user":
            users.append(content)
        elif m.get("role") == "assistant":
            answers.append(content)
    return dict(found=True, invalid_lines=invalid, user_records=len(users),
                assistant_records=len(answers), original_prompts=sum(token in s for s in users),
                partial_found=bool(partial and any(partial in s for s in answers)),
                fresh_prompts=sum(bool(suffix and suffix in s) for s in users),
                fresh_answer=bool(suffix and any(token + "-" + suffix in s for s in answers)))


def drive(home, sel, session, text, token, suffix=""):
    resume = bool(suffix)
    args = [sel["exe"], "--bare", "--strict-mcp-config", "--tools", "",
            "--permission-mode", "dontAsk", "--model", sel["model"], "--print",
            "--input-format", "stream-json", "--output-format", "stream-json",
            "--verbose", "--include-partial-messages", "--max-turns", "1",
            "--resume" if resume else "--session-id", session]
    env = dict(**load(home / "local.json"), CLAUDE_CONFIG_DIR=str(home),
               CLAUDE_CODE_MAX_RETRIES="0", DISABLE_AUTOUPDATER="1",
               CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC="1", ENABLE_TOOL_SEARCH="false")
    p = proc(home, args, env)
    inbox = reader(p)
    start = time.monotonic()

    def now():
        return round((time.monotonic() - start) * 1000)

    def control(key):
        send(p.stdin, dict(type="control_request", request_id=key, request=dict(subtype=key)))

    log = {}
    out = dict(events_ms=log, text_deltas=0, chars=0, result_seen=False)
    partial = ""
    timeout = 60000
    try:
        control("initialize")
        while True:
            try:
                v = inbox.get(timeout=max(0.01, (timeout - now()) / 1000))
            except Empty:
                log["timeout"] = now()
                break
            if v is None:
                log["eof"] = now()
                break
            t = v.get("type")
            if t == "control_response":
                r = v["response"]
                name = r["request_id"]
                if name == "initialize":
                    if r["subtype"] != "success":
                        log["rejected"] = now()
                        break
                    log["initialized"] = now()
                    send(p.stdin, dict(type="user", message=dict(role="user", content=text),
                                       session_id=session, parent_tool_use_id=None))
                elif name == "interrupt":
                    log["ack"] = now()
                    out["ack_ok"] = r["subtype"] == "success"
            elif t == "system" and v.get("subtype") == "init":
                require(v["session_id"] == session and v["tools"] == [], "session or tools")
                log["matched_init"] = now()
                out["tool_count"] = len(v["tools"])
                out["model_match"] = v.get("model") == sel["model"]
            elif t == "stream_event":
                require(v["session_id"] == session, "other session")
                e = v["event"]
                if e["type"] == "message_stop":
                    log["message_stop"] = now()
                d = e.get("delta", {})
                if d.get("type") == "text_delta" and d.get("text"):
                    log.setdefault("first_text", now())
                    out["chars"] += len(d["text"])
                    out["text_deltas"] += 1
                    if not resume and "requested" not in log:
                        partial += d["text"]
                        if len(partial.strip()) >= 12:
                            if ("matched_init" not in log or "message_stop" in log
                                    or "assistant_text" in log or p.poll() is not None
                                    or "FINISHED" in partial):
                                log["unsafe_stop_point"] = now()
                                break
                            out["chars_at_stop"] = len(partial)
                            log["requested"] = now()
                            control("interrupt")
                            timeout = now() + 10000
            elif t == "assistant":
                text_block = any(b["type"] == "text" and b.get("text") for b in v["message"]["content"])
                log.setdefault("assistant_text" if text_block else "assistant_without_text", now())
                require(not any(b["type"] == "tool_use" for b in v["message"]["content"]),
                        "unexpected tool")
            elif t == "result":
                require(v["session_id"] == session, "other result")
                log["result"] = now()
                out["result_seen"] = True
                out["result_error"] = v.get("is_error")
                out["result_subtype"] = v.get("subtype")
                out["stop_reason"] = v.get("stop_reason")
                out["result_chars"] = len(v.get("result") or "")
                if resume:
                    out["exact"] = (v.get("result") or "").strip() == token + "-" + suffix
                timeout = min(timeout, now() + 3000)
            if out["result_seen"] and ("requested" not in log or "ack" in log):
                break
            if now() >= timeout:
                log["timeout"] = now()
                break
    finally:
        stop(p)
        log["exited"] = now()
        out["exit_code"] = p.returncode
    return out, p.pid, partial


def run(home):
    stage("claude", home, "")
    sel = load(home / "selection.json")
    session = str(uuid.uuid4())
    token = secrets.token_hex(8)
    prompt = ("请记住本次核对码 " + token + "，不要复述核对码。"
              "请从一到八十依次列出数字的中文写法，每行一项，格式为 001=一。"
              "不要省略或加解释，最后单独一行写 FINISHED。")
    first, pid, partial = drive(home, sel, session, prompt, token)
    before = history(home, session, token, partial)
    evidence = dict(mode="interrupt", model=sel["model"], session_digest=digest(session),
                    interrupted=first, disk_before_resume=before)
    if (not first.get("ack_ok") or not first["result_seen"] or not first["result_error"]
            or "timeout" in first["events_ms"] or not before["found"]
            or before["invalid_lines"] or before["original_prompts"] != 1):
        return evidence
    suffix = secrets.token_hex(4)
    ask = ("停止之前的列举。仅回复第一条用户消息中的核对码，再接英文短横线和 "
           + suffix + "。只要这一串，不加任何其他字符。")
    require(token not in ask and suffix not in prompt, "contaminated prompt")
    second, pid2, _ = drive(home, sel, session, ask, token, suffix)
    evidence.update(distinct_processes=pid != pid2, resumed=second,
                    disk_after_resume=history(home, session, token, partial, suffix))
    return evidence


def verify(evidence):
    """Check the recorded observation, including the failure path."""
    require(evidence["mode"] == "interrupt" and evidence["distinct_processes"],
            "expected a fresh process")
    first, second = evidence["interrupted"], evidence["resumed"]
    for turn in (first, second):
        events = turn["events_ms"]
        require(turn["model_match"] and turn["tool_count"] == 0 and turn["result_seen"]
                and "timeout" not in events and "unsafe_stop_point" not in events,
                "unexpected turn")
        require(events["initialized"] <= events["matched_init"] <= events["first_text"]
                <= events["result"] <= events["exited"], "wrong event sequence")
    events = first["events_ms"]
    require(events["first_text"] <= events["requested"] <= events["ack"] <= events["exited"]
            and events["requested"] <= events["message_stop"] <= events["result"]
            and first["ack_ok"] and first["chars"] >= first["chars_at_stop"] >= 12
            and first["result_error"] and first["exit_code"] != 0, "no verified stop")
    before, after = evidence["disk_before_resume"], evidence["disk_after_resume"]
    for snapshot in (before, after):
        require(snapshot["found"] and not snapshot["invalid_lines"]
                and snapshot["partial_found"] and snapshot["original_prompts"] == 1,
                "incomplete original history")
    require(not before["fresh_prompts"] and not before["fresh_answer"]
            and after["fresh_prompts"] > 0 and after["fresh_answer"],
            "no new answer in history")
    require(second["exact"] and not second["result_error"]
            and second["result_subtype"] == "success" and second["exit_code"] == 0
            and second["result_chars"] == 25, "failed challenge")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--live", action="store_true",
                        help="Use the configured local Claude gateway, up to two billable turns.")
    args = parser.parse_args()
    if args.live:
        os.umask(0o077)
        with TemporaryDirectory(prefix="pg-claude-interrupt-") as d:
            evidence = run(Path(d).resolve() / "profile")
        print(json.dumps(evidence, indent=2))
    else:
        evidence = load(Path(__file__).resolve().parents[1] / "claude-interrupt-evidence.json")
    verify(evidence)
    if not args.live:
        print("PASS: saved Claude Code interrupt and cross-process continuation")
