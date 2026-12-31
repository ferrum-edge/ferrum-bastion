"""Tests for the --stack input of gitops/gitforgeops/bootstrap.sh (dry run: no network, no Docker).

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

GITFORGEOPS = Path(__file__).resolve().parents[2] / "gitops" / "gitforgeops"
FIXTURES = GITFORGEOPS / "tests" / "fixtures"


TARGETS = "      targets:\n        - {name: local, type: compose}\n"
OVERRIDE = "      overrides: {products: {edge: {namespace: team-b}}}\n"
# `spec.environments` in which prod is deployed with the Edge namespace team-b.
OVERRIDES = {
    "direct": "    - name: prod\n" + OVERRIDE + TARGETS,
    "inherited": "    - name: prod\n      inherits: middle\n" + TARGETS
                 + "    - name: middle\n      inherits: base\n" + TARGETS
                 + "    - name: base\n" + OVERRIDE + TARGETS,
}
FLEETS = (
    ("aws", "aws-vm-fleet", "ferrum_namespace"),
    ("azure", "azure-vmss-fleet", "namespace"),
    ("gcp", "gcp-mig-fleet", "namespace"),
)


def fleet(provider: str, blueprint: str, variables: str, ownership: str = "managed") -> str:
    """The targets of an environment: one instance fleet."""
    return ("      targets:\n        - name: gateways\n          type: vm\n          infrastructure:\n"
            f"            {{provider: {provider}, ownership: {ownership}, blueprint: {blueprint}, "
            f"variables: {{{variables}}}}}\n")


def plan(fixture: str | Path, *args: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        ["bash", str(GITFORGEOPS / "bootstrap.sh"), "--stack", str(FIXTURES / fixture),
         "--gateway-url", "https://admin.acme.example:9443", *args],
        env={**os.environ, "BASTION_PYTHON": sys.executable},
        capture_output=True, text=True, timeout=60, check=False,
    )


class NamespaceTest(unittest.TestCase):
    def setUp(self) -> None:
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.dir = Path(temporary.name)

    def plan_of(self, environments: str, *args: str, requested: str = "[prod]") -> subprocess.CompletedProcess[str]:
        """The plan for the fixture's stack (namespace team-a, exclusive) with other environments."""
        text = (FIXTURES / "stack-gateway-namespace.yaml").read_text(encoding="utf-8")
        head, _ = text.split("  environments:\n    - name: prod\n")
        stack = self.dir / "ferrum-stack.yaml"
        stack.write_text(head.replace("environments: [prod]", f"environments: {requested}")
                         + "  environments:\n" + environments, encoding="utf-8")
        shutil.rmtree(self.dir / "plan", ignore_errors=True)
        return plan(stack, "--out", str(self.dir / "plan"), *args)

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

    def test_an_environment_with_another_namespace_stops_the_plan(self) -> None:
        for name, environments in OVERRIDES.items():
            with self.subTest(override=name):
                done = self.plan_of(environments)
                self.assertEqual(done.returncode, 2, done.stdout)
                self.assertIn("environment 'prod' has the Edge namespace 'team-b'", done.stderr)
                self.assertIn("of the stack is 'team-a'", done.stderr)
                self.assertIn("pass --namespace team-b", done.stderr)
                self.assertNotIn("team-a/", done.stdout)
                self.assertFalse((self.dir / "plan").exists())

    def test_an_override_does_not_hide_an_invalid_chain(self) -> None:
        # The CLI refuses these stacks (BST-1011), whether or not an environment names its own namespace.
        own = "      overrides: {products: {edge: {namespace: team-a}}}\n" + TARGETS
        for chain in ("    - name: prod\n      inherits: prod\n" + own,
                      "    - name: prod\n      inherits: absent\n" + own,
                      "    - name: prod\n      inherits: dev\n" + own + "    - name: dev\n      inherits: prod\n" + own):
            with self.subTest(chain=chain):
                done = self.plan_of(chain)
                self.assertNotEqual(done.returncode, 0, done.stdout)
                self.assertIn("environment prod: inherits a cycle or an unknown environment", done.stderr)
                self.assertFalse((self.dir / "plan").exists())

    def test_an_empty_inherits_is_refused_as_the_cli_does(self) -> None:
        # BST-1001. `prod` has no namespace of its own, so without the refusal it silently gets the stack's.
        for value in ("", " null", " ~"):
            with self.subTest(value=value):
                done = self.plan_of(f"    - name: prod\n      inherits:{value}\n" + TARGETS)
                self.assertNotEqual(done.returncode, 0, done.stdout)
                self.assertIn("environment prod: inherits has no value", done.stderr)

    def test_the_namespace_of_all_requested_environments_is_accepted(self) -> None:
        for name, environments in OVERRIDES.items():
            with self.subTest(override=name):
                done = self.plan_of(environments, "--namespace", "team-b")
                self.assertEqual(done.returncode, 0, done.stderr)
                self.assertIn("namespaces: [team-b]", done.stdout)
                self.assertIn("mkdir -p overlays/prod/team-b/proxies", done.stdout)
                # The value of the stack itself is wrong for this environment.
                done = self.plan_of(environments, "--namespace", "team-a")
                self.assertEqual(done.returncode, 2, done.stdout)
                self.assertIn("environment 'prod' has the Edge namespace 'team-b'", done.stderr)

    def test_environments_with_different_namespaces_cannot_share_a_plan(self) -> None:
        both = "[prod, dev]"
        for flag in ((), ("--namespace", "team-a"), ("--namespace", "team-b")):
            with self.subTest(flag=flag):
                done = self.plan_of(OVERRIDES["direct"] + "    - name: dev\n" + TARGETS, *flag, requested=both)
                self.assertEqual(done.returncode, 2, done.stdout)
                self.assertIn("without --stack, once per namespace", done.stderr)

    def test_an_environment_the_stack_does_not_have_needs_one_namespace_in_the_stack(self) -> None:
        done = self.plan_of(OVERRIDES["direct"], requested="[live]")
        self.assertEqual(done.returncode, 2, done.stdout)
        self.assertIn("environment 'live' is not in", done.stderr)
        done = self.plan_of("    - name: prod\n" + TARGETS, requested="[live]")
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertIn("mkdir -p overlays/live/team-a/proxies", done.stdout)

    def test_an_override_with_the_value_of_the_stack_changes_nothing(self) -> None:
        done = self.plan_of(OVERRIDES["direct"].replace("team-b", "team-a"))
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertIn("mkdir -p overlays/prod/team-a/proxies", done.stdout)

    def test_a_fleet_in_another_namespace_stops_the_plan(self) -> None:
        for provider, blueprint, variable in FLEETS:
            # The environment is deployed with team-b. Without the variable, the fleet has the default.
            for variables, deployed in ((f"{variable}: team-a", "team-a"), ("", "ferrum")):
                for flag in ((), ("--namespace", "team-a"), ("--namespace", "team-b")):
                    with self.subTest(blueprint=blueprint, variables=variables, flag=flag):
                        done = self.plan_of("    - name: prod\n" + OVERRIDE + fleet(provider, blueprint, variables), *flag)
                        self.assertNotEqual(done.returncode, 0, done.stdout)
                        self.assertIn("environment prod, target gateways", done.stderr)
                        self.assertIn(f"namespace '{deployed}' (infrastructure.variables.{variable}", done.stderr)
                        self.assertIn("Edge namespace 'team-b'", done.stderr)
                        self.assertFalse((self.dir / "plan").exists())

    def test_a_fleet_in_the_namespace_of_its_environment_is_accepted(self) -> None:
        for provider, blueprint, variable in FLEETS:
            with self.subTest(blueprint=blueprint):
                done = self.plan_of("    - name: prod\n" + fleet(provider, blueprint, f"{variable}: team-a"))
                self.assertEqual(done.returncode, 0, done.stderr)
                self.assertIn("mkdir -p overlays/prod/team-a/proxies", done.stdout)
                # Bastion uses the variables of managed infrastructure only.
                done = self.plan_of("    - name: prod\n" + fleet(provider, blueprint, f"{variable}: team-b", "existing"))
                self.assertEqual(done.returncode, 0, done.stderr)

    def test_the_namespace_of_a_fleet_is_the_text_that_terraform_makes_of_it(self) -> None:
        def fleet_plan(value: str, namespace: str) -> subprocess.CompletedProcess[str]:
            environment = "    - name: prod\n" + OVERRIDE.replace("team-b", f'"{namespace}"')
            return self.plan_of(environment + fleet(*FLEETS[0][:2], f"ferrum_namespace: {value}"),
                                "--namespace", namespace)

        # The CLI reads the first two as strings, and the others as numbers or booleans.
        for value, namespace in (("0123", "0123"), ("1_000", "1_000"), ("123", "123"), ("0x7b", "123"), ("0o17", "15"),
                                 ("18446744073709551615", "18446744073709551615"), ("true", "true"),
                                 ("False", "false")):
            with self.subTest(value=value):
                done = fleet_plan(value, namespace)
                self.assertEqual(done.returncode, 0, done.stderr)
                self.assertIn(f"mkdir -p overlays/prod/{namespace}/proxies", done.stdout)
        done = fleet_plan("0x7b", "0x7b")
        self.assertNotEqual(done.returncode, 0, done.stdout)
        self.assertIn("runs in the namespace '123'", done.stderr)
        for value in ("12.0", "1e3", "18446744073709551616", "0x100000000000000000000000000000001"):
            with self.subTest(value=value):
                done = fleet_plan(value, value.replace(".", "-"))
                self.assertNotEqual(done.returncode, 0, done.stdout)
                self.assertIn("infrastructure.variables.ferrum_namespace must be a string; put its value in quotes",
                              done.stderr)

    def test_names_are_strings_as_the_cli_reads_them(self) -> None:
        # Each of these words is a boolean in YAML 1.1, and a string in YAML 1.2.
        for name in ("on", "off", "yes", "no"):
            with self.subTest(name=name):
                base = f"    - name: {name}\n" + OVERRIDE + TARGETS
                done = self.plan_of("    - name: prod\n" + TARGETS + base)
                self.assertEqual(done.returncode, 0, done.stderr)
                self.assertIn("mkdir -p overlays/prod/team-a/proxies", done.stdout)
                done = self.plan_of(f"    - name: prod\n      inherits: {name}\n" + TARGETS + base,
                                    "--namespace", "team-b")
                self.assertEqual(done.returncode, 0, done.stderr)
                self.assertIn("mkdir -p overlays/prod/team-b/proxies", done.stdout)
        # A date and a number with a separator, likewise.
        for namespace in ("2026-12-25", "1_000"):
            with self.subTest(namespace=namespace):
                done = self.plan_of(OVERRIDES["direct"].replace("team-b", namespace), "--namespace", namespace)
                self.assertEqual(done.returncode, 0, done.stderr)
                self.assertIn(f"mkdir -p overlays/prod/{namespace}/proxies", done.stdout)

    def test_booleans_are_the_words_that_the_cli_accepts(self) -> None:
        def nexus(value: str) -> subprocess.CompletedProcess[str]:
            return self.plan_of("    - name: prod\n      overrides: {products: {nexus: {enabled: " + value + "}}}\n"
                                + TARGETS)

        self.assertEqual(nexus("false").returncode, 0)
        done = nexus("true")  # The stack manages its namespace exclusively, which Nexus rules out.
        self.assertEqual(done.returncode, 3, done.stderr)
        self.assertIn("Nexus", done.stderr)
        for word in ("on", "no"):
            with self.subTest(word=word):
                self.assertIn("nexus.enabled must be true or false", nexus(word).stderr)

    def test_a_stack_without_one_certain_reading_stops_the_plan(self) -> None:
        prod = "    - name: prod\n"
        cycle = (prod + "      inherits: dev\n" + TARGETS + "    - name: dev\n      inherits: prod\n" + TARGETS)
        for environments, why in (
            (cycle, "inherits a cycle or an unknown environment"),
            (prod + "      inherits: absent\n" + TARGETS, "inherits a cycle or an unknown environment"),
            (prod + TARGETS + prod + TARGETS, "spec.environments[] must have distinct names"),
            # YAML keeps the last of two equal keys, the CLI refuses them.
            (prod + OVERRIDE + OVERRIDE.replace("team-b", "team-a") + TARGETS, "cannot read"),
            (prod + TARGETS + "---\nkind: FerrumStack\n", "must hold exactly one YAML mapping"),
            (prod + OVERRIDE.replace("team-b", '"team-b; id"') + TARGETS, "unexpected value for edge_namespace"),
        ):
            with self.subTest(why=why, environments=environments):
                done = self.plan_of(environments)
                self.assertNotEqual(done.returncode, 0, done.stdout)
                self.assertIn(why, done.stderr)
                self.assertNotIn("team-b; id", done.stderr)
                self.assertFalse((self.dir / "plan").exists())

    def test_a_stack_without_a_namespace_leaves_the_flag_and_the_default(self) -> None:
        done = plan("stack-gateway.yaml")
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertIn("mkdir -p overlays/prod/ferrum/proxies", done.stdout)
        done = plan("stack-gateway.yaml", "--namespace", "team-b")
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertIn("mkdir -p overlays/prod/team-b/proxies", done.stdout)


if __name__ == "__main__":
    unittest.main()
