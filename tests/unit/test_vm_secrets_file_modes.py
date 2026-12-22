"""Who can read secret settings on a VM host.

Every product's secret settings file is an EnvironmentFile, which systemd reads as root, so the
roles write it 0600 root:root and correct one an earlier version left group-readable. Edge, Foundry
and Nexus also run as three different accounts, so no product shares an identity with another.
"""

from __future__ import annotations

import re
import unittest
from pathlib import Path

import yaml

REPO = Path(__file__).resolve().parents[2]
ROLES = REPO / "ansible" / "roles"
PRODUCTS = ("edge", "foundry", "nexus")


def load(rel: str):
    return yaml.safe_load((ROLES / rel).read_text(encoding="utf-8"))


def by_name(tasks: list[dict]) -> dict[str, dict]:
    return {t.get("name", ""): t for t in tasks}


class SecretSettingsFiles(unittest.TestCase):
    def test_roles_write_them_for_root_only(self) -> None:
        for product in PRODUCTS:
            with self.subTest(product=product):
                task = by_name(load(f"ferrum_{product}/tasks/main.yml"))["Write secret settings"]
                template = task["ansible.builtin.template"]
                self.assertEqual(
                    template["dest"], f"{{{{ ferrum_{product}_config_dir }}}}/ferrum-{product}.secrets.env"
                )
                self.assertEqual(
                    (template["owner"], template["group"], template["mode"]), ("root", "root", "0600")
                )
                self.assertIs(task["no_log"], True)

    def test_verify_requires_the_mode(self) -> None:
        for product in PRODUCTS:
            with self.subTest(product=product):
                task = by_name(load(f"ferrum_{product}/tasks/verify.yml"))[
                    "Require a secret settings file only root can read"
                ]
                that = " ".join(task["ansible.builtin.assert"]["that"])
                self.assertIn("mode == '0600'", that)
                self.assertIn("uid == 0", that)
                self.assertIn("gid == 0", that)

    def test_units_do_not_read_them_as_a_service_account(self) -> None:
        # Only systemd's EnvironmentFile= may name the file (never --env-file or an Exec line).
        units = [
            ROLES / "ferrum_edge" / "files" / "ferrum-edge.service",
            ROLES / "ferrum_edge" / "templates" / "ferrum-edge.container.service.j2",
            ROLES / "ferrum_foundry" / "templates" / "ferrum-foundry.service.j2",
            ROLES / "ferrum_nexus" / "templates" / "ferrum-nexus.service.j2",
        ]
        for unit in units:
            with self.subTest(unit=unit.name):
                lines = [line for line in unit.read_text(encoding="utf-8").splitlines() if ".secrets.env" in line]
                self.assertEqual(len(lines), 1)
                self.assertTrue(lines[0].startswith("EnvironmentFile=-"), lines[0])

    def test_host_role_corrects_every_products_file(self) -> None:
        # Also of a product the host no longer lists: its own role does not run there.
        tasks = by_name(load("ferrum_host/tasks/main.yml"))
        look = tasks["Look for installed secret settings files"]
        self.assertNotIn("follow", look["ansible.builtin.stat"])  # a link is seen as a link
        for product in PRODUCTS:
            with self.subTest(product=product):
                self.assertTrue(
                    any(
                        f"ferrum_{product}_config_dir" in path and path.endswith(f"/ferrum-{product}.secrets.env")
                        for path in look["loop"]
                    )
                )
        close = tasks["Keep installed secret settings files readable by root only"]
        task = close["ansible.builtin.file"]
        self.assertEqual((task["owner"], task["group"], task["mode"]), ("root", "root", "0600"))
        self.assertIn("selectattr('isreg')", close["loop"])
        self.assertNotIn("when", close)

    def test_cloud_init_closes_a_delivered_file(self) -> None:
        text = (REPO / "vm" / "cloud-init" / "ferrum-edge.yaml").read_text(encoding="utf-8")
        self.assertIn("chown root:root /etc/ferrum/ferrum-edge.secrets.env", text)
        self.assertIn("chmod 0600 /etc/ferrum/ferrum-edge.secrets.env", text)


class RuntimeAccounts(unittest.TestCase):
    def test_every_product_has_an_account_of_its_own(self) -> None:
        edge = load("ferrum_edge/defaults/main.yml")
        foundry = load("ferrum_foundry/defaults/main.yml")
        nexus = load("ferrum_nexus/defaults/main.yml")
        uids = [edge["ferrum_edge_uid"], foundry["ferrum_foundry_uid"], nexus["ferrum_nexus_uid"]]
        gids = [
            edge["ferrum_edge_gid"],
            foundry["ferrum_foundry_gid_runtime"],
            nexus["ferrum_nexus_gid_runtime"],
        ]
        self.assertEqual(len(set(uids)), 3, uids)
        self.assertEqual(len(set(gids)), 3, gids)
        self.assertNotIn(0, uids + gids)
        self.assertEqual(foundry["ferrum_foundry_user"], "ferrum-foundry")
        self.assertEqual(foundry["ferrum_foundry_runtime_group"], "ferrum-foundry")

    def test_foundry_unit_runs_as_it(self) -> None:
        unit = (ROLES / "ferrum_foundry" / "templates" / "ferrum-foundry.service.j2").read_text(encoding="utf-8")
        self.assertIn("--user {{ ferrum_foundry_uid }}:{{ ferrum_foundry_gid_runtime }}", unit)
        self.assertEqual(len(re.findall(r"--user ", unit)), 1)

    def test_foundry_account_is_checked_then_created_before_the_unit(self) -> None:
        main = load("ferrum_foundry/tasks/main.yml")
        names = [t.get("name", "") for t in main]
        include = names.index("Set up the Foundry runtime account")
        self.assertEqual(main[include]["ansible.builtin.include_tasks"], "identity.yml")
        self.assertLess(include, names.index("Install the systemd unit"))
        identity = load("ferrum_foundry/tasks/identity.yml")
        names = [t.get("name", "") for t in identity]
        for refusal in (
            "Require a non-root Foundry runtime UID and GID",
            "Refuse a Foundry runtime UID or GID that belongs to another account or group",
            "Refuse an existing Foundry runtime account or group with other IDs",
        ):
            with self.subTest(refusal=refusal):
                self.assertLess(names.index(refusal), names.index("Create the Foundry runtime group"))
                self.assertLess(names.index(refusal), names.index("Create the Foundry runtime user"))
        user = by_name(identity)["Create the Foundry runtime user"]["ansible.builtin.user"]
        self.assertIs(user["system"], True)
        self.assertEqual(user["shell"], "/usr/sbin/nologin")
        self.assertEqual(user["group"], "{{ ferrum_foundry_runtime_group }}")
        self.assertNotIn("groups", user)

    def test_removal_deletes_only_the_account_the_role_creates(self) -> None:
        tasks = by_name(load("ferrum_foundry/tasks/remove.yml"))
        self.assertIn(
            "ferrum_foundry_remove_user[1:3] == [ferrum_foundry_uid | string, ferrum_foundry_gid_runtime | string]",
            tasks["Remove the Foundry runtime user"]["when"],
        )
        self.assertIn(
            "ferrum_foundry_remove_group[1] == (ferrum_foundry_gid_runtime | string)",
            tasks["Remove the Foundry runtime group"]["when"],
        )


if __name__ == "__main__":
    unittest.main()
