"""Offline regression for the release-channel check. No gh or package manager needed."""

import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest


class ReleaseChannels(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = root = Path(folder.name)
        self.script = root / "scripts/check-release-channels.py"
        self.script.parent.mkdir()
        shutil.copy(Path(__file__).resolve().parents[1] / self.script.name, self.script)
        self.formula = root / "ifg.rb"
        self.bucket = root / "ifg.json"
        self.mirror = root / "scoop-ifg/bucket/ifg.json"
        self.mirror.parent.mkdir(parents=True)
        base = "https://github.com/lengyuqu/ifg/releases/download/v1.2.3/"
        sums = []
        formula = ['version "1.2.3"']
        for suffix in ("aarch64-apple-darwin.tar.gz", "x86_64-apple-darwin.tar.gz",
                       "aarch64-unknown-linux-musl.tar.gz", "x86_64-unknown-linux-musl.tar.gz",
                       "x86_64-pc-windows-msvc.zip"):
            name = "ifg-1.2.3-" + suffix
            digest = hashlib.sha256(name.encode()).hexdigest()
            (root / name).write_bytes(name.encode())
            sums.append(f"{digest}  {name}")
            if suffix.endswith(".zip"):
                data = {"version": "1.2.3", "bin": "ifg.exe",
                        "architecture": {"64bit": {"url": base + name, "hash": digest}}}
                self.bucket.write_text(json.dumps(data))
                self.mirror.write_text(json.dumps(data))
            else:
                formula.extend([f'url "{base}{name}"', f'sha256 "{digest}"'])
        self.sums = root / "SHA256SUMS"
        self.sums.write_text("\n".join(sums) + "\n")
        self.formula.write_text("\n".join(formula))

    def verify(self, error=None):
        proc = subprocess.run([sys.executable, self.script, "1.2.3", self.root,
                               self.formula, self.bucket], capture_output=True, text=True)
        if error:
            self.assertNotEqual(proc.returncode, 0)
            self.assertIn(error, proc.stderr)
        else:
            self.assertEqual(proc.returncode, 0, proc.stderr)

    def test_stale_channels_can_be_checked_independently_and_retried(self):
        self.verify()
        for path, reason in [(self.formula, "Homebrew"), (self.bucket, "Scoop"),
                             (self.mirror, "in-tree Scoop")]:
            text = path.read_text()
            path.write_text(text.replace("1.2.3", "1.2.2"))
            self.verify(reason)
            path.write_text(text)
        self.verify()

    def test_changed_package_or_checksum_is_rejected(self):
        text = self.sums.read_text()
        self.sums.write_text(text + text)
        self.verify("duplicate")
        self.sums.write_text(text.splitlines()[0])
        self.verify("missing archives")
        self.sums.write_text(text)
        next(self.root.glob("*.zip")).write_bytes(b"changed")
        self.verify("SHA256SUMS mismatch")


if __name__ == "__main__":
    unittest.main()
