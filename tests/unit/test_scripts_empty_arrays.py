"""Scripts that customers run must work with the Bash 3.2 of macOS, where `set -u` refuses to expand an
empty array written as "${array[@]}". Each case here leaves such an array empty.

BASH_UNDER_TEST selects the shell; the default is /bin/bash, which on macOS is that version. No network.

Run: python -m unittest discover -s tests/unit -p 'test_*.py'
"""

from __future__ import annotations

import os
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
BASH = os.environ.get("BASH_UNDER_TEST", "/bin/bash")
# Prints its arguments, one per line in brackets.
RECORDER = "#!/bin/sh\nprintf '[%s]' \"$@\" >> \"$CALLS\"\necho >> \"$CALLS\"\necho '{\"steps\": []}'\n"


class EmptyArrayTest(unittest.TestCase):
    def setUp(self) -> None:
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.dir = Path(temporary.name)

    def run_script(self, script: str, *args: str, **env: str) -> subprocess.CompletedProcess[str]:
        base = {"PATH": f"{self.dir}{os.pathsep}{os.environ['PATH']}", "CALLS": str(self.dir / "calls")}
        return subprocess.run([BASH, str(ROOT / script), *args], env={**base, **env}, cwd=self.dir,
                              capture_output=True, text=True, timeout=60, check=False)

    def test_the_pipeline_plans_without_a_state_directory(self) -> None:
        cli = self.dir / "ferrum-bastion"
        cli.write_text(RECORDER, encoding="utf-8")
        cli.chmod(0o755)
        (self.dir / "ferrum-stack.yaml").write_text("kind: FerrumStack\n", encoding="utf-8")
        done = self.run_script("pipelines/scripts/bastion-plan.sh", "plan.json", BASTION_ENV="staging")
        self.assertEqual(done.returncode, 0, done.stderr)
        # No empty argument either.
        self.assertEqual((self.dir / "calls").read_text(encoding="utf-8").splitlines(),
                         ["[validate]", "[lock][--check]", "[plan][--env][staging][-o][json]"])
        self.assertEqual((self.dir / "plan.json").read_text(encoding="utf-8"), '{"steps": []}\n')

    def test_the_google_cloud_dry_run_works_without_a_secret(self) -> None:
        (self.dir / "user-data").write_text("#cloud-config\n", encoding="utf-8")
        args = ("--project", "p", "--zone", "europe-west1-b", "--name", "edge", "--network", "n", "--subnet", "s",
                "--proxy-cidr", "192.0.2.0/24", "--user-data", "user-data")
        done = self.run_script("cloud-native/gcp/deploy.sh", *args)
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertIn("+ gcloud compute instances create edge-edge", done.stdout)
        self.assertNotIn("add-iam-policy-binding", done.stdout)
        done = self.run_script("cloud-native/gcp/deploy.sh", *args, "--secret", "projects/p/secrets/jwt")
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertEqual(done.stdout.count("add-iam-policy-binding jwt "), 1)


if __name__ == "__main__":
    unittest.main()
