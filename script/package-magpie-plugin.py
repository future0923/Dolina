#!/usr/bin/env python3
"""Build the Magpie plugin ZIP with portable line endings and executable bits."""
from pathlib import Path
from tempfile import TemporaryDirectory
from zipfile import ZIP_DEFLATED, ZipFile, ZipInfo

root = Path(__file__).resolve().parents[1]
source = root / "plugins" / "magpie-dolina"
output = root / "target" / "magpie-agent-dolina.zip"
output.parent.mkdir(exist_ok=True)
runtime = ("package.json", "agent.js", "README.md", "README.zh-CN.md")
unix = ("安装到 Magpie.command", "install.sh")
windows = ("install.cmd", "install.ps1")
with TemporaryDirectory(dir=output.parent) as work:
    archive = Path(work) / output.name
    with ZipFile(archive, "w") as package:
        for name in runtime + unix + windows:
            path = source / name
            entry = ZipInfo.from_file(path, f"{output.stem}/{name}")
            entry.create_system = 3  # POSIX permissions even when packaged on Windows.
            entry.external_attr = (0o100755 if name in unix else 0o100644) << 16
            data = path.read_bytes().replace(b"\r\n", b"\n")
            if name in windows:
                # Keep the UTF-8 BOM for Windows PowerShell 5.1.
                data = data.replace(b"\n", b"\r\n")
            package.writestr(entry, data, compress_type=ZIP_DEFLATED)
    archive.replace(output)
print(output)
