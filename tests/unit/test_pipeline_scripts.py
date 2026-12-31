"""Tests for pipelines/scripts/{bastion-plan,bastion-deploy,cluster-login}.sh (no network, no Docker).

These scripts are the gate between a human approval and a deployment: `bastion-deploy.sh` may only deploy
the plan that was approved. A stub `ferrum-bastion` records how it was called; `jq` is the real one.

Run: python -m unittest discover -s tests/unit -p 'test_*.py'
"""

from __future__ import annotations

import json
import os
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

SCRIPTS = Path(__file__).resolve().parents[2] / "pipelines" / "scripts"

# Records its arguments, separated by |, and its working directory; `plan` prints $STUB/plan.json. FAIL names the command that
# exits with status 5.
BASTION = """#!/bin/sh
(IFS='|'; printf '%s\\n' "$*") >> "$STUB/calls"
pwd >> "$STUB/dirs"
for arg in "$@"; do
  if [ "$arg" = "${FAIL:-}" ]; then echo "stub: $arg failed" >&2; exit 5; fi
  if [ "$arg" = plan ]; then cat "$STUB/plan.json"; fi
done
"""
RECORDER = """#!/bin/sh
printf '%s' "${0##*/}" >> "$STUB/calls"
for arg in "$@"; do printf '|%s' "$arg" >> "$STUB/calls"; done
printf '\\n' >> "$STUB/calls"
if [ "${FAIL:-}" = "${0##*/}" ]; then exit 1; fi
"""


def plan(action: str = "deploy", digest: str = "sha256:aa") -> dict:
    return {"kind": "Plan", "environment": "staging", "lockDigest": "sha256:11", "renderDigest": digest, "steps": [
        {"id": "eu/edge", "target": "eu", "action": action, "ownership": "managed", "destructive": False}]}


class ScriptTest(unittest.TestCase):
    def setUp(self) -> None:
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.dir = Path(temporary.name).resolve()
        self.stack = self.dir / "a stack"
        self.stack.mkdir()
        (self.stack / "ferrum-stack.yaml").write_text("kind: FerrumStack\n", encoding="utf-8")
        self.bin = self.dir / "bin"
        self.bin.mkdir()
        self.program("ferrum-bastion", BASTION)

    def program(self, name: str, text: str) -> None:
        (self.bin / name).write_text(text, encoding="utf-8")
        (self.bin / name).chmod(0o755)

    def run_script(self, script: str, *args: str, **env: str) -> subprocess.CompletedProcess[str]:
        base = {"PATH": f"{self.bin}{os.pathsep}{os.environ['PATH']}", "HOME": str(self.dir),
                "TMPDIR": str(self.dir), "STUB": str(self.dir), "STACK_DIR": str(self.stack)}
        return subprocess.run(["bash", str(SCRIPTS / script), *args], env={**base, **env}, cwd=self.dir,
                              capture_output=True, text=True, timeout=60, check=False)

    def calls(self) -> list[str]:
        path = self.dir / "calls"
        return path.read_text(encoding="utf-8").splitlines() if path.exists() else []


@unittest.skipUnless(shutil.which("jq"), "jq is not installed")
class DeployTest(ScriptTest):
    def setUp(self) -> None:
        super().setUp()
        (self.dir / "plan.json").write_text(json.dumps(plan()), encoding="utf-8")
        # The same plan, with other whitespace and another order of the keys.
        reordered = dict(reversed(plan().items()))
        (self.dir / "approved.json").write_text(json.dumps(reordered, indent=4), encoding="utf-8")

    def deploy(self, approved: str = "approved.json", **env: str) -> subprocess.CompletedProcess[str]:
        return self.run_script("bastion-deploy.sh", approved, **{"BASTION_ENV": "staging", **env})

    def test_the_approved_plan_is_deployed_and_then_verified(self) -> None:
        done = self.deploy()
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertEqual(self.calls(), [
            "lock|--check",
            "plan|--env|staging|-o|json",
            "deploy|--env|staging|--confirm|staging|--non-interactive",
            "verify|--env|staging|--non-interactive",
        ])
        # `approved.json` was relative to the caller; the CLI runs in the directory of the stack.
        dirs = (self.dir / "dirs").read_text(encoding="utf-8").splitlines()
        self.assertEqual(set(dirs), {str(self.stack)})

    def test_every_command_uses_the_shared_state_directory(self) -> None:
        done = self.deploy(BASTION_STATE_DIR=str(self.dir / "shared state"))
        self.assertEqual(done.returncode, 0, done.stderr)
        state = f"--state-dir|{self.dir}/shared state"
        self.assertEqual(self.calls(), [
            f"{state}|lock|--check",
            f"{state}|plan|--env|staging|-o|json",
            f"{state}|deploy|--env|staging|--confirm|staging|--non-interactive",
            f"{state}|verify|--env|staging|--non-interactive",
        ])

    def test_a_plan_that_changed_since_the_approval_is_not_deployed(self) -> None:
        # The steps can be the same while a rendered file or the resources document is not.
        for changed, shown in ((plan("infra-destroy"), "infra-destroy"), (plan(digest="sha256:bb"), "sha256:bb")):
            with self.subTest(shown=shown):
                (self.dir / "calls").unlink(missing_ok=True)
                (self.dir / "plan.json").write_text(json.dumps(changed), encoding="utf-8")
                done = self.deploy()
                self.assertEqual(done.returncode, 1, done.stdout)
                self.assertIn("The plan changed since it was approved", done.stderr)
                self.assertIn(shown, done.stderr)
                self.assertEqual([c.split("|")[0] for c in self.calls()], ["lock", "plan"])

    def test_two_plans_that_hold_nothing_are_not_an_approval(self) -> None:
        # Two empty files are equal, and two that are not JSON must not become so.
        for text in ("", "not json"):
            with self.subTest(text=text):
                for name in ("plan.json", "approved.json"):
                    (self.dir / name).write_text(text, encoding="utf-8")
                self.assertNotEqual(self.deploy().returncode, 0)
                self.assertFalse([c for c in self.calls() if c.startswith("deploy")])

    def test_a_failing_step_stops_the_ones_after_it(self) -> None:
        expected = {"lock": ["lock"], "plan": ["lock", "plan"], "deploy": ["lock", "plan", "deploy"]}
        for command, reached in expected.items():
            with self.subTest(command=command):
                (self.dir / "calls").unlink(missing_ok=True)
                done = self.deploy(FAIL=command)
                self.assertEqual(done.returncode, 5, done.stderr)
                self.assertEqual([c.split("|")[0] for c in self.calls()], reached)

    def test_a_deployment_that_fails_verification_is_not_a_success(self) -> None:
        self.assertEqual(self.deploy(FAIL="verify").returncode, 5)

    def test_unusable_input_is_refused_before_anything_runs(self) -> None:
        for name in ("Prod", "prod;id", "prod --ignore-maintenance-window", "-prod", "prod-", "a" * 41, ""):
            with self.subTest(environment=name):
                self.assertNotEqual(self.deploy(BASTION_ENV=name).returncode, 0)
        self.assertIn("not found", self.deploy("absent.json").stderr)
        self.assertEqual(self.calls(), [])


