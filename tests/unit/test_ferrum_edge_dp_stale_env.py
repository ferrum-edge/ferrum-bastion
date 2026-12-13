"""The ferrum_edge role turns its dp stale-configuration variables into Edge settings (issue #4).

`ferrum_edge_dp_config_max_stale_seconds` / `ferrum_edge_dp_config_stale_action` (written by the
CLI to group_vars/ferrum_dp from products.edge.dataPlane) must reach the environment the role
writes (ferrum-edge.env, and the container's --env names) on dp hosts only, beside the common
ferrum_edge_env, and stay out of it when empty.

Needs ansible-core (scripts/ci/requirements.txt); skipped without it.
Run: python -m unittest discover -s tests/unit -p 'test_*.py'
"""

from __future__ import annotations

import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
ROLE = REPO / "ansible" / "roles" / "ferrum_edge"

try:
    from ansible.parsing.dataloader import DataLoader
    from ansible.template import Templar
except ImportError:  # pragma: no cover - depends on the environment
    Templar = None
try:  # ansible-core 2.19+ templates only trusted strings (those it loaded from a playbook or role).
    from ansible.template import trust_as_template
except ImportError:  # pragma: no cover - older ansible-core trusts every string

    def trust_as_template(value):
        return value


def _load_role_vars(loader, path: Path) -> dict:
    """A role's variable file as Ansible loads it (its templates trusted, ansible-core 2.19+)."""
    try:
        return loader.load_from_file(str(path), trusted_as_template=True)
    except TypeError:  # pragma: no cover - older ansible-core
        return loader.load_from_file(str(path))


@unittest.skipIf(Templar is None, "ansible-core is not installed")
class DataPlaneStaleEnv(unittest.TestCase):
    def role_env(self, **overrides) -> tuple[dict, list]:
        loader = DataLoader()
        variables = {}
        for part in ("defaults", "vars"):
            variables.update(_load_role_vars(loader, ROLE / part / "main.yml"))
        variables.update({"ansible_facts": {"architecture": "x86_64"}, "ferrum_edge_cp_grpc_urls": "http://cp:50051"})
        variables.update(overrides)
        templar = Templar(loader=loader, variables=variables)
        env = templar.template(trust_as_template("{{ ferrum_edge_env | combine(ferrum_edge_role_env) }}"))
        names = templar.template(trust_as_template("{{ ferrum_edge_container_env_names }}"))
        return dict(env), list(names)

    def test_dp_hosts_get_both_settings_beside_the_common_environment(self) -> None:
        env, names = self.role_env(
            ferrum_edge_mode="dp",
            ferrum_edge_env={"FERRUM_LOG_LEVEL": "info"},
            ferrum_edge_dp_config_max_stale_seconds=7200,
            ferrum_edge_dp_config_stale_action="readiness_only",
        )
        self.assertEqual(env["FERRUM_DP_CONFIG_MAX_STALE_SECONDS"], "7200")
        self.assertEqual(env["FERRUM_DP_CONFIG_STALE_ACTION"], "readiness_only")
        self.assertEqual(env["FERRUM_LOG_LEVEL"], "info")
        self.assertEqual(env["FERRUM_DP_CP_GRPC_URLS"], "http://cp:50051")
        self.assertIn("FERRUM_DP_CONFIG_MAX_STALE_SECONDS", names)
        self.assertIn("FERRUM_DP_CONFIG_STALE_ACTION", names)

    def test_one_setting_alone(self) -> None:
        env, _ = self.role_env(ferrum_edge_mode="dp", ferrum_edge_dp_config_max_stale_seconds=10)
        self.assertEqual(env["FERRUM_DP_CONFIG_MAX_STALE_SECONDS"], "10")
        self.assertNotIn("FERRUM_DP_CONFIG_STALE_ACTION", env)

    def test_empty_keeps_edge_defaults(self) -> None:
        env, _ = self.role_env(ferrum_edge_mode="dp")
        self.assertNotIn("FERRUM_DP_CONFIG_MAX_STALE_SECONDS", env)
        self.assertNotIn("FERRUM_DP_CONFIG_STALE_ACTION", env)

    def test_other_modes_never_get_them(self) -> None:
        for mode in ("cp", "database", "file"):
            env, _ = self.role_env(
                ferrum_edge_mode=mode,
                ferrum_edge_dp_config_max_stale_seconds=7200,
                ferrum_edge_dp_config_stale_action="readiness_only",
            )
            self.assertNotIn("FERRUM_DP_CONFIG_MAX_STALE_SECONDS", env, mode)
            self.assertNotIn("FERRUM_DP_CONFIG_STALE_ACTION", env, mode)

    def test_role_owns_the_names(self) -> None:
        loader = DataLoader()
        reserved = loader.load_from_file(str(ROLE / "vars" / "main.yml"))["ferrum_edge_reserved_env"]
        self.assertIn("FERRUM_DP_CONFIG_MAX_STALE_SECONDS", reserved)
        self.assertIn("FERRUM_DP_CONFIG_STALE_ACTION", reserved)


if __name__ == "__main__":
    unittest.main()
