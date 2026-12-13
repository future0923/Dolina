"""Two billable Claude Code calls with a disposable, persistent session."""

from pathlib import Path
from tempfile import TemporaryDirectory
import argparse, json, os, hashlib, uuid, secrets
from routes_probe import stage, proc, load, require


def run(home):
    stage("claude", home, "")
    sel = load(home / "selection.json")
    session = str(uuid.uuid4())
    extra = dict(
        **load(home / "local.json"),
        CLAUDE_CONFIG_DIR=str(home),
        CLAUDE_CODE_MAX_RETRIES="0",
        DISABLE_AUTOUPDATER="1",
        CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC="1",
        ENABLE_TOOL_SEARCH="false"
    )

    def turn(flag, text):
        cmd = [
            sel["exe"],
            "--bare",
            "--strict-mcp-config",
            "--tools",
            "",
            "--permission-mode",
            "dontAsk",
            "--model",
            sel["model"],
            "--output-format",
            "stream-json",
            "--verbose",
            "--max-turns",
            "1",
            flag,
            session,
            "-p",
            text,
        ]
        p = proc(home, cmd, extra)
        try:
            stdout, _ = p.communicate(timeout=60)
        finally:
            if p.poll() is None:
                p.kill()
                p.wait()
        events = [
            json.loads(line) for line in stdout.splitlines() if line.startswith("{")
        ]
        init = next((e for e in events if e.get("subtype") == "init"), None)
        result = next((e for e in events if e.get("type") == "result"), None)
        require(
            init and init["session_id"] == session and not init["tools"],
            "unexpected session or tools",
        )
        require(
            result
            and result.get("session_id") == session
            and p.returncode == 0
            and not result.get("is_error"),
            "turn failed",
        )
        return result["result"].strip(), p.pid

    token = secrets.token_hex(8)
    first, pid = turn(
        "--session-id", "记住这个随机码 " + token + "。仅回复 READY，别复述随机码。"
    )
    require(first == "READY", "unexpected first answer")
    histories = list((home / "projects").rglob(session + ".jsonl"))
    require(
        len(histories) == 1 and token in histories[0].read_text(), "no local record"
    )
    suffix = secrets.token_hex(3)
    prompt = (
        "仅输出上轮的随机码，接一个英文短横线，再接 " + suffix + "。不要加其他内容。"
    )
    require(token not in prompt, "unexpected input")
    second, pid2 = turn("--resume", prompt)
    require(
        pid2 != pid and second == token + "-" + suffix, "native continuation failed"
    )
    require(suffix in histories[0].read_text(), "new message not saved")
    print(
        json.dumps(
            dict(
                checked=True,
                first_exact=first == "READY",
                second_exact=second == token + "-" + suffix,
                model=sel["model"],
                session_digest=hashlib.sha256(session.encode()).hexdigest()[:12],
                distinct_processes=pid != pid2,
                tool_count=0,
            )
        )
    )


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--live", action="store_true", required=True)
    parser.parse_args()
    os.umask(0o077)
    with TemporaryDirectory(prefix="pg-claude-resume-") as d:
        run(Path(d).resolve() / "profile")
