"""scripts/release/check-binary.sh, with recorded forms of `readelf`, `lipo` and `otool` output."""

from __future__ import annotations

import os
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

from support import ROOT, write_stub

READELF = """case "$1" in
  -hW) echo "  Machine:                           {machine}" ;;
  -dW) printf ' 0x0000000000000001 (NEEDED)             Shared library: [%s]\\n' {needed} ;;
  -VW) printf '  0x0010:   Name: %s  Flags: none  Version: 4\\n' {versions} ;;
esac
"""
OTOOL = """case "$1" in
  -l) printf '{load}' ;;
  -L) echo binary:; printf '\\t%s (compatibility version 1.0.0, current version 1.0.0)\\n' {libraries} ;;
esac
"""
BUILD_VERSION = "      cmd LC_BUILD_VERSION\\n  cmdsize 32\\n platform 1\\n    minos {}\\n      sdk 26.5\\n"
VERSION_MIN = "      cmd LC_VERSION_MIN_MACOSX\\n  cmdsize 16\\n  version {}\\n      sdk 26.5\\n"
SYSTEM = "/usr/lib/libSystem.B.dylib"


class CheckBinaryTest(unittest.TestCase):
    def check(self, target: str, stubs: dict[str, str]) -> subprocess.CompletedProcess:
        with tempfile.TemporaryDirectory() as tmp:
            for name, body in stubs.items():
                write_stub(Path(tmp), name, body)
            env = {**os.environ, "PATH": f"{tmp}{os.pathsep}{os.environ['PATH']}"}
            argv = [ROOT / "scripts/release/check-binary.sh", __file__, target]
            return subprocess.run(argv, env=env, capture_output=True, text=True)

    def linux(self, target="x86_64", machine="Advanced Micro Devices X86-64", needed="libc.so.6", versions="GLIBC_2.28"):
        stub = READELF.format(machine=machine, needed=needed, versions=versions)
        return self.check(f"{target}-unknown-linux-gnu", {"readelf": stub})

    def macos(self, load: str, target="aarch64", arch="arm64", libraries=SYSTEM):
        stubs = {"lipo": f"echo {arch}\n", "otool": OTOOL.format(load=load, libraries=libraries)}
        return self.check(f"{target}-apple-darwin", stubs)

    def test_linux_floor(self) -> None:
        done = self.linux(needed="libc.so.6 libgcc_s.so.1", versions="GLIBC_2.2.5 GLIBC_2.9 GLIBC_2.28")
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertIn("needs glibc 2.28", done.stdout)
        self.assertEqual(self.linux("aarch64", "AArch64").returncode, 0)
        for done, message in (
            (self.linux(versions="GLIBC_2.9 GLIBC_2.34"), "needs glibc 2.34"),
            (self.linux(needed="libc.so.6 libssl.so.3"), "needs libssl.so.3"),
            (self.linux("aarch64"), "not built for"),
            (self.linux(versions="none"), "no glibc symbol versions"),
        ):
            self.assertEqual(done.returncode, 1, done.stdout)
            self.assertIn(message, done.stderr)

    def test_macos_floor(self) -> None:
        self.assertEqual(self.macos(BUILD_VERSION.format("11.0")).returncode, 0)
        old = self.macos(VERSION_MIN.format("10.12"), "x86_64", "x86_64")
        self.assertEqual(old.returncode, 0, old.stderr)
        self.assertIn("macOS 10.12", old.stdout)
        for done, message in (
            (self.macos(BUILD_VERSION.format("15.0")), "needs macOS 15.0"),
            (self.macos(BUILD_VERSION.format("11.0"), arch="x86_64"), "not built for"),
            (self.macos(BUILD_VERSION.format("11.0"), libraries=f"{SYSTEM} /opt/homebrew/lib/x.dylib"), "links /opt"),
            (self.macos("nothing"), "no deployment target"),
        ):
            self.assertEqual(done.returncode, 1, done.stdout)
            self.assertIn(message, done.stderr)

    def test_a_failing_inspection_tool_is_never_a_pass(self) -> None:
        """The tool prints everything that would pass, and then fails."""
        good = READELF.format(machine="AArch64", needed="libc.so.6", versions="GLIBC_2.28")
        for option in ("-hW", "-dW", "-VW"):
            done = self.check("aarch64-unknown-linux-gnu", {"readelf": f'{good}[ "$1" != {option} ]\n'})
            self.assertEqual(done.returncode, 1, done.stdout)
            self.assertIn(f"readelf {option} failed", done.stderr)
        good = OTOOL.format(load=BUILD_VERSION.format("11.0"), libraries=SYSTEM)
        for option in ("-l", "-L"):
            stubs = {"lipo": "echo arm64\n", "otool": f'{good}[ "$1" != {option} ]\n'}
            done = self.check("aarch64-apple-darwin", stubs)
            self.assertEqual(done.returncode, 1, done.stdout)
            self.assertIn(f"otool {option} failed", done.stderr)

    def test_a_missing_tool_is_never_a_pass(self) -> None:
        bash = shutil.which("bash")
        for target in ("x86_64-unknown-linux-gnu", "aarch64-apple-darwin"):
            argv = [bash, ROOT / "scripts/release/check-binary.sh", __file__, target]
            done = subprocess.run(argv, env={"PATH": "/nonexistent"}, capture_output=True, text=True)
            self.assertEqual(done.returncode, 1, done.stdout)
            self.assertIn("awk is required", done.stderr)


if __name__ == "__main__":
    unittest.main()
