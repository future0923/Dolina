"""Offline request-boundary tests. No CLI, account profile or network access."""
import hashlib
import json
from pathlib import Path
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent))
from relay import PI_MODEL, canonical, project_request, queue_fixture, unique_keys, verify_request


class ProjectRelay(unittest.TestCase):
    prompt = json.dumps(dict(agent="review", task="inspect",
                             inputs={"file": "文档\n@path \u00e9"}), ensure_ascii=False)
    req = dict(engine="pi", model=PI_MODEL, prompt=prompt, reply="REPLY_ONLY")

    def test_reply_is_separate_and_the_route_is_fixed(self):
        self.assertEqual(project_request(self.req), (self.prompt, "REPLY_ONLY"))
        for changes in (dict(model="default"), dict(engine="other"), dict(live=True),
                        dict(reply=" "), dict(reply="a" * 65537),
                        dict(prompt='{"agent":"a","task":"b","inputs":{},"tools":["x"]}')):
            with self.assertRaises(ValueError):
                project_request({**self.req, **changes})

    def test_exact_cli_user_text_only(self):
        digest = hashlib.sha256(self.prompt.encode()).hexdigest()
        metadata = dict(role="user", content=[dict(
            type="input_text", text="<environment_context>ignored</environment_context>"
        )])
        for engine in ("pi", "codex"):
            def verify(content, extra=None):
                items = [metadata] if engine == "codex" else []
                items.append(dict(role="user", content=content))
                if extra:
                    items.append(extra)
                body = dict(model=PI_MODEL, stream=True)
                body["messages" if engine == "pi" else "input"] = items
                return verify_request(engine, self.prompt, body)

            self.assertEqual(verify(self.prompt), digest)
            self.assertEqual(verify([dict(type="text", text=self.prompt)]), digest)
            for bad in (self.prompt + " ", self.prompt.replace("\u00e9", "e\u0301"),
                        self.req["reply"], [dict(type="image", text=self.prompt)],
                        [dict(type="text", text=self.prompt), dict(type="text", text="")]):
                with self.assertRaises(ValueError):
                    verify(bad)
            with self.assertRaises(ValueError):
                verify(self.prompt, dict(role="user", content="another turn"))


class QueueFixture(unittest.TestCase):
    @staticmethod
    def request(engine):
        key = {"pi": "patch", "codex": "tests"}[engine]
        prompt = canonical(dict(
            agent="你是并发配置审查员。仅返回一个合法 JSON 对象，不要代码围栏、解释或额外字段。",
            task=f"总额度由 requirements 指定。将 {key} 的并发数加一，上限为总额度的一半。返回的根对象仅含一个字段 changes，值为数组，唯一元素的 input 是 {key}，text 是新的十进制数值字符串，末尾含一个换行符。input 必须逐字写成字符串「{key}」。假设结果为 73，示例为 {{\"changes\":[{{\"input\":\"{key}\",\"text\":\"73\\n\"}}]}}。73 仅作格式演示，请自行计算实际结果。",
            inputs={"requirements": "10\n", key: "4\n"},
        ))
        return dict(engine=engine, model=PI_MODEL, prompt=prompt)

    def test_exact_rust_host_frames_and_cli_messages(self):
        for engine, expected in (
            ("pi", "b831135e2aedc6b355dc727c4ce3d5d06e5731361457f39833a80d8143a77468"),
            ("codex", "d0965a08dccf8ab6e8594ef57154e7aee956d2b66f4aac86a342f77353008900"),
        ):
            req = self.request(engine)
            line = canonical(req).encode() + b"\n"
            self.assertEqual(hashlib.sha256(line).hexdigest(), expected)
            self.assertEqual(queue_fixture(line), (engine, req["prompt"]))
            with self.assertRaises(ValueError):
                project_request(req)
            msg = dict(role="user", content=req["prompt"])
            body = dict(model=PI_MODEL, stream=True)
            body["messages" if engine == "pi" else "input"] = [msg]
            self.assertEqual(verify_request(engine, req["prompt"], body),
                             hashlib.sha256(req["prompt"].encode()).hexdigest())
            msg["content"] += "x"
            with self.assertRaises(ValueError):
                verify_request(engine, req["prompt"], body)

    def test_extra_data_tampering_and_ambiguous_encodings_are_rejected(self):
        for engine, other in (("pi", "codex"), ("codex", "pi")):
            req = self.request(engine)
            prompt = req["prompt"]
            for changes in (
                dict(engine=other), dict(model="other"), dict(reply="mock"),
                dict(prompt=prompt + " "), dict(prompt=prompt.replace("审", "外")),
                dict(prompt=prompt.replace("10", "11")),
                dict(prompt=prompt.replace("4", "7")),
                dict(prompt=self.request(other)["prompt"]),
                dict(prompt=prompt.replace('"inputs":{', '"inputs":{"other":"x",')),
                dict(prompt=prompt.replace('"inputs":{', '"inputs":{},"inputs":{')),
            ):
                with self.assertRaises(ValueError):
                    queue_fixture(canonical({**req, **changes}).encode() + b"\n")
            line = canonical(req).encode() + b"\n"
            for bad in (b" " + line, line[:-1], line + b"\n", b'{"engine":"pi",' + line[1:]):
                with self.assertRaises(ValueError):
                    queue_fixture(bad)
        with self.assertRaises(ValueError):
            json.loads('{"input":[{"text":"extra","text":"expected"}]}',
                       object_pairs_hook=unique_keys)


if __name__ == "__main__":
    unittest.main()
