#!/usr/bin/env python3
"""A minimal ACP agent for tests: one model, echoes prompts, keeps history per session.

Every request it receives is appended as one JSON line to $MOCK_ACP_LOG, if set.
"""
import json
import os
import sys

LOG = os.environ.get("MOCK_ACP_LOG")
STORE = os.environ.get("MOCK_ACP_STORE")


def send(message):
    sys.stdout.write(json.dumps(message) + "\n")
    sys.stdout.flush()


def update(session, body):
    send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": session, "update": body}})


def history():
    if STORE and os.path.exists(STORE):
        with open(STORE) as file:
            return json.load(file)
    return {}


def save(data):
    if STORE:
        with open(STORE, "w") as file:
            json.dump(data, file)


def config(mode):
    return [
        {"id": "mode", "category": "mode", "currentValue": mode,
         "options": [{"value": "default", "name": "Default"}, {"value": "yolo", "name": "YOLO"}]},
        {"id": "model", "category": "model", "currentValue": "mock/echo",
         "options": [{"value": "mock/echo", "name": "Mock / Echo"}]},
    ]


mode = "default"
for line in sys.stdin:
    request = json.loads(line)
    if LOG:
        with open(LOG, "a") as file:
            file.write(json.dumps(request) + "\n")
    method, ident, params = request.get("method"), request.get("id"), request.get("params") or {}
    if ident is None:
        continue
    if method == "initialize":
        result = {"protocolVersion": 1, "agentCapabilities": {"loadSession": True}, "authMethods": []}
    elif method == "session/new":
        data = history()
        session = "mock-%d" % (len(data) + 1)
        data[session] = []
        save(data)
        result = {"sessionId": session, "configOptions": config(mode)}
    elif method == "session/load":
        session = params["sessionId"]
        data = history()
        if session not in data:
            send({"jsonrpc": "2.0", "id": ident, "error": {"code": -32002, "message": "session not found"}})
            continue
        for role, text in data[session]:
            kind = "user_message_chunk" if role == "user" else "agent_message_chunk"
            update(session, {"sessionUpdate": kind, "content": {"type": "text", "text": text}})
        result = {"configOptions": config(mode)}
    elif method == "session/set_config_option":
        if params.get("configId") == "mode":
            mode = params.get("value", mode)
        result = {"configOptions": config(mode)}
    elif method == "session/prompt":
        session = params["sessionId"]
        text = "".join(part.get("text", "") for part in params.get("prompt", []) if part.get("type") == "text")
        reply = "echo: " + text.strip().splitlines()[-1] if text.strip() else "echo"
        update(session, {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": reply}})
        data = history()
        data.setdefault(session, []).extend([["user", text], ["agent", reply]])
        save(data)
        result = {"stopReason": "end_turn"}
    else:
        result = {}
    send({"jsonrpc": "2.0", "id": ident, "result": result})
