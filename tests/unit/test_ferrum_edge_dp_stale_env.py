"""The ferrum_edge role turns its dp stale-configuration variables into Edge settings (issue #4).

`ferrum_edge_dp_config_max_stale_seconds` / `ferrum_edge_dp_config_stale_action` (written by the
CLI to group_vars/ferrum_dp from products.edge.dataPlane) must reach the environment the role
writes (ferrum-edge.env, and the container's --env names) on dp hosts only, beside the common
ferrum_edge_env, and stay out of it when empty.

Needs ansible-core (scripts/ci/requirements.txt); skipped without it.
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

import yaml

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

    def test_set_variables_win_over_ferrum_edge_env_and_empty_ones_keep_it(self) -> None:
        legacy = {"FERRUM_DP_CONFIG_MAX_STALE_SECONDS": "600", "FERRUM_DP_CONFIG_STALE_ACTION": "readiness_only"}
        env, _ = self.role_env(ferrum_edge_mode="dp", ferrum_edge_env=legacy)
        self.assertEqual(env["FERRUM_DP_CONFIG_MAX_STALE_SECONDS"], "600")
        self.assertEqual(env["FERRUM_DP_CONFIG_STALE_ACTION"], "readiness_only")
        env, _ = self.role_env(
            ferrum_edge_mode="dp",
            ferrum_edge_env=legacy,
            ferrum_edge_dp_config_max_stale_seconds=7200,
            ferrum_edge_dp_config_stale_action="fail_closed",
        )
        self.assertEqual(env["FERRUM_DP_CONFIG_MAX_STALE_SECONDS"], "7200")
        self.assertEqual(env["FERRUM_DP_CONFIG_STALE_ACTION"], "fail_closed")


@unittest.skipIf(shutil.which("ansible-playbook") is None, "ansible-playbook is not installed")
class DataPlaneStaleEnvFile(unittest.TestCase):
    """Renders the role's own ferrum-edge.env template (the EnvironmentFile of both units) with
    ansible-playbook on the controller, as the role's "Write non-secret settings" task does."""

    def render(self, mode: str, **extra) -> dict:
        with tempfile.TemporaryDirectory(prefix="bastion-edge-env-") as tmp:
            out = Path(tmp) / "ferrum-edge.env"
            play = [
                {
                    "hosts": "localhost",
                    "gather_facts": False,
                    "vars_files": [str(ROLE / "defaults" / "main.yml"), str(ROLE / "vars" / "main.yml")],
                    "tasks": [
                        {
                            "ansible.builtin.template": {
                                "src": str(ROLE / "templates" / "ferrum-edge.env.j2"),
                                "dest": str(out),
                                "mode": "0600",
                            }
                        }
                    ],
                }
            ]
            playbook = Path(tmp) / "playbook.yml"
            playbook.write_text(yaml.safe_dump(play, sort_keys=False), encoding="utf-8")
            # Extra vars: above vars_files, as inventory/group variables are above role defaults.
            overrides = Path(tmp) / "vars.json"
            overrides.write_text(
                json.dumps(
                    {
                        "ansible_facts": {"architecture": "x86_64"},
                        "ferrum_edge_mode": mode,
                        "ferrum_edge_cp_grpc_urls": "http://cp:50051",
                        "ferrum_edge_env": {"FERRUM_LOG_LEVEL": "info"},
                        **extra,
                    }
                ),
                encoding="utf-8",
            )
            env = dict(os.environ, ANSIBLE_LOCAL_TEMP=str(Path(tmp) / ".ansible"), ANSIBLE_NOCOLOR="1")
            run = subprocess.run(
                ["ansible-playbook", "-i", "localhost,", "-c", "local", str(playbook), "-e", f"@{overrides}"],
                capture_output=True, text=True, env=env, timeout=300, check=False,
            )
            self.assertEqual(run.returncode, 0, run.stdout + run.stderr)
            lines = [ln for ln in out.read_text(encoding="utf-8").splitlines() if ln and not ln.startswith("#")]
        return dict(ln.split("=", 1) for ln in lines)

    def test_dp_env_file_carries_the_settings(self) -> None:
        env = self.render(
            "dp", ferrum_edge_dp_config_max_stale_seconds=7200, ferrum_edge_dp_config_stale_action="readiness_only"
        )
        self.assertIn("7200", env["FERRUM_DP_CONFIG_MAX_STALE_SECONDS"])
        self.assertIn("readiness_only", env["FERRUM_DP_CONFIG_STALE_ACTION"])
        self.assertIn("info", env["FERRUM_LOG_LEVEL"])
        self.assertEqual(env["FERRUM_MODE"].strip("'\""), "dp")

    def test_cp_env_file_does_not(self) -> None:
        env = self.render(
            "cp", ferrum_edge_dp_config_max_stale_seconds=7200, ferrum_edge_dp_config_stale_action="readiness_only"
        )
        self.assertNotIn("FERRUM_DP_CONFIG_MAX_STALE_SECONDS", env)
        self.assertNotIn("FERRUM_DP_CONFIG_STALE_ACTION", env)


if __name__ == "__main__":
    unittest.main()
