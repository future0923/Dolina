#!/usr/bin/env python3
"""A minimal `memory` MCP service for Peregrine.

It implements the three tools Peregrine asks of a memory backend, answers in
the same line format as the built-in memory, and stores its memories in one
JSON file. Peregrine spawns it with the conversation's project folder as the
working directory, so \"project\" memories are keyed by that folder.

`memory_context` is answered by Peregrine, not here.

Store: --store PATH, then $PEREGRINE_MEMORY_EXAMPLE_STORE, then
~/.peregrine-memory-example.json. A relative project key is never used; the
store keeps absolute paths and stays valid when the plugin snapshot changes.
"""

import datetime
import hashlib
import json
import os
import sys
import time

KINDS = ["profile", "preference", "rule", "reference", "fact", "procedure", "episode"]
GLOBAL_KINDS = {"profile", "preference", "rule"}
MAX_TEXT = 2000


def store_path():
    args = sys.argv[1:]
    if "--store" in args:
        index = args.index("--store")
        if index + 1 < len(args):
            return os.path.abspath(args[index + 1])
    return os.path.abspath(
        os.environ.get("PEREGRINE_MEMORY_EXAMPLE_STORE")
        or os.path.expanduser("~/.peregrine-memory-example.json")
    )


STORE = store_path()


def load():
    try:
        with open(STORE, encoding="utf-8") as file:
            data = json.load(file)
    except FileNotFoundError:
        return {"version": 1, "memories": []}
    except (OSError, ValueError):
        return {"version": 1, "memories": []}
    if not isinstance(data, dict) or not isinstance(data.get("memories"), list):
        return {"version": 1, "memories": []}
    return data


def write(data):
    folder = os.path.dirname(STORE)
    if folder:
        os.makedirs(folder, exist_ok=True)
    temporary = f"{STORE}.{os.getpid()}.tmp"
    with open(temporary, "w", encoding="utf-8") as file:
        json.dump(data, file, ensure_ascii=False, indent=1)
    os.replace(temporary, STORE)


def cwd():
    return os.path.realpath(os.getcwd())


def one_line(text):
    return " ".join(str(text).split())


def stamp(millis):
    moment = datetime.datetime.fromtimestamp(millis / 1000).astimezone()
    text = moment.strftime("%Y-%m-%dT%H:%M%z")
    return text[:-2] + ":" + text[-2:]


def place(item):
    if item.get("scope") == "project":
        path = item.get("project", "")
        if path == cwd():
            return f"this project ({path})"
        return f"project {path}"
    return "everywhere"


def line(item):
    out = f"[{item['id']}] {item.get('kind') or 'fact'}, {place(item)}"
    tags = item.get("tags") or []
    if tags:
        out += ", #" + " #".join(tags)
    out += f", {stamp(item.get('at', 0))}: {one_line(item.get('text', ''))}"
    if item.get("why"):
        out += f" (why: {one_line(item['why'])})"
    return out


def scopes(which):
    which = (which or "").strip().lower()
    project = f"project {cwd()}"
    if which in ("", "all"):
        return ["everywhere", project], ["global", "project"]
    if which == "global":
        return ["everywhere"], ["global"]
    if which == "project":
        return [project], ["project"]
    raise ValueError(f'scope "{which}" isn\'t all, project or global')


def looked_in(places):
    return "(looked in: " + ", ".join(places) + ")"


def matches(item, terms, kind, tags, wanted):
    if item.get("scope") not in wanted:
        return False
    if item.get("scope") == "project" and item.get("project") != cwd():
        return False
    if kind and item.get("kind") != kind:
        return False
    if any(tag not in (item.get("tags") or []) for tag in tags):
        return False
    haystack = " ".join(
        str(part)
        for part in [
            item.get("text", ""),
            item.get("why", ""),
            item.get("kind", ""),
            " ".join(item.get("tags") or []),
        ]
    ).lower()
    return all(term in haystack for term in terms)


