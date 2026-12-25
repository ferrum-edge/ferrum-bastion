"""The two documented Kubernetes installations, without a cluster.

- the quick start: `examples/kubernetes-evaluation` rendered by the CLI, its charts by Helm;
- the hand install of kubernetes/README.md, run against stand-ins that record every call.
"""

from __future__ import annotations

import os
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

import yaml

from support import ROOT, bash_blocks, cli, run_bash, section, write_stub

BUILT_IN = {"v1", "apps/v1", "policy/v1", "networking.k8s.io/v1", "batch/v1", "rbac.authorization.k8s.io/v1"}
EXAMPLE = ROOT / "examples/kubernetes-evaluation"
DIGEST = "sha256:" + "1" * 64
RECORD = """printf '%s' "{tool}" >>"$CALLS"; printf '\\t%s' "$@" >>"$CALLS"; echo >>"$CALLS"
for arg; do case "$arg" in
  --from-file=*|--cert=*|--key=*) file="${{arg##*=}}"; [ -s "$file" ] || {{ echo "no content in $file" >&2; exit 1; }} ;;
esac; done
case "$*" in *"${{REFUSE:-nothing to refuse}}"*) echo refused >&2; exit 1 ;; esac
"""


class QuickStartTest(unittest.TestCase):
    def test_the_rendered_charts_need_only_a_basic_cluster(self) -> None:
        if shutil.which("helm") is None:
            if os.environ.get("STRICT") == "1":
                self.fail("helm is required")
            self.skipTest("helm not installed")
        with tempfile.TemporaryDirectory() as tmp:
            stack = Path(tmp) / "stack"
            shutil.copytree(EXAMPLE, stack)
            for args in (["lock"], ["render", "--env", "evaluation"]):
                subprocess.run([cli(), *args], cwd=stack, check=True, capture_output=True)
            target = stack / "rendered/eval/evaluation/cluster"
            objects = [yaml.safe_load(p.read_text()) for p in (target / "manifests").glob("*.yaml")]
            charts = {
                "ferrum-postgres": "helm/charts/bastion-postgres",
                "ferrum-edge": "helm/vendor/ferrum-gateway",
                "ferrum-foundry": "helm/charts/ferrum-foundry",
            }
            self.assertEqual({p.stem for p in (target / "values").iterdir()}, set(charts))
            for name, chart in charts.items():
                argv = ["helm", "template", name, target / chart, "-n", "ferrum-eval"]
                argv += ["-f", target / f"values/{name}.yaml", "--kube-version", "1.29.0"]
                out = subprocess.run(argv, check=True, capture_output=True, text=True).stdout
                objects += [d for d in yaml.safe_load_all(out) if d]
        self.assertGreater(len(objects), 8)
        self.assertEqual({o["apiVersion"] for o in objects} - BUILT_IN, set())
        services = [o for o in objects if o["kind"] == "Service"]
        self.assertGreaterEqual(len(services), 4)
        self.assertEqual({s["spec"].get("type", "ClusterIP") for s in services}, {"ClusterIP"})
        self.assertNotIn("Ingress", {o["kind"] for o in objects})


