"""pipelines/scripts/install-ferrum-bastion.sh. BASH_UNDER_TEST=/bin/bash runs it with macOS's Bash 3.2."""

from __future__ import annotations

import hashlib
import os
import subprocess
import tarfile
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
INSTALLER = ROOT / "pipelines/scripts/install-ferrum-bastion.sh"
ASSET = "ferrum-bastion-linux-x86_64-9.9.9.tar.gz"


class InstallerTest(unittest.TestCase):
    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.tmp = Path(tmp.name)

    def archive(self, *programs: str) -> Path:
        program = self.tmp / "program"
        program.write_text("#!/bin/sh\necho ferrum-bastion 9.9.9\n")
        program.chmod(0o755)
        path = self.tmp / ASSET
        with tarfile.open(path, "w:gz") as tar:
            for name in programs:
                tar.add(program, arcname=name)
        return path

    def install(self, asset: Path, **env: str) -> subprocess.CompletedProcess:
        settings = {
            "BASTION_VERSION": "v9.9.9",
            "BASTION_ASSET": ASSET,
            "BASTION_SHA256": hashlib.sha256(asset.read_bytes()).hexdigest(),
            "BASTION_LOCAL_ASSET": str(asset),
            "BASTION_BIN_DIR": str(self.tmp / "bin"),
        }
        base = {k: v for k, v in os.environ.items() if k != "GITHUB_PATH"}
        bash = os.environ.get("BASH_UNDER_TEST", "bash")
        return subprocess.run([bash, INSTALLER], env={**base, **settings, **env}, capture_output=True, text=True)

    def test_installs_the_one_program_of_the_archive(self) -> None:
        done = self.install(self.archive("ferrum-bastion-linux-x86_64-9.9.9/ferrum-bastion"))
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertIn("ferrum-bastion 9.9.9", done.stdout)
        self.assertTrue(os.access(self.tmp / "bin/ferrum-bastion", os.X_OK))

    def test_refuses_none_or_several_programs_and_a_wrong_checksum(self) -> None:
        for programs, found in (((), 0), (("a/ferrum-bastion", "b/ferrum-bastion"), 2)):
            done = self.install(self.archive(*programs))
            self.assertEqual(done.returncode, 1)
            self.assertIn(f"found {found}", done.stderr)
        done = self.install(self.archive("a/ferrum-bastion"), BASTION_SHA256="0" * 64)
        self.assertEqual(done.returncode, 1)
        self.assertIn("sha256 mismatch", done.stderr)
        self.assertFalse((self.tmp / "bin").exists())


if __name__ == "__main__":
    unittest.main()
