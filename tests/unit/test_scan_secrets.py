"""Tests for scripts/scan-secrets.py: which files reach gitleaks (a fake one, so no tool is needed).

Run: python -m unittest discover -s tests/unit -p 'test_*.py'
"""

from __future__ import annotations

import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]


class ScanSecretsTest(unittest.TestCase):
    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root, bin_dir = Path(tmp.name) / "repo", Path(tmp.name) / "bin"
        (self.root / "scripts").mkdir(parents=True)
        bin_dir.mkdir()
        shutil.copy2(REPO / "scripts/scan-secrets.py", self.root / "scripts")
        fake = bin_dir / "gitleaks"
        fake.write_text('#!/bin/sh\necho "args $*"\nfind . -type f -exec grep -l "" {} +\ngrep -rq LEAK . && exit 1\nexit 0\n', encoding="utf-8")
        fake.chmod(0o755)
        self.env = {**os.environ, "PATH": f"{bin_dir}{os.pathsep}{os.environ['PATH']}"}

    def git(self, *args: str) -> None:
        subprocess.run(["git", "-C", str(self.root), *args], check=True, capture_output=True)

    def write(self, rel: str, text: str = "text\n") -> None:
        path = self.root / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")

    def scan(self) -> tuple[int, set[str], str]:
        result = subprocess.run([sys.executable, str(self.root / "scripts/scan-secrets.py")], capture_output=True, text=True, check=False, env=self.env)
        lines = result.stdout.splitlines()
        self.assertTrue(result.returncode == 2 or lines[0] == "args dir --no-banner --redact .", result.stdout + result.stderr)
        return result.returncode, {line.removeprefix("./") for line in lines[1:]}, result.stderr

    def test_it_scans_what_can_be_committed_and_nothing_ignored(self):
        self.git("init", "-q")
        self.write(".gitignore", "/target\n.work/\n*.key\n")
        self.write("tracked.txt")
        self.write("deleted.txt")
        self.write("forced.key")
        self.git("add", ".gitignore", "tracked.txt", "deleted.txt", "scripts")
        self.git("add", "-f", "forced.key")
        (self.root / "deleted.txt").unlink()
        self.write("target/debug/out", "LEAK\n")
        self.write("tests/.work/tls.key", "LEAK\n")
        self.write("new dir/ünew file.txt")
        code, seen, _ = self.scan()
        self.assertEqual(code, 0)
        self.assertEqual(seen, {".gitignore", "scripts/scan-secrets.py", "tracked.txt", "forced.key", "new dir/ünew file.txt"})
        # a secret in a new file that nobody added yet, or in a tracked but ignored one, is found
        self.write("new dir/ünew file.txt", "LEAK\n")
        self.assertEqual(self.scan()[0], 1)
        self.write("new dir/ünew file.txt")
        self.write("forced.key", "LEAK\n")
        self.assertEqual(self.scan()[0], 1)

    def test_it_fails_when_git_cannot_list_the_files(self):
        self.env["GIT_CEILING_DIRECTORIES"] = str(self.root.parent)
        code, _, err = self.scan()
        self.assertEqual(code, 2)
        self.assertIn("git cannot list the files", err)


if __name__ == "__main__":
    unittest.main()