@unittest.skipUnless(shutil.which("jq"), "jq is not installed")
class PlanTest(ScriptTest):
    def setUp(self) -> None:
        super().setUp()
        (self.dir / "plan.json").write_text(json.dumps(plan()), encoding="utf-8")

    def plan(self, **env: str) -> subprocess.CompletedProcess[str]:
        settings = {"BASTION_ENV": "staging", "BASTION_STATE_DIR": str(self.dir / "state"), **env}
        return self.run_script("bastion-plan.sh", "out.json", **settings)

    def test_the_plan_is_written_for_a_valid_stack_with_a_current_lock(self) -> None:
        summary = self.dir / "summary.md"
        summary.write_text("earlier\n", encoding="utf-8")
        done = self.plan(GITHUB_STEP_SUMMARY=str(summary))
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertEqual(self.calls(), [
            "validate", "lock|--check", f"--state-dir|{self.dir}/state|plan|--env|staging|-o|json"])
        self.assertEqual(json.loads((self.dir / "out.json").read_text(encoding="utf-8")), plan())
        text = summary.read_text(encoding="utf-8")
        self.assertTrue(text.startswith("earlier\n"))
        self.assertIn("| eu/edge | eu | deploy | managed | false |", text)

    def test_nothing_is_planned_for_an_invalid_stack_or_a_stale_lock(self) -> None:
        for command in ("validate", "lock"):
            with self.subTest(command=command):
                self.assertEqual(self.plan(FAIL=command).returncode, 5)
                self.assertFalse((self.dir / "out.json").exists())
        self.assertFalse([c for c in self.calls() if "|plan|" in c])


class ClusterLoginTest(ScriptTest):
    def setUp(self) -> None:
        super().setUp()
        for name in ("aws", "az", "kubelogin", "kubectl"):
            self.program(name, RECORDER)

    def login(self, **env: str) -> subprocess.CompletedProcess[str]:
        settings = {"CLUSTER_NAME": "edge prod", "CLUSTER_LOCATION": "eu-west-1", "KUBE_CONTEXT": "prod-eu"}
        return self.run_script("cluster-login.sh", **{**settings, **env})

    def test_the_context_gets_the_name_that_the_stack_uses(self) -> None:
        self.assertEqual(self.login(CLUSTER_LOGIN="eks").returncode, 0)
        self.assertEqual(self.login(CLUSTER_LOGIN="aks").returncode, 0)
        check = "kubectl|config|get-contexts|prod-eu"
        self.assertEqual(self.calls(), [
            "aws|eks|update-kubeconfig|--name|edge prod|--region|eu-west-1|--alias|prod-eu",
            check,
            "az|aks|get-credentials|--resource-group|eu-west-1|--name|edge prod|--context|prod-eu"
            "|--overwrite-existing",
            "kubelogin|convert-kubeconfig|-l|azurecli",
            check,
        ])

    def test_a_missing_context_or_an_unknown_provider_fails(self) -> None:
        done = self.login(CLUSTER_LOGIN="eks", FAIL="kubectl")
        self.assertNotEqual(done.returncode, 0)
        self.assertNotIn("ready", done.stdout)
        (self.dir / "calls").unlink()
        for env in ({"CLUSTER_LOGIN": "gke"}, {}, {"CLUSTER_LOGIN": "eks", "KUBE_CONTEXT": ""}):
            with self.subTest(env=env):
                self.assertNotEqual(self.login(**env).returncode, 0)
        self.assertEqual(self.calls(), [])


if __name__ == "__main__":
    unittest.main()