def memory_search(args):
    places, wanted = scopes(args.get("scope"))
    kind = str(args.get("kind") or "").strip().lower()
    if kind and kind not in KINDS:
        raise ValueError(f'kind "{kind}" isn\'t one of {", ".join(KINDS)}')
    tags = [str(tag).strip() for tag in (args.get("tags") or []) if str(tag).strip()]
    text = str(args.get("query") or "").strip()
    terms = [term for term in text.lower().split() if term]
    limit = int(args.get("limit") or 10)
    limit = max(1, min(50, limit))
    hits = [
        item
        for item in load()["memories"]
        if matches(item, terms, kind, tags, wanted)
    ]
    hits.sort(key=lambda item: (item.get("at", 0), item.get("id", "")), reverse=True)
    hits = hits[:limit]
    if not hits:
        if text:
            return f"Nothing remembered matches {json.dumps(text, ensure_ascii=False)}. {looked_in(places)}"
        return f"Nothing is remembered here yet. {looked_in(places)}"
    return "\n".join([line(item) for item in hits] + [looked_in(places)])


def clean_tags(tags):
    out = []
    for tag in tags or []:
        tag = one_line(tag)
        if tag and tag not in out:
            out.append(tag)
    return out[:8]


def new_id(data, text):
    taken = {item.get("id") for item in data["memories"]}
    for salt in range(16):
        digest = hashlib.sha256(f"{time.time_ns()}:{salt}:{text}".encode()).hexdigest()[:8]
        if digest not in taken:
            return digest
    return hashlib.sha256(f"{time.time_ns()}:{text}".encode()).hexdigest()[:12]


def memory_save(args):
    text = one_line(args.get("text") or "")
    wanted_id = str(args.get("id") or "").strip()
    if not text and not wanted_id:
        raise ValueError("memory_save needs the text to remember")
    kind = str(args.get("kind") or "").strip().lower()
    if kind and kind not in KINDS:
        raise ValueError(f'kind "{kind}" isn\'t one of {", ".join(KINDS)}')
    why = one_line(args.get("why") or "")
    tags = clean_tags(args.get("tags"))
    data = load()

    if wanted_id:
        for item in data["memories"]:
            if item.get("id") != wanted_id:
                continue
            if text:
                item["text"] = text[:MAX_TEXT]
            if kind:
                item["kind"] = kind
            if why:
                item["why"] = why
            if tags:
                item["tags"] = tags
            which = str(args.get("scope") or "").strip().lower()
            if which == "global":
                item["scope"], item["project"] = "global", ""
            elif which == "project":
                item["scope"], item["project"] = "project", cwd()
            item["at"] = int(time.time() * 1000)
            write(data)
            return f"Changed: {line(item)}"
        raise ValueError(f"no memory has id {wanted_id}")

    which = str(args.get("scope") or "").strip().lower()
    if which not in ("", "global", "project"):
        raise ValueError(f'scope "{which}" isn\'t project or global')
    if not which:
        which = "global" if kind in GLOBAL_KINDS or not kind else "project"
    scope, project = ("global", "") if which == "global" else ("project", cwd())
    folded = text.casefold()
    for item in data["memories"]:
        if (
            item.get("scope") == scope
            and item.get("project", "") == project
            and one_line(item.get("text", "")).casefold() == folded
        ):
            if kind:
                item["kind"] = kind
            if why:
                item["why"] = why
            for tag in tags:
                if tag not in item.get("tags", []):
                    item.setdefault("tags", []).append(tag)
            item["at"] = int(time.time() * 1000)
            write(data)
            return f"Already remembered, merged: {line(item)}"

    item = {
        "id": new_id(data, text),
        "text": text[:MAX_TEXT],
        "kind": kind or "fact",
        "scope": scope,
        "project": project,
        "tags": tags,
        "why": why,
        "at": int(time.time() * 1000),
    }
    data["memories"].append(item)
    write(data)
    return f"Remembered: {line(item)}"


def memory_forget(args):
    wanted = str(args.get("id") or "").strip()
    if not wanted:
        raise ValueError("memory_forget needs the memory's id, from memory_search")
    data = load()
    for index, item in enumerate(data["memories"]):
        if item.get("id") == wanted:
            del data["memories"][index]
            write(data)
            return f"Forgotten: [{wanted}] {one_line(item.get('text', ''))}"
    raise ValueError(f"no memory has id {wanted}")


