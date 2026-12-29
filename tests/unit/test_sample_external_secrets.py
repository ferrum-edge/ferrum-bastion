"""The hand-install ExternalSecrets cover every Secret the Kubernetes bundle reads."""

from __future__ import annotations

import re
import unittest
from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parents[2]
MANIFEST = ROOT / "kubernetes/manifests/externalsecrets/externalsecrets.yaml"
CONTRACT = ROOT / "docs/architecture/render-contract.md"
PROFILES = ROOT / "kubernetes/helm/values-profiles"


def secret_names(node: object) -> set[str]:
    """Every Secret that Helm values name (`existingSecret: {name}`, `secretName`)."""
    if isinstance(node, list):
        return set().union(*map(secret_names, node))
    if not isinstance(node, dict):
        return set()
    found = set()
    for key, value in node.items():
        if key == "secretName" and value:
            found.add(value)
        elif key == "existingSecret":
            name = value.get("name") if isinstance(value, dict) else value
            found |= {name} if name else set()
        found |= secret_names(value)
    return found


class SampleExternalSecretsTest(unittest.TestCase):
    def setUp(self) -> None:
        objects = [d for d in yaml.safe_load_all(MANIFEST.read_text()) if d]
        self.specs = {o["metadata"]["name"]: o["spec"] for o in objects}
        self.names = set(self.specs)
        self.assertEqual(len(self.names), len(objects))
        for o in objects:
            self.assertEqual(o["spec"]["target"]["name"], o["metadata"]["name"])

    def test_the_manifest_has_every_secret_of_the_contract(self) -> None:
        section = CONTRACT.read_text().split("### 3.4 Secrets on Kubernetes", 1)[1].split("\n### ", 1)[0]
        contract = set(re.findall(r"(?m)^\| `(ferrum-[a-z0-9-]+)` \|", section))
        self.assertGreater(len(contract), 5)
        self.assertEqual(self.names, contract)

    def test_the_manifest_has_every_secret_the_values_profiles_name(self) -> None:
        for path in sorted(PROFILES.glob("*/*.yaml")):
            with self.subTest(path.relative_to(ROOT)):
                named = secret_names(yaml.safe_load(path.read_text()))
                # The others are Ingress certificates under names of the operator's choice.
                self.assertEqual({n for n in named if n.startswith("ferrum-")} - self.names, set())

    def test_the_data_planes_get_the_ca_certificate_only(self) -> None:
        # The chart mounts the whole Secret, so a key in the same remote entry must not reach it.
        spec = self.specs["ferrum-cp-grpc-ca"]
        self.assertNotIn("dataFrom", spec)
        self.assertEqual(spec["data"], [{
            "secretKey": "ca.crt",
            "remoteRef": {"key": "ferrum-cp-grpc-ca", "property": "ca.crt"},
        }])


if __name__ == "__main__":
    unittest.main()
