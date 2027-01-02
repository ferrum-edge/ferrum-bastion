"""tests/integration/ansible/containers.sh installs services on the machine it runs on, so it must refuse every
machine but a GitHub-hosted runner before it starts any program. The environment of each case is complete: these
tests run on such runners too.

Run: python -m unittest discover -s tests/unit -p 'test_*.py'
"""

from __future__ import annotations

import subprocess
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().parents[2] / "tests/integration/ansible/containers.sh"


class GuardTest(unittest.TestCase):
    def test_it_refuses_other_machines_before_it_starts_a_program(self) -> None:
        for env in (
            {},
            {"GITHUB_ACTIONS": "true"},
            {"RUNNER_ENVIRONMENT": "github-hosted"},
            {"GITHUB_ACTIONS": "true", "RUNNER_ENVIRONMENT": "self-hosted"},
            {"GITHUB_ACTIONS": "false", "RUNNER_ENVIRONMENT": "github-hosted"},
        ):
            with self.subTest(env=env), tempfile.TemporaryDirectory() as empty:
                # With nothing on PATH, a program that the script starts shows up as "command not found".
                done = subprocess.run(["/bin/bash", str(SCRIPT)], env={**env, "PATH": empty}, cwd=empty,
                                      capture_output=True, text=True, timeout=60, check=False)
                self.assertEqual(done.returncode, 2, done.stderr)
                lines = done.stderr.splitlines()
                self.assertTrue(lines and all(line.startswith("[ansible-containers] ") for line in lines), done.stderr)
                self.assertIn("refusing to run", lines[0])


if __name__ == "__main__":
    unittest.main()