TOOLS = [
    {
        "name": "memory_search",
        "title": "Search memory",
        "description": "Searches what this memory service remembers: preferences, rules, facts about the user and this project, and how things are done. Search before asking something the user may have said before. With no query, lists the memories.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "query": {"type": "string", "description": "What to look for, in a few words"},
                "scope": {"type": "string", "enum": ["all", "project", "global"], "description": "project: this project's memories; global: those for every project; all (default): both"},
                "kind": {"type": "string", "enum": KINDS, "description": "Only memories of this kind"},
                "tags": {"type": "array", "items": {"type": "string"}, "description": "Only memories with every one of these tags"},
                "limit": {"type": "integer", "minimum": 1, "maximum": 50, "default": 10},
            },
        },
        "annotations": {"readOnlyHint": True, "openWorldHint": False},
    },
    {
        "name": "memory_save",
        "title": "Save memory",
        "description": "Remembers one thing for later conversations: what the user asks you to remember, a preference or rule they state, a correction, or a fact that will still hold next time. One fact per memory, written so it reads on its own. Don't save secrets, code, or a task's progress. Saving what is already remembered merges into it; with id, changes that memory.",
        "inputSchema": {
            "type": "object",
            "required": ["text"],
            "properties": {
                "text": {"type": "string", "description": "The memory, one self-contained fact or instruction"},
                "kind": {"type": "string", "enum": KINDS},
                "scope": {"type": "string", "enum": ["project", "global"], "description": "project: holds only in this project (default for facts, references, procedures and episodes); global: holds everywhere (default for profile, preference and rule)"},
                "tags": {"type": "array", "items": {"type": "string"}},
                "why": {"type": "string", "description": "Why it holds, when the user said"},
                "id": {"type": "string", "description": "A memory's id, to change that memory rather than save a new one"},
            },
        },
        "annotations": {"readOnlyHint": False, "destructiveHint": False, "idempotentHint": True, "openWorldHint": False},
    },
    {
        "name": "memory_forget",
        "title": "Forget memory",
        "description": "Removes a memory when the user says it is wrong or no longer holds.",
        "inputSchema": {
            "type": "object",
            "required": ["id"],
            "properties": {"id": {"type": "string", "description": "The memory's id, from memory_search"}},
        },
        "annotations": {"readOnlyHint": False, "destructiveHint": True, "idempotentHint": True, "openWorldHint": False},
    },
]

CALLS = {
    "memory_search": memory_search,
    "memory_save": memory_save,
    "memory_forget": memory_forget,
}


def reply(call_id, result=None, error=None):
    frame = {"jsonrpc": "2.0", "id": call_id}
    if error:
        frame["error"] = {"code": -32000, "message": str(error)}
    else:
        frame["result"] = result
    sys.stdout.write(json.dumps(frame, ensure_ascii=False) + "\n")
    sys.stdout.flush()


def main():
    for raw in sys.stdin:
        try:
            call = json.loads(raw)
        except ValueError:
            continue
        call_id = call.get("id")
        if call_id is None:
            continue
        method = call.get("method")
        try:
            if method == "initialize":
                requested = (call.get("params") or {}).get("protocolVersion")
                version = requested if requested in (
                    "2024-11-05", "2025-03-26", "2025-06-18", "2025-11-25"
                ) else "2025-03-26"
                reply(call_id, {
                    "protocolVersion": version,
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "peregrine-example-memory", "version": "0.1.0"},
                    "instructions": "Memories kept by the example service. Search before asking the user something they may have said before; save what they ask to be remembered, and preferences, rules and corrections they state; forget what they say no longer holds.",
                })
            elif method == "ping":
                reply(call_id, {})
            elif method == "tools/list":
                reply(call_id, {"tools": TOOLS})
            elif method == "tools/call":
                params = call.get("params") or {}
                name = params.get("name")
                handler = CALLS.get(name)
                if handler is None:
                    raise ValueError(f"unknown tool {name}")
                text = handler(params.get("arguments") or {})
                reply(call_id, {"content": [{"type": "text", "text": text}], "isError": False})
            else:
                reply(call_id, error=f"unknown method {method}")
        except Exception as error:  # report every failure to the caller, keep serving
            reply(call_id, error=error)


if __name__ == "__main__":
    main()
