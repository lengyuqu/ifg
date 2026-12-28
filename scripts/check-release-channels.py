"""Check local copies of both distribution channels against a downloaded release."""

import argparse
import hashlib
import json
from pathlib import Path
import re
import sys

ROOT = Path(__file__).resolve().parents[1]
UNIX = ("aarch64-apple-darwin", "x86_64-apple-darwin",
        "aarch64-unknown-linux-musl", "x86_64-unknown-linux-musl")
WINDOWS = "x86_64-pc-windows-msvc"


def check(version, folder, formula, scoop, mirror):
    if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", version):
        raise ValueError("expected a release version such as 0.16.0")
    prefix = f"https://github.com/lengyuqu/ifg/releases/download/v{version}/"
    unix = [f"ifg-{version}-{arch}.tar.gz" for arch in UNIX]
    windows = f"ifg-{version}-{WINDOWS}.zip"
    expected = set(unix + [windows])
    sums = {}
    for line in (folder / "SHA256SUMS").read_text().splitlines():
        digest, name = line.split()
        name = name.lstrip("*")
        if name in sums or name not in expected:
            raise ValueError(f"duplicate or unexpected archive: {name}")
        if hashlib.sha256((folder / name).read_bytes()).hexdigest() != digest:
            raise ValueError(f"SHA256SUMS mismatch: {name}")
        sums[name] = digest
    if set(sums) != expected:
        raise ValueError(f"missing archives: {sorted(expected - sums.keys())}")
    print("OK: all five release archives")

    errors = []
    text = formula.read_text()
    pairs = re.findall(r'^\s*url "([^"]+)"\s+sha256 "([0-9a-f]{64})"', text, re.M)
    if (re.findall(r'^\s*version "([^"]+)"', text, re.M) != [version]
            or sorted(pairs) != sorted((prefix + n, sums[n]) for n in unix)):
        errors.append("Homebrew version, URLs or checksums")
    else:
        print("OK: Homebrew")
    data = json.loads(scoop.read_bytes())
    arch = data["architecture"]["64bit"]
    if (data["version"] != version or data["bin"] != "ifg.exe"
            or arch["url"] != prefix + windows or arch["hash"] != sums[windows]):
        errors.append("Scoop version, executable, URL or checksum")
    else:
        print("OK: Scoop")
    if json.loads(mirror.read_bytes()) != data:
        errors.append("in-tree Scoop manifest differs from bucket")
    if errors:
        raise ValueError("; ".join(errors))
    print("OK: in-tree Scoop manifest")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("version")
    parser.add_argument("release_dir", type=Path)
    parser.add_argument("formula", type=Path)
    parser.add_argument("scoop", type=Path)
    args = parser.parse_args()
    try:
        check(args.version, args.release_dir, args.formula, args.scoop,
              ROOT / "scoop-ifg/bucket/ifg.json")
    except (OSError, ValueError, KeyError, TypeError) as error:
        sys.exit(f"release channel check failed: {error}")
