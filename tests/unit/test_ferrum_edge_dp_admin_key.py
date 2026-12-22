"""Data-plane hosts get an admin JWT key of their own from the ferrum_edge role.

Edge needs FERRUM_ADMIN_JWT_SECRET in dp mode, but the control plane's admin and viewer keys
authorize the control plane's admin API, so a dp host must never hold them: not as a value, not as a
native reference, whatever ferrum_edge_secret_env_names and ferrum_edge_secret_refs say. The role
takes the data planes' key from BASTION_SECRET_EDGE_DP_ADMIN_JWT or ferrum_edge_dp_admin_jwt_ref,
stops before changing anything without one, and refuses one that equals a control-plane key.

Runs the role's own secret checks and templates with ansible-playbook on the controller. Needs
ansible-core (scripts/ci/requirements.txt); skipped without it.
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
CHECKS = (
    "Find required secrets missing from the controller environment",
    "Require the secrets this mode cannot start without",
    "Compare the data plane's admin key with the control plane's keys",
    "Require an admin key of the data plane's own",
)
CONTROLLER = {
    "BASTION_SECRET_EDGE_ADMIN_JWT": "cp-admin-value",
    "BASTION_SECRET_EDGE_ADMIN_JWT_VIEWER": "cp-viewer-value",
    "BASTION_SECRET_EDGE_CP_DP_JWT": "cp-dp-value",
    "BASTION_SECRET_EDGE_DB_URL": "db-url-value",
    "BASTION_SECRET_EDGE_METRICS_BEARER": "metrics-value",
    "BASTION_SECRET_EDGE_DP_ADMIN_JWT": "dp-admin-value",
}
# The map the CLI writes when the stack declares a viewer key.
NAMES = {
    "FERRUM_ADMIN_JWT_SECRET": "EDGE_ADMIN_JWT",
    "FERRUM_ADMIN_JWT_VIEWER_SECRET": "EDGE_ADMIN_JWT_VIEWER",
    "FERRUM_CP_DP_GRPC_JWT_SECRET": "EDGE_CP_DP_JWT",
    "FERRUM_BASIC_AUTH_HMAC_SECRET": "EDGE_BASIC_AUTH_HMAC",
    "FERRUM_METRICS_BEARER_TOKEN": "EDGE_METRICS_BEARER",
    "FERRUM_DB_URL": "EDGE_DB_URL",
}


@unittest.skipIf(shutil.which("ansible-playbook") is None, "ansible-playbook is not installed")
class DataPlaneAdminKey(unittest.TestCase):
    def run_role(self, mode: str, controller: dict[str, str], **extra) -> tuple[int, str, dict[str, str]]:
        """Exit code, output, and the settings the role writes (both env files merged)."""
        tasks = yaml.safe_load((ROLE / "tasks" / "main.yml").read_text(encoding="utf-8"))
        checks = [t for t in tasks if t.get("name") in CHECKS]
        self.assertEqual([t["name"] for t in checks], list(CHECKS))
        with tempfile.TemporaryDirectory(prefix="bastion-dp-key-") as tmp:
            files = ("ferrum-edge.env", "ferrum-edge.secrets.env", "ferrum-edge.container.service")
            play = [
                {
                    "hosts": "localhost",
                    "gather_facts": False,
                    "vars_files": [str(ROLE / "defaults" / "main.yml"), str(ROLE / "vars" / "main.yml")],
                    "tasks": [
                        *checks,
                        {
                            "ansible.builtin.template": {
                                "src": str(ROLE / "templates") + "/{{ item }}.j2",
                                "dest": tmp + "/{{ item }}",
                                "mode": "0600",
                            },
                            "loop": list(files),
                        },
                    ],
                }
            ]
            playbook = Path(tmp) / "playbook.yml"
            playbook.write_text(yaml.safe_dump(play, sort_keys=False), encoding="utf-8")
            overrides = Path(tmp) / "vars.json"
            overrides.write_text(
                json.dumps(
                    {
                        "ansible_facts": {"architecture": "x86_64"},
                        "ferrum_edge_mode": mode,
                        "ferrum_edge_cp_grpc_urls": "http://cp:50051",
                        "ferrum_edge_secret_env_names": NAMES,
                        "ferrum_edge_container_runtime": "docker",
                        **extra,
                    }
                ),
                encoding="utf-8",
            )
            env = {k: v for k, v in os.environ.items() if not k.startswith("BASTION_SECRET_")}
            env.update(controller, ANSIBLE_LOCAL_TEMP=str(Path(tmp) / ".ansible"), ANSIBLE_NOCOLOR="1")
            run = subprocess.run(
                ["ansible-playbook", "-i", "localhost,", "-c", "local", str(playbook), "-e", f"@{overrides}"],
                capture_output=True, text=True, env=env, timeout=300, check=False,
            )
            out = run.stdout + run.stderr
            for value in CONTROLLER.values():
                self.assertNotIn(value, out)
            settings: dict[str, str] = {}
            if run.returncode == 0:
                for name in files[:2]:
                    for line in (Path(tmp) / name).read_text(encoding="utf-8").splitlines():
                        if line and not line.startswith("#"):
                            key, value = line.split("=", 1)
                            settings[key] = value.strip('"')
                settings["unit"] = (Path(tmp) / files[2]).read_text(encoding="utf-8")
        return run.returncode, out, settings

    def test_dp_gets_its_own_key_and_no_control_plane_key(self) -> None:
        code, out, env = self.run_role("dp", CONTROLLER)
        self.assertEqual(code, 0, out)
        self.assertEqual(env["FERRUM_ADMIN_JWT_SECRET"], "dp-admin-value")
        self.assertEqual(env["FERRUM_CP_DP_GRPC_JWT_SECRET"], "cp-dp-value")
        self.assertEqual(env["FERRUM_METRICS_BEARER_TOKEN"], "metrics-value")
        for name in ("FERRUM_ADMIN_JWT_VIEWER_SECRET", "FERRUM_DB_URL"):
            self.assertNotIn(name, env)
            self.assertNotIn(name, env["unit"])

    def test_cp_keeps_its_keys(self) -> None:
        code, out, env = self.run_role("cp", CONTROLLER)
        self.assertEqual(code, 0, out)
        self.assertEqual(env["FERRUM_ADMIN_JWT_SECRET"], "cp-admin-value")
        self.assertEqual(env["FERRUM_ADMIN_JWT_VIEWER_SECRET"], "cp-viewer-value")
        self.assertEqual(env["FERRUM_DB_URL"], "db-url-value")
        self.assertNotIn("dp-admin-value", env.values())

    def test_other_modes_get_no_secret_they_do_not_use(self) -> None:
        code, out, env = self.run_role("database", CONTROLLER)
        self.assertEqual(code, 0, out)
        self.assertEqual(env["FERRUM_DB_URL"], "db-url-value")
        self.assertNotIn("FERRUM_CP_DP_GRPC_JWT_SECRET", env)
        code, out, env = self.run_role("file", CONTROLLER)
        self.assertEqual(code, 0, out)
        self.assertEqual(env["FERRUM_ADMIN_JWT_SECRET"], "cp-admin-value")
        for name in ("FERRUM_DB_URL", "FERRUM_CP_DP_GRPC_JWT_SECRET"):
            self.assertNotIn(name, env)

    def test_dp_without_its_own_key_is_refused(self) -> None:
        controller = {k: v for k, v in CONTROLLER.items() if k != "BASTION_SECRET_EDGE_DP_ADMIN_JWT"}
        # The control plane's key, or a reference to it, is not a substitute.
        for refs in ({}, {"FERRUM_ADMIN_JWT_SECRET": {"vault": "secret/cp#admin"}}):
            code, out, _ = self.run_role("dp", controller, ferrum_edge_secret_refs=refs)
            self.assertNotEqual(code, 0, out)
            self.assertIn("BASTION_SECRET_EDGE_DP_ADMIN_JWT", out)

    def test_dp_key_equal_to_a_control_plane_key_is_refused(self) -> None:
        for name in ("EDGE_ADMIN_JWT", "EDGE_ADMIN_JWT_VIEWER", "EDGE_CP_DP_JWT"):
            controller = {**CONTROLLER, "BASTION_SECRET_EDGE_DP_ADMIN_JWT": CONTROLLER[f"BASTION_SECRET_{name}"]}
            code, out, _ = self.run_role("dp", controller)
            self.assertNotEqual(code, 0, out)
            self.assertIn(f"BASTION_SECRET_{name}", out)

    def test_dp_reference(self) -> None:
        controller = {k: v for k, v in CONTROLLER.items() if k != "BASTION_SECRET_EDGE_DP_ADMIN_JWT"}
        refs = {
            "FERRUM_ADMIN_JWT_SECRET": {"vault": "secret/cp#admin"},
            "FERRUM_ADMIN_JWT_VIEWER_SECRET": {"vault": "secret/cp#viewer"},
        }
        code, out, env = self.run_role(
            "dp", controller, ferrum_edge_secret_refs=refs, ferrum_edge_dp_admin_jwt_ref={"vault": "secret/dp#admin"}
        )
        self.assertEqual(code, 0, out)
        self.assertEqual(env["FERRUM_ADMIN_JWT_SECRET_VAULT"], "secret/dp#admin")
        self.assertIn("FERRUM_ADMIN_JWT_SECRET_VAULT", env["unit"])
        self.assertNotIn("FERRUM_ADMIN_JWT_SECRET", env)
        self.assertFalse([k for k in env if k.startswith("FERRUM_ADMIN_JWT_VIEWER_SECRET")])
        self.assertNotIn("cp-admin-value", env.values())
        # The control plane's own reference is refused.
        code, out, _ = self.run_role(
            "dp", controller, ferrum_edge_secret_refs=refs, ferrum_edge_dp_admin_jwt_ref={"vault": "secret/cp#viewer"}
        )
        self.assertNotEqual(code, 0, out)
        self.assertIn("FERRUM_ADMIN_JWT_VIEWER_SECRET in ferrum_edge_secret_refs", out)


if __name__ == "__main__":
    unittest.main()
