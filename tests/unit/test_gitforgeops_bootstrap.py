"""Tests for the --stack input of gitops/gitforgeops/bootstrap.sh (dry run: no network, no Docker).

Run: python -m unittest discover -s tests/unit -p 'test_*.py'
"""

from __future__ import annotations

import os
import subprocess
import sys
import unittest
from pathlib import Path

GITFORGEOPS = Path(__file__).resolve().parents[2] / "gitops" / "gitforgeops"
FIXTURES = GITFORGEOPS / "tests" / "fixtures"


def plan(fixture: str, *args: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        ["bash", str(GITFORGEOPS / "bootstrap.sh"), "--stack", str(FIXTURES / fixture),
         "--gateway-url", "https://admin.acme.example:9443", *args],
        env={**os.environ, "BASTION_PYTHON": sys.executable},
        capture_output=True, text=True, timeout=60, check=False,
    )


class NamespaceTest(unittest.TestCase):
    def test_the_plan_uses_the_namespace_of_the_stack(self) -> None:
        done = plan("stack-gateway-namespace.yaml")
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertIn("exclusive over namespace 'team-a'", done.stdout)
        self.assertIn("namespaces: [team-a]", done.stdout)
        self.assertIn("mkdir -p overlays/prod/team-a/proxies", done.stdout)
        self.assertNotIn("overlays/prod/ferrum/", done.stdout)
        self.assertNotIn("--namespace", done.stderr)

    def test_a_namespace_flag_equal_to_the_stack_is_accepted(self) -> None:
        done = plan("stack-gateway-namespace.yaml", "--namespace", "team-a")
        self.assertEqual(done.returncode, 0, done.stderr)

    def test_a_namespace_flag_that_contradicts_the_stack_is_refused(self) -> None:
        # The default is refused like any other name: it was given explicitly.
        for namespace in ("other", "ferrum"):
            with self.subTest(namespace=namespace):
                done = plan("stack-gateway-namespace.yaml", "--namespace", namespace)
                self.assertEqual(done.returncode, 2, done.stdout)
                self.assertIn(f"--namespace '{namespace}' contradicts", done.stderr)

    def test_a_stack_without_a_namespace_leaves_the_flag_and_the_default(self) -> None:
        done = plan("stack-gateway.yaml")
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertIn("mkdir -p overlays/prod/ferrum/proxies", done.stdout)
        done = plan("stack-gateway.yaml", "--namespace", "team-b")
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertIn("mkdir -p overlays/prod/team-b/proxies", done.stdout)


if __name__ == "__main__":
    unittest.main()
