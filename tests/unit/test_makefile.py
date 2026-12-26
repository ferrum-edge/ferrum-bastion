"""`make check` must not report success over a failed step, with GNU Make 3.81 (macOS) either.

Run: python -m unittest discover -s tests/unit -p 'test_*.py'
"""

from __future__ import annotations

import os
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]


def script(path: Path, body: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(f"#!/bin/sh\n{body}\n", encoding="utf-8")
    path.chmod(0o755)


class MakefileTest(unittest.TestCase):
    def test_one_failing_provider_fails_the_terraform_tests(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            shutil.copy(REPO / "Makefile", root)
            script(root / "bin/tofu", "exit 0")
            env = {**os.environ, "PATH": f"{root}/bin:{os.environ['PATH']}", "TOFU": "tofu"}
            for failing in ("aws", "azure", "gcp", None):
                for cloud in ("aws", "azure", "gcp"):
                    script(root / f"tests/terraform/{cloud}/run.sh", f"exit {int(cloud == failing)}")
                result = subprocess.run(["make", "test-terraform"], cwd=root, env=env, capture_output=True, text=True, check=False)
                self.assertEqual(result.returncode != 0, failing is not None, f"{failing}: {result.stdout}{result.stderr}")


if __name__ == "__main__":
    unittest.main()
