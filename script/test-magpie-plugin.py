#!/usr/bin/env python3
"""Exercise a packaged installer against Magpie using an isolated home."""
import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import zipfile

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("archive", type=Path)
parser.add_argument("magpie", type=Path)
parser.add_argument("mode", choices=["mac", "linux", "windows", "pwsh"])
args = parser.parse_args()
magpie = args.magpie.resolve(strict=True)
name = "magpie-agent-dolina"
runtime = ("package.json", "agent.js", "README.md", "README.zh-CN.md")

with tempfile.TemporaryDirectory() as tmp:
    base = Path(tmp).resolve()
    home = base / "测试 用户"
    home.mkdir()
    downloads = base / "Plugin 下载"
    dest = home / ".dolina" / name
    gateway = dest.parent / "magpie.json"
    env = dict(os.environ, HOME=str(home), USERPROFILE=str(home), CFFIXED_USER_HOME=str(home),
               APPDATA=str(home / "AppData/Roaming"), LOCALAPPDATA=str(home / "AppData/Local"),
               XDG_CONFIG_HOME=str(home / ".config"), XDG_DATA_HOME=str(home / ".local/share"),
               XDG_CACHE_HOME=str(home / ".cache"), DOLINA_NO_PAUSE="1", NO_COLOR="1")
    if args.mode == "linux":
        local = home / ".local/bin"
        local.mkdir(parents=True)
        (local / "magpie").symlink_to(magpie)
        env.pop("MAGPIE_BIN", None)
        env["PATH"] = "/usr/bin:/bin"
    else:
        env["MAGPIE_BIN"] = str(magpie)

    def run(*cmd):
        result = subprocess.run(cmd, env=env, cwd=home, capture_output=True, timeout=120)
        if result.returncode:
            print(result.stderr.decode("utf-8", errors="replace"), flush=True)
            result.check_returncode()
        return result.stdout

    def cli(*cmd):
        return run(magpie, *cmd)

    def check_registration():
        entries = json.loads(cli("plugin", "list", "--json"))["plugins"]
        assert len(entries) == 1 and Path(entries[0]["spec"]) == dest
        assert not entries[0].get("off")
        assert b"Dolina" in cli("agents")

    # Copy the ZIP so the test deletes only its own disposable download.
    downloads.mkdir()
    archive = downloads / args.archive.name
    shutil.copyfile(args.archive, archive)
    with zipfile.ZipFile(archive) as package:
        package.extractall(downloads)
        for filename in ("安装到 Magpie.command", "install.sh"):
            assert package.getinfo(f"{name}/{filename}").external_attr >> 16 & 0o111
            (downloads / name / filename).chmod(0o755)
        assert package.read(f"{name}/install.ps1").startswith(b"\xef\xbb\xbf")
        assert b"\r\n" in package.read(f"{name}/install.cmd")
    source = downloads / name
    install = {
        "mac": [source / "安装到 Magpie.command"],
        "linux": ["sh", source / "install.sh"],
        "pwsh": ["pwsh", "-NoProfile", "-NonInteractive", "-File", source / "install.ps1"],
        "windows": ["cmd.exe", "/d", "/c", source / "install.cmd"],
    }[args.mode]
    assert not dest.parent.exists()
    # Never report a successful migration when the GUI still uses a download.
    cli("plugin", "add", source)
    conflict = subprocess.run(install, env=env, cwd=home, capture_output=True)
    assert conflict.returncode != 0 and not dest.exists()
    assert Path(json.loads(cli("plugin", "list", "--json"))["plugins"][0]["spec"]) == source
    cli("plugin", "rm", source)
    run(*install)
    check_registration()
    assert not gateway.exists()
    original = {"selected": "original", "user": {"untouched": True}}
    gateway.write_text(json.dumps(original))
    # Manually supplied model names, no upstream keys or model invocations.
    cli("provider", "add", "pgtest", "url=http://127.0.0.1:9/v1", "key=fixture", "models=one,two")
    cli("dolina", "pgtest/one")
    cli("dolina", "effort", "high")
    cli("provider", "add", "pgextra", "url=http://127.0.0.1:9/v1", "key=fixture-2", "models=three")
    def catalog():
        return {m["id"] for m in json.loads(gateway.read_bytes())["models"]}
    assert catalog() == {"pgtest/one", "pgtest/two", "pgextra/three"}
    cli("provider", "rm", "pgextra")
    assert catalog() == {"pgtest/one", "pgtest/two"}
    before = gateway.read_bytes()
    assert json.loads(before)["selected"] == "pgtest/one"
    (dest / "README.md").write_text("old plugin")
    run(*install)
    check_registration()
    assert gateway.read_bytes() == before
    for filename in runtime:
        assert (dest / filename).read_bytes() == (source / filename).read_bytes()
    cli("plugin", "off", dest)
    run(*install)
    assert json.loads(cli("plugin", "list", "--json"))["plugins"][0]["off"]
    cli("plugin", "on", dest)
    shutil.rmtree(downloads)
    check_registration()
    cli("dolina", "pgtest/two")
    assert json.loads(gateway.read_bytes())["selected"] == "pgtest/two"
    cli("dolina", "disconnect")
    assert json.loads(gateway.read_bytes()) == original
    print(args.mode, "passed conflict, install, upgrade, disabled, delete downloads, automatic add/remove, effort, switch and restore")
