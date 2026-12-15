#!/usr/bin/env python3
"""Stage a draft for review without modifying the community repository or publishing."""
from pathlib import Path
import json
import shutil
import tempfile

root = Path(__file__).resolve().parents[1]
source = root / "plugins" / "magpie-dolina"
target = root / "target"
target.mkdir(exist_ok=True)
stage = Path(tempfile.mkdtemp(prefix="magpie-market-", dir=target))
package = stage / "packages" / "dolina"
package.mkdir(parents=True)


def write_json(path, value):
    path.write_text(json.dumps(value, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")


manifest = json.loads((source / "package.json").read_text(encoding="utf-8"))
manifest.pop("private")
manifest.update(name="@magpie-community/agent-dolina",
                files=["agent.js", "README.md", "README.zh-CN.md"],
                keywords=["magpie", "magpie-agent", "dolina", "llm-gateway"])
write_json(package / "package.json", manifest)
for name in ("agent.js", "agent.test.mjs"):
    shutil.copyfile(source / name, package / name)
for name, heading in (("README.md", "## Installing from a ZIP"), ("README.zh-CN.md", "## 从 ZIP 安装")):
    # A store installation has no ZIP installer.
    contents = (source / name).read_text(encoding="utf-8").split(heading)[0]
    lines = [line.split(" The ZIP installers")[0].split("使用下方 ZIP")[0] for line in contents.splitlines()]
    (package / name).write_text("\n".join(lines).rstrip() + "\n", encoding="utf-8")
write_json(stage / "registry.entry.json", {
    "package": manifest["name"], "name": "Dolina", "kind": "agent", "community": True,
    "icon": manifest["magpie"]["icon"],
    "summary": {"en": manifest["description"],
                "zh": "在 Dolina 中让 Pi、Codex、Claude Code、OpenCode 和 Gemini CLI 共用 Magpie 的模型，自动同步模型列表、推理档位和价格。"},
})
print(stage)
