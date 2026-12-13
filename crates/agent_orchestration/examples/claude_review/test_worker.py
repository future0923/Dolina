"""Offline checks for the isolated, single-prompt Claude CLI fixture."""

import hashlib
import json
from pathlib import Path
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "managed"))
from claude_worker import MODEL, fixture, unique, verify_request


class ClaudeFixture(unittest.TestCase):
    prompt = json.dumps(dict(agent="role", task="review", inputs={
        "requirements": "超时最多重试两次，同一笔退款始终复用同一幂等键。",
        "history": "Retry with a new key R73"}), ensure_ascii=False)

    def test_no_provider_override_or_extra_inputs(self):
        def line(**changes):
            data = dict(engine="claude", model=MODEL, interrupt=False, prompt=self.prompt)
            data.update(changes)
            return json.dumps(data).encode() + b"\n"

        self.assertEqual(fixture(line()), (self.prompt, False))
        self.assertEqual(fixture(line(interrupt=True)), (self.prompt, True))
        altered = json.loads(self.prompt)
        altered["inputs"]["tests"] = "foreign"
        for patch in (dict(live=True), dict(reply="forged"), dict(model="another"),
                      dict(engine="pi"), dict(interrupt=1), dict(prompt=json.dumps(altered))):
            with self.assertRaises(ValueError):
                fixture(line(**patch))
        with self.assertRaises(ValueError):
            fixture(line()[:-1])

    def test_one_exact_user_message_only(self):
        item = dict(type="text", text=self.prompt, cache_control={"type": "ephemeral"})
        user = dict(role="user", content=[item])
        req = dict(model=MODEL, stream=True, tools=[], messages=[user])
        expected = hashlib.sha256(self.prompt.encode()).hexdigest()
        self.assertEqual(verify_request(req, self.prompt), expected)
        for patch in (dict(model="other"), dict(stream=False), dict(tools=["unexpected"]),
                      dict(messages=[user, user]), dict(messages=[dict(user, role="assistant")]),
                      dict(messages=[dict(user, content=[item, item])])):
            with self.assertRaises(ValueError):
                verify_request(dict(req, **patch), self.prompt)
        for variant in (dict(item, text=self.prompt + " "), dict(item, type="image"),
                        dict(item, extra="unapproved")):
            with self.assertRaises(ValueError):
                verify_request(dict(req, messages=[dict(user, content=[variant])]), self.prompt)

    def test_duplicate_keys_rejected_at_any_level(self):
        for raw in ('{"model":"bad","model":"ok"}', '{"messages":[{"text":"a","text":"b"}]}'):
            with self.assertRaises(ValueError):
                json.loads(raw, object_pairs_hook=unique)


if __name__ == "__main__":
    unittest.main()
