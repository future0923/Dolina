"""Stage the pinned rg in a fresh installation root. No network at application runtime."""
import argparse
import hashlib
import io
import json
import os
from pathlib import Path
import subprocess
import tarfile
import tempfile
import zipfile

ROOT = Path(__file__).resolve().parent.parent
PINS = json.loads((ROOT / "crates/agent_core/rg.json").read_text())
VERSION = PINS["version"]


def verify(data, pin, prefix=""):
    if len(data) != pin[prefix + "size"] or hashlib.sha256(data).hexdigest() != pin[prefix + "sha256"]:
        raise ValueError("rg size or SHA-256 mismatch")


def download(cache, name, pin):
    archive = cache / name
    if archive.is_file():
        data = archive.read_bytes()
        verify(data, pin, "archive_")
        return data
    url = f"https://github.com/BurntSushi/ripgrep/releases/download/{VERSION}/{name}"
    data = subprocess.check_output(["curl", "-fsSL", "--proto", "=https", "--retry", "2",
                                    "--max-time", "60", "--max-filesize", str(pin["archive_size"]), url])
    verify(data, pin, "archive_")
    cache.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=cache) as tmp:
        staged = Path(tmp) / name
        staged.write_bytes(data)
        staged.replace(archive)
    return data


def stage(root, target, cache):
    pin = PINS["targets"][target]
    win = target.endswith("windows-msvc")
    base = f"ripgrep-{VERSION}-{target}"
    name = "rg.exe" if win else "rg"
    archive = download(cache, base + (".zip" if win else ".tar.gz"), pin)
    # Read only the named regular files. Never unpack archive paths into the bundle.
    reader = zipfile.ZipFile(io.BytesIO(archive)) if win else tarfile.open(fileobj=io.BytesIO(archive))
    with reader:
        def read(member):
            path = base + "/" + member
            if win:
                return reader.read(path)
            if not reader.getmember(path).isfile():
                raise ValueError(path)
            return reader.extractfile(path).read()
        binary = read(name)
        verify(binary, pin)
        notices = {n: read(n) for n in ("LICENSE-MIT", "COPYING", "UNLICENSE")}
    if target.endswith("apple-darwin"):
        root = root / "Contents/Resources"
    elif not win:
        root = root / "libexec/peregrine"
    tools = root / "peregrine-path"
    licenses = root / "licenses/rg"
    tools.mkdir(parents=True, exist_ok=False)
    licenses.mkdir(parents=True, exist_ok=False)
    for file, data in notices.items():
        (licenses / file).write_bytes(data)
    (licenses / "THIRD-PARTY.txt").write_bytes((ROOT / "script/licenses/rg-notices.txt").read_bytes())
    (tools / name).write_bytes(binary)
    (tools / name).chmod(0o755)
    return tools / name


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("target", choices=PINS["targets"])
    parser.add_argument("root", type=Path)
    parser.add_argument("--cache", type=Path, default=os.getenv("PEREGRINE_RG_CACHE", ROOT / "target/rg-cache"))
    args = parser.parse_args()
    print(stage(args.root, args.target, args.cache))
