"""Verify the six release artifacts and exercise the native package, including offline rebuilds."""
import hashlib
import importlib.util
from pathlib import Path
import platform
import struct
import subprocess
import tempfile
import unittest

spec = importlib.util.spec_from_file_location("package_rg", Path(__file__).with_name("package-rg.py"))
rg = importlib.util.module_from_spec(spec)
spec.loader.exec_module(rg)


class PackageTests(unittest.TestCase):
    def test_matrix(self):
        native = {"Darwin": "apple-darwin", "Linux": "unknown-linux-musl", "Windows": "pc-windows-msvc"}[platform.system()]
        arch = {"arm64": "aarch64", "amd64": "x86_64"}.get(platform.machine().lower(), platform.machine().lower())
        cache = rg.ROOT / "target/rg-cache"
        self.assertEqual(len(rg.PINS["targets"]), 6)
        with tempfile.TemporaryDirectory() as tmp:
            for target, pin in rg.PINS["targets"].items():
                with self.subTest(target=target):
                    root = Path(tmp) / "测试 bundle" / target
                    tool = rg.stage(root, target, cache)
                    self.assertEqual(list(tool.parent.iterdir()), [tool])
                    self.assertTrue((tool.parent.parent / "licenses/rg/LICENSE-MIT").is_file())
                    data = tool.read_bytes()
                    self.assertEqual(hashlib.sha256(data).hexdigest(), pin["sha256"])
                    arm = target.startswith("aarch64-")
                    if "windows" in target:
                        self.assertEqual(tool.name, "rg.exe")
                        pe = struct.unpack_from("<I", data, 60)[0]
                        self.assertEqual(data[pe:pe+4], b"PE\0\0")
                        self.assertEqual(struct.unpack_from("<H", data, pe+4)[0], 0xaa64 if arm else 0x8664)
                    elif "linux" in target:
                        self.assertEqual(data[:4], b"\x7fELF")
                        self.assertEqual(struct.unpack_from("<H", data, 18)[0], 183 if arm else 62)
                        # Static ELF, including static PIE. PT_INTERP would require a host loader.
                        offset = struct.unpack_from("<Q", data, 32)[0]
                        size, count = struct.unpack_from("<HH", data, 54)
                        self.assertNotIn(3, [struct.unpack_from("<I", data, offset+i*size)[0] for i in range(count)])
                    else:
                        self.assertEqual(struct.unpack_from("<II", data), (0xfeedfacf, 0x100000c if arm else 0x1000007))
                    if target == f"{arch}-{native}":
                        self.assertIn("ripgrep " + rg.VERSION, subprocess.check_output([tool, "--version"], timeout=5, text=True))
                        file = root / "sample.bin"
                        file.write_bytes(bytes(16 << 20) + b"Allow WebSearch\0")
                        cmd = [tool, "--no-config", "-a", "-F", "-b", "-o", "--"]
                        self.assertEqual(subprocess.check_output(cmd + ["Allow WebSearch", file], timeout=5).strip(),
                                         b"16777216:Allow WebSearch")
                        self.assertEqual(subprocess.run(cmd + ["Missing", file], timeout=5).returncode, 1)

    def test_corrupt_cache_is_rejected(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            target = "x86_64-pc-windows-msvc"
            archive = root / f"ripgrep-{rg.VERSION}-{target}.zip"
            archive.write_bytes(bytes(rg.PINS["targets"][target]["archive_size"]))
            with self.assertRaises(ValueError):
                rg.stage(root / "bundle", target, root)
            self.assertFalse((root / "bundle").exists())


if __name__ == "__main__":
    unittest.main()