class HandInstallTest(unittest.TestCase):
    """The published text itself, with the settings it prints and HOME in a temporary directory."""

    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.home = Path(tmp.name)
        self.root = self.home / "bundles"
        self.root.mkdir()
        (self.root / "kubernetes").symlink_to(ROOT / "kubernetes")
        write_stub(self.root / "scripts", "build-nexus-image.sh", BUILD_STUB)
        for tool in ("kubectl", "helm"):
            write_stub(self.home / "stubs", tool, RECORD.format(tool=tool))
        (self.home / "foundry-oidc-client-secret").write_text("client secret\n")
        for name in ("foundry.crt", "foundry.key", "portal.crt", "portal.key"):
            (self.home / name).write_text("PEM")

    def install(self, **env: str) -> tuple[subprocess.CompletedProcess, list[list[str]]]:
        settings, block = bash_blocks(section(ROOT / "kubernetes/README.md", "## Hand install (without Bastion)"))
        calls = self.home / "calls"
        calls.write_text("")
        path = f"{self.home / 'stubs'}{os.pathsep}{os.environ['PATH']}"
        script = f"{settings}\n{block}\necho the shell is still open\n"
        done = run_bash(script, self.root, {"PATH": path, "HOME": str(self.home), "CALLS": str(calls), **env})
        self.assertIn("the shell is still open", done.stdout, done.stderr)
        return done, [line.split("\t") for line in calls.read_text().splitlines()]

    def test_any_failure_stops_the_installation(self) -> None:
        secret = self.home / "foundry-oidc-client-secret"
        for content in (None, "", " \n", "\r\n"):
            with self.subTest(client_secret=content):
                secret.unlink(missing_ok=True)
                if content is not None:
                    secret.write_text(content)
                done, calls = self.install()
                self.assertNotIn("\ninstalled\n", done.stdout)
                self.assertEqual(calls, [], "the cluster was changed without a usable client secret")
        secret.write_text("client secret")
        (self.home / "portal.key").unlink()
        done, calls = self.install()
        self.assertIn("portal.key", done.stderr)
        self.assertNotIn("helm", {c[0] for c in calls})
        (self.home / "portal.key").write_text("PEM")
        for refused in ("ferrum-foundry-oauth2-proxy", "get secret foundry-tls portal-tls", "install ferrum-edge"):
            with self.subTest(refused=refused):
                done, calls = self.install(REFUSE=refused)
                self.assertNotIn("\ninstalled\n", done.stdout)
                self.assertFalse([c for c in calls if "ferrum-foundry" in c and c[0] == "helm"])
        done, calls = self.install(REFUSE_BUILD="1")
        self.assertEqual(calls, [])

    def test_the_documented_block_creates_what_its_charts_read(self) -> None:
        done, recorded = self.install()
        self.assertIn("\ninstalled\n", done.stdout, done.stderr)
        self.assertEqual((self.root / "secrets/oidc-client-secret").read_text(), "client secret")
        self.assertEqual(len((self.root / "secrets/oidc-cookie-secret").read_text()), 44)

        for call in recorded:
            flag = "--context" if call[0] == "kubectl" else "--kube-context"
            self.assertEqual(call[1:3], [flag, "my-cluster"], call)
        created: set[str] = set()
        installed = []
        for call in recorded:
            if "secret" in call and "create" in call:
                created.add(call[call.index("generic" if "generic" in call else "tls") + 1])
            elif call[0] == "helm":
                name, chart = call[call.index("install") + 1 :][:2]
                values = ROOT / call[call.index("-f") + 1]
                self.assertTrue((ROOT / chart / "Chart.yaml").is_file(), chart)
                self.assertLessEqual(secret_names(yaml.safe_load(values.read_text())), created, name)
                installed.append(name)
        self.assertEqual(installed, ["ferrum-postgres", "ferrum-edge", "ferrum-foundry", "ferrum-nexus"])
        self.assertIn(f"image.digest={DIGEST}", recorded[-2])
        self.assertIn("image.repository=registry.example.com/ferrum/ferrum-nexus", recorded[-2])


def secret_names(node: object) -> set[str]:
    """Every Secret a values file reads, those of the Ingresses included."""
    names: set[str] = set()
    if isinstance(node, dict):
        for key, value in node.items():
            if key in ("existingSecret", "caSecret", "secretKeyRef"):
                names.add(value["name"] if isinstance(value, dict) else value)
            elif key == "secretName":
                names.add(value)
            else:
                names |= secret_names(value)
    elif isinstance(node, list):
        for value in node:
            names |= secret_names(value)
    return names


# The argument rules of scripts/build-nexus-image.sh, without the build.
BUILD_STUB = f"""[ -z "${{REFUSE_BUILD:-}}" ] || exit 1
while [ "$#" -gt 0 ]; do case "$1" in
  --commit) commit="$2" ;; --tag) tag="$2" ;; --push) push="$2" ;; --platform) platform="$2" ;;
  *) exit 2 ;;
esac; shift 2; done
[[ "$commit" =~ ^[0-9a-f]{{40}}$ && -n "$tag" && -n "$platform" ]] || exit 1
printf '{{"reference":"%s@{DIGEST}"}}\\n' "$push"
"""


if __name__ == "__main__":
    unittest.main()
