"""Offline gateway checks. All subprocesses use --fake and an empty environment."""
from concurrent.futures import ThreadPoolExecutor
from copy import deepcopy
import http.client
from io import BytesIO
import json
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch
from uuid import uuid4

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
from model import gateway_pieces
from gateway import (ANSWERS, FIRST, KIND, MEMBERS, PI_MODEL, PROMPTS, Gateway, approved,
                     canonical, user, validated)


def request(messages, **changes):
    result = dict(model=PI_MODEL, stream=True, messages=messages)
    result.update(changes)
    return result


def child(engine):
    return request([user(PROMPTS[engine])], max_tokens=768)


def report(replies):
    entries = [dict(task=task, agent=task, revision=1, engine=engine, attempt=str(uuid4()),
                    output=replies[engine]) for task, engine, _ in MEMBERS]
    return dict(kind=KIND, id=str(uuid4()), run=str(uuid4()), version=1, entries=entries)


def final(wire, choice):
    return request([user(FIRST), dict(role="assistant", content=choice),
                    user(json.dumps(wire, ensure_ascii=False, separators=(",", ":")))])


class GatewayTests(unittest.TestCase):
    def test_incomplete_or_forged_streams_never_emit_completion_evidence(self):
        token = "ae" * 24

        def frame(delta, finish=None):
            choice = dict(index=0, delta=delta, finish_reason=finish)
            event = dict(model=PI_MODEL, object="chat.completion.chunk", choices=[choice])
            return b"data: " + canonical(event).encode() + b"\n\n"

        good = frame(dict(content="ok"))
        stop = frame({}, "stop")
        done = b"data: [DONE]\n\n"
        streams = {
            "missing stop": good + done,
            "missing done": good + stop,
            "after stop": good + stop + good + done,
            "tool": frame(dict(content="ok", tool_calls=[{}])) + stop + done,
            "role": frame(dict(role="user", content="ok")) + stop + done,
            "split token": frame(dict(content="prefix" + token[:13])) +
                           frame(dict(content=token[13:])) + stop + done,
        }
        for name, wire in streams.items():
            with self.subTest(name=name), patch("model.HTTPConnection") as connect, \
                    patch("model.print") as evidence:
                client = connect.return_value
                response = client.getresponse.return_value
                response.status = 200
                response.headers.get_content_type.return_value = "text/event-stream"
                response.readline.side_effect = BytesIO(wire).readline
                partial = []
                with self.assertRaises(ValueError):
                    partial.extend(gateway_pieces(dict(token=token, port=1234), [("user", FIRST)]))
                self.assertNotIn(token[:13], "".join(partial))
                client.close.assert_called_once()
                evidence.assert_not_called()

    def test_strict_json_answers_and_either_selection_order(self):
        for choice in [' { "tasks" : [ "left", "right" ] } ', '{"tasks":["right","left"]}']:
            self.assertEqual(validated("select", choice), choice)
        for stage, bad in (
            ("select", '{"tasks":["left","left"]}'),
            ("select", '{"tasks":["right","left"],"other":1}'),
            ("select", '{"tasks":["right"],"tasks":["left","right"]}'),
            ("pi", canonical(ANSWERS["codex"])),
            ("pi", '{"changes":[{"input":"patch","text":"5"}]}'),
            ("sum", '{"left":5.0,"right":5,"total":10}'),
            ("sum", '{"left":5,"right":5,"total":10,"tools":[]}'),
        ):
            with self.assertRaises(ValueError):
                validated(stage, bad)

    def test_native_context_is_preserved_while_local_identifiers_are_stripped(self):
        replies = {stage: json.dumps(ANSWERS[stage], indent=1)
                   for stage in ("select", "pi", "codex")}
        wire = report(replies)
        body = final(wire, replies["select"])
        stage, sent = approved(body, replies)
        self.assertEqual(stage, "sum")
        self.assertEqual(sent[:2], body["messages"][:2])
        payload = json.loads(sent[2]["content"])
        self.assertEqual(payload, dict(kind=KIND, version=1, entries=[
            dict(task=name, agent=name, revision=1, engine=engine,
                 output=canonical(ANSWERS[engine])) for name, engine, _ in MEMBERS]))
        for value in [wire["id"], wire["run"], *(entry["attempt"] for entry in wire["entries"])]:
            self.assertNotIn(value, canonical(sent))
        with self.assertRaises(ValueError):
            approved(final(wire, canonical(ANSWERS["select"])), replies)
        for changes in (dict(run=wire["id"]), dict(id="not-a-uuid"), dict(version=True),
                        dict(extra="secret"), dict(entries=list(reversed(wire["entries"])))):
            with self.assertRaises(ValueError):
                approved(final({**wire, **changes}, replies["select"]), replies)
        for changes in (dict(agent="right"), dict(task="right"), dict(revision=True),
                        dict(output=canonical(ANSWERS["pi"])), dict(engine="codex"),
                        dict(attempt=wire["id"]), dict(tool_calls=[])):
            altered = deepcopy(wire)
            altered["entries"][0].update(changes)
            with self.assertRaises(ValueError):
                approved(final(altered, replies["select"]), replies)

    def call(self, body, token=None, path="/v1/chat/completions"):
        auth = self.token if token is None else token
        raw = body if isinstance(body, bytes) else canonical(body).encode()
        conn = http.client.HTTPConnection("127.0.0.1", self.port, timeout=6)
        try:
            conn.request("POST", path, raw, {"Authorization": "Bearer " + auth,
                                            "Content-Type": "application/json"})
            res = conn.getresponse()
            data = res.read().decode()
            self.assertNotIn(self.token, data)
            if res.status == 400:
                return None
            self.assertEqual(res.status, 200)
            self.assertEqual(res.getheader("Content-Type"), "text/event-stream")
            lines = [s for s in data.splitlines() if s]
            self.assertEqual(lines[-1], "data: [DONE]")
            events = [json.loads(s.removeprefix("data: ")) for s in lines[:-1]]
            self.assertTrue(all(e["model"] == PI_MODEL for e in events))
            chunks = [e["choices"][0] for e in events]
            self.assertEqual(chunks[-1]["finish_reason"], "stop")
            self.assertEqual(chunks[-1]["delta"], {})
            self.assertTrue(all(c["finish_reason"] is None for c in chunks[:-1]))
            return "".join(c["delta"]["content"] for c in chunks[:-1])
        finally:
            conn.close()

    def start(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        proc = subprocess.Popen(["/usr/bin/python3", "-I", "-B", str(HERE / "gateway.py"), "--fake"],
                                stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                stderr=subprocess.PIPE, cwd=tmp.name, env={})
        self.addCleanup(proc.__exit__, None, None, None)
        self.addCleanup(proc.kill)
        hello = json.loads(proc.stdout.readline(512))
        self.assertEqual(set(hello), {"port", "token"})
        self.port, self.token = hello["port"], hello["token"]
        self.assertRegex(self.token, "^[0-9a-f]{48}$")
        return proc

    def test_four_single_use_calls_and_rejections_at_the_http_boundary(self):
        proc = self.start()
        first = request([user(FIRST)])
        self.assertIsNone(self.call(first, token="bad"))
        self.assertIsNone(self.call(first, path="/v1/responses"))
        self.assertIsNone(self.call(child("pi")))
        self.assertIsNone(self.call(b'{"stream":true,' + canonical(first).encode()[1:]))
        for changes in (dict(model="other"), dict(stream=1), dict(tools=[]),
                        dict(max_tokens=768), dict(messages=[user(FIRST + "extra")]),
                        dict(messages=[dict(user(FIRST), tool_calls=[])])):
            self.assertIsNone(self.call({**first, **changes}))
        replies = {"select": self.call(first)}
        self.assertEqual(replies["select"], canonical(ANSWERS["select"]))
        self.assertIsNone(self.call(first))
        self.assertIsNone(self.call(request([user("too early")])))
        for changes in (dict(max_tokens=767), dict(max_tokens=768.0), dict(extra=0),
                        dict(messages=[user(PROMPTS["pi"] + " ")])):
            self.assertIsNone(self.call({**child("pi"), **changes}))
        with ThreadPoolExecutor(max_workers=3) as pool:
            a, b, c = pool.map(self.call, [child("pi"), child("codex"), child("pi")])
        self.assertEqual([a, c].count(None), 1)
        replies.update(pi=a or c, codex=b)
        for engine in ("pi", "codex"):
            self.assertEqual(replies[engine], canonical(ANSWERS[engine]))
        wire = report(replies)
        self.assertIsNone(self.call(final(wire, "altered")))
        self.assertIsNone(self.call(final({**wire, "private": "extra"}, replies["select"])))
        last = final(wire, replies["select"])
        self.assertEqual(self.call(last), canonical(ANSWERS["sum"]))
        self.assertIsNone(self.call(last))
        out, err = proc.communicate(timeout=7)
        self.assertEqual(proc.returncode, 0)
        self.assertEqual(err, b"")
        self.assertEqual(json.loads(out), dict(requests=4, forwarded=0, worker_overlap_ms=0,
                                               completed=["select", "pi", "codex", "sum"], redacted=True))

    def test_eof_before_completion_fails_without_claiming_success(self):
        proc = self.start()
        self.assertEqual(self.call(request([user(FIRST)])), canonical(ANSWERS["select"]))
        out, err = proc.communicate(timeout=7)
        self.assertNotEqual(proc.returncode, 0)
        self.assertEqual(err, b"")
        self.assertEqual(json.loads(out), dict(requests=1, forwarded=0, worker_overlap_ms=0,
                                               completed=["select"], redacted=False))

    def test_failed_response_preserves_only_proven_transmissions(self):
        # Replace the transport entirely. Synthetic timestamps cover failure
        # before a request, after a write, and on an invalid model response.
        for times in ([], [10], [10, 25]):
            gateway = Gateway(object())
            stage, messages = gateway.claim(request([user(FIRST)]))

            def simulated(_, _messages, _stop, measured):
                measured.extend(times)
                if len(times) < 2:
                    raise TimeoutError()
                return ['{"unexpected":"private"}']

            with patch("gateway.provider_text", simulated):
                with self.assertRaises((TimeoutError, ValueError)):
                    gateway.respond(None, stage, messages)
            self.assertEqual(gateway.summary(), dict(
                requests=1, forwarded=int(bool(times)), worker_overlap_ms=0,
                completed=[], redacted=False))
        gateway = Gateway(None)
        gateway.timing = dict(pi=[10, 25], codex=[17, 30])
        self.assertEqual(gateway.summary()["worker_overlap_ms"], 8)


if __name__ == "__main__":
    unittest.main()
