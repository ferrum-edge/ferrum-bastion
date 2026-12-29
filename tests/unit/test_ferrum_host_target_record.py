"""ferrum_host names the flag that fits when it refuses a host's ownership record.

A record of the same stack and environment without a target needs only bastion_adopt_legacy_target;
bastion_adopt_host, which skips the whole comparison, is for every other record. Also checks that
the role's argument specs document every role default.

The message tests need ansible-core (scripts/ci/requirements.txt); skipped without it.
Run: python -m unittest discover -s tests/unit -p 'test_*.py'
"""

from __future__ import annotations

import base64
import json
import unittest
from pathlib import Path

import yaml

REPO = Path(__file__).resolve().parents[2]
ROLES = REPO / "ansible" / "roles"
TASK = "Refuse a host owned by another stack, environment, or target"

try:
    from ansible.parsing.dataloader import DataLoader
    from ansible.template import Templar
except ImportError:  # pragma: no cover - depends on the environment
    Templar = None


def _load(loader, path: Path):
    """A role file as Ansible loads it (its templates trusted, ansible-core 2.19+)."""
    try:
        return loader.load_from_file(str(path), trusted_as_template=True)
    except TypeError:  # pragma: no cover - older ansible-core
        return loader.load_from_file(str(path))


@unittest.skipIf(Templar is None, "ansible-core is not installed")
class RefusalMessage(unittest.TestCase):
    def refusal(self, host_target: str = "vm-a", **record) -> str:
        loader = DataLoader()
        tasks = _load(loader, ROLES / "ferrum_host" / "tasks" / "main.yml")
        task = next(t for t in tasks if t.get("name") == TASK)
        content = {"ownership": "managed", "stack": "shop", "environment": "prod", "target": ""}
        content.update(record)
        content = {key: value for key, value in content.items() if value is not None}
        variables = {
            "bastion_stack": "shop",
            "bastion_environment": "prod",
            "ferrum_host_target": host_target,
            "ferrum_host_config_dir": "/etc/ferrum",
            "inventory_hostname": "gw-1",
            "ferrum_host_record_existing": {
                "content": base64.b64encode(json.dumps(content).encode()).decode()
            },
            **task["vars"],
        }
        message = Templar(loader=loader, variables=variables).template(
            task["ansible.builtin.assert"]["fail_msg"]
        )
        return " ".join(str(message).split())

    def test_record_without_a_target(self):
        # None leaves the key out, as in the records the cloud-init documents write.
        for target in ("", None):
            with self.subTest(target=target):
                message = self.refusal(target=target)
                self.assertIn("target=(untargeted)", message)
                self.assertIn("-e bastion_adopt_legacy_target=true", message)
                self.assertNotIn("bastion_adopt_host", message)

    def test_every_other_record(self):
        for case in (
            {"target": "vm-b"},
            {"stack": "other"},
            {"environment": "dev"},
            {"ownership": "external"},
            {"target": "vm-b", "host_target": ""},
        ):
            with self.subTest(case=case):
                message = self.refusal(**case)
                self.assertIn("-e bastion_adopt_host=true", message)
                self.assertNotIn("bastion_adopt_legacy_target", message)


class ArgumentSpecs(unittest.TestCase):
    def test_every_role_default_is_documented(self):
        for role in sorted(p for p in ROLES.iterdir() if (p / "defaults" / "main.yml").is_file()):
            with self.subTest(role=role.name):
                defaults = yaml.safe_load((role / "defaults" / "main.yml").read_text(encoding="utf-8"))
                specs = yaml.safe_load((role / "meta" / "argument_specs.yml").read_text(encoding="utf-8"))
                options = specs["argument_specs"]["main"]["options"]
                self.assertEqual(sorted(set(defaults or {}) - set(options)), [])


if __name__ == "__main__":
    unittest.main()
