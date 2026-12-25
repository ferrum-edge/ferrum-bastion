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
  --from-file=*) file="${{arg##*=}}"; [ -s "$file" ] || {{ echo "no content in $file" >&2; exit 1; }} ;;
esac; done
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
    def test_the_documented_block_creates_what_its_charts_read(self) -> None:
        (block,) = bash_blocks(section(ROOT / "kubernetes/README.md", "## Hand install (without Bastion)"))
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "bundles"
            root.mkdir()
            (root / "kubernetes").symlink_to(ROOT / "kubernetes")
            write_stub(root / "scripts", "build-nexus-image.sh", BUILD_STUB)
            stubs = Path(tmp) / "stubs"
            for tool in ("kubectl", "helm"):
                write_stub(stubs, tool, RECORD.format(tool=tool))
            (Path(tmp) / "foundry-oidc-client-secret").write_text("client secret\n")
            calls = Path(tmp) / "calls"
            env = {"PATH": f"{stubs}{os.pathsep}{os.environ['PATH']}", "HOME": tmp, "CALLS": str(calls)}
            done = run_bash("set -euo pipefail\n" + block, root, env)
            self.assertEqual(done.returncode, 0, done.stderr)
            self.assertEqual((root / "secrets/oidc-client-secret").read_text(), "client secret")
            self.assertEqual(len((root / "secrets/oidc-cookie-secret").read_text()), 44)
            recorded = [line.split("\t") for line in calls.read_text().splitlines()]

        for call in recorded:
            flag = "--context" if call[0] == "kubectl" else "--kube-context"
            self.assertEqual(call[1:3], [flag, "my-cluster"], call)
        created: set[str] = set()
        installed = []
        for call in recorded:
            if "secret" in call and "create" in call:
                created.add(call[call.index("generic") + 1])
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
    """Every Secret a values file reads. An Ingress's TLS Secrets are the user's own, not listed here."""
    names: set[str] = set()
    if isinstance(node, dict):
        for key, value in node.items():
            if key == "ingress":
                continue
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
BUILD_STUB = f"""while [ "$#" -gt 0 ]; do case "$1" in
  --commit) commit="$2" ;; --tag) tag="$2" ;; --push) push="$2" ;; --platform) platform="$2" ;;
  *) exit 2 ;;
esac; shift 2; done
[[ "$commit" =~ ^[0-9a-f]{{40}}$ && -n "$tag" && -n "$platform" ]] || exit 1
printf '{{"reference":"%s@{DIGEST}"}}\\n' "$push"
"""


if __name__ == "__main__":
    unittest.main()
