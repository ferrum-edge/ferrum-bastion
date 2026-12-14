"""Invariants of the ferrum_nexus role's runtime identity.

Nexus's SQLite database lives in ferrum_nexus_data_dir, owned by the identity the container runs as
(--user). Without user-namespace remapping a container UID is the same host UID, so that identity
must be an account the role creates for Nexus alone, never the image's `USER node` (1000:1000),
which on most hosts is the first login account. An existing data directory created for UID 1000
moves to the new owner with Nexus stopped, and only entries the old owner held change hands.
"""

from __future__ import annotations

import unittest
from pathlib import Path

import yaml

REPO = Path(__file__).resolve().parents[2]
ROLE = REPO / "ansible" / "roles" / "ferrum_nexus"


def load(rel: str):
    return yaml.safe_load((ROLE / rel).read_text(encoding="utf-8"))


def by_name(tasks: list[dict]) -> dict[str, dict]:
    return {t.get("name", ""): t for t in tasks}


class NexusRuntimeIdentity(unittest.TestCase):
    def setUp(self) -> None:
        self.defaults = load("defaults/main.yml")
        self.main = load("tasks/main.yml")
        self.identity = load("tasks/identity.yml")

    def test_defaults_name_a_dedicated_system_identity(self) -> None:
        d = self.defaults
        self.assertEqual(d["ferrum_nexus_user"], "ferrum-nexus")
        self.assertEqual(d["ferrum_nexus_runtime_group"], "ferrum-nexus")
        # Not the image's node user (1000), not root, not Edge's ferrum (65532), not nobody (65534).
        for key in ("ferrum_nexus_uid", "ferrum_nexus_gid_runtime"):
            with self.subTest(key=key):
                self.assertNotIn(d[key], (0, 1000, 65532, 65534))
                self.assertGreaterEqual(d[key], 60000)

    def test_unit_runs_the_container_as_that_identity(self) -> None:
        unit = (ROLE / "templates" / "ferrum-nexus.service.j2").read_text(encoding="utf-8")
        self.assertIn("--user {{ ferrum_nexus_uid }}:{{ ferrum_nexus_gid_runtime }}", unit)

    def test_role_creates_the_account_before_the_data_directory(self) -> None:
        names = [t.get("name", "") for t in self.main]
        include = names.index("Set up the Nexus runtime account")
        data_dir = names.index("Create the data directory")
        self.assertLess(include, data_dir)
        self.assertEqual(self.main[include]["ansible.builtin.include_tasks"], "identity.yml")
        task = self.main[data_dir]["ansible.builtin.file"]
        # The Nexus account's IDs (numeric, so --check on a fresh host need not resolve the account),
        # or the previous owner's until the directory moves.
        self.assertEqual(
            task["owner"],
            "{{ ferrum_nexus_data_owner_stat.stat.uid if ferrum_nexus_data_owner_moves | bool else ferrum_nexus_uid }}",
        )
        self.assertEqual(
            task["group"],
            "{{ ferrum_nexus_data_owner_stat.stat.gid if ferrum_nexus_data_owner_moves | bool else ferrum_nexus_gid_runtime }}",
        )
        self.assertEqual(task["mode"], "0750")

    def test_account_is_a_system_account_without_login(self) -> None:
        t = by_name(self.identity)
        user = t["Create the Nexus runtime user"]["ansible.builtin.user"]
        self.assertEqual(user["name"], "{{ ferrum_nexus_user }}")
        self.assertEqual(user["uid"], "{{ ferrum_nexus_uid }}")
        self.assertEqual(user["group"], "{{ ferrum_nexus_runtime_group }}")
        self.assertIs(user["system"], True)
        self.assertEqual(user["shell"], "/usr/sbin/nologin")
        group = t["Create the Nexus runtime group"]["ansible.builtin.group"]
        self.assertEqual(group["gid"], "{{ ferrum_nexus_gid_runtime }}")

    def test_ids_held_by_another_account_are_refused_first(self) -> None:
        names = [t.get("name", "") for t in self.identity]
        refuse = names.index("Refuse a Nexus runtime UID or GID that belongs to another account or group")
        self.assertLess(refuse, names.index("Create the Nexus runtime group"))
        self.assertLess(refuse, names.index("Create the Nexus runtime user"))
        that = " ".join(self.identity[refuse]["ansible.builtin.assert"]["that"])
        self.assertIn("getent_passwd", that)
        self.assertIn("getent_group", that)
        # An existing account or group of that name with other IDs is refused, never renumbered.
        by_ids = names.index("Refuse an existing Nexus runtime account or group with other IDs")
        self.assertLess(by_ids, names.index("Create the Nexus runtime group"))
        self.assertLess(by_ids, names.index("Create the Nexus runtime user"))

    def test_existing_data_moves_owner_after_the_refusal_checks(self) -> None:
        # A refused deploy (for example a NEXUS_SECRET_KEY that does not match the data) must leave
        # a running Nexus and its data directory as they were.
        names = [t.get("name", "") for t in self.main]
        move = names.index("Move the data directory to the Nexus runtime account")
        self.assertEqual(self.main[move]["ansible.builtin.include_tasks"], "data_owner.yml")
        self.assertEqual(self.main[move]["when"], "ferrum_nexus_data_owner_moves | bool")
        for check in (
            "Refuse replacing installed NEXUS_SECRET_KEY with a different value",
            "Refuse deploying NEXUS_SECRET_KEY that disagrees with retained data fingerprint",
            "Refuse deploying unverified NEXUS_SECRET_KEY against existing Nexus data directory",
        ):
            with self.subTest(check=check):
                self.assertLess(names.index(check), move)
        self.assertLess(move, names.index("Install the systemd unit"))

    def test_existing_data_moves_owner_with_nexus_stopped(self) -> None:
        tasks = load("tasks/data_owner.yml")
        names = [t.get("name", "") for t in tasks]
        scan = names.index("Check the data directory before Nexus stops")
        runtime = names.index("Check the container runtime before Nexus stops")
        runtime_refusal = names.index("Refuse a data directory move the container runtime cannot check")
        unit_stat = names.index("Stat the installed Nexus unit")
        stop = names.index("Stop Nexus before its data directory changes owner")
        container = names.index("Stop a Nexus container that outlived its unit")
        verify = names.index("Refuse changing the data directory owner while Nexus runs")
        move = names.index("Give the data directory to the Nexus account")
        # Every refusal that does not need Nexus stopped (links, mounts, hard links, open directories)
        # runs first, read-only, so a refused deploy leaves a running Nexus running.
        self.assertEqual(scan, 0)
        self.assertEqual(tasks[scan]["ansible.builtin.include_tasks"], "data_owner_walk.yml")
        self.assertEqual(tasks[scan]["vars"], {"ferrum_nexus_data_owner_mode": "scan"})
        self.assertLess(scan, runtime)
        self.assertLess(runtime, runtime_refusal)
        self.assertLess(runtime_refusal, unit_stat)
        self.assertIn("no such (container|object)", tasks[runtime_refusal]["ansible.builtin.assert"]["that"])
        self.assertIn("Nexus was not stopped", tasks[runtime_refusal]["ansible.builtin.assert"]["fail_msg"])
        self.assertLess(unit_stat, stop)
        self.assertLess(stop, container)
        self.assertLess(container, verify)
        self.assertLess(verify, move)
        self.assertEqual(move, len(tasks) - 1)
        self.assertEqual(tasks[move]["ansible.builtin.include_tasks"], "data_owner_walk.yml")
        self.assertEqual(tasks[move]["vars"], {"ferrum_nexus_data_owner_mode": "move"})
        self.assertEqual(tasks[move]["when"], "not ansible_check_mode")
        # A refusal after the stop says that Nexus is stopped and how to start it again.
        fail_msg = tasks[verify]["ansible.builtin.assert"]["fail_msg"]
        self.assertIn("is not started again", fail_msg)
        self.assertIn("systemctl start ferrum-nexus.service", fail_msg)
        # "No such container" is the only absence; "no such file or directory" is a dead socket. After
        # the stop, only the check below decides (its message says that Nexus is stopped).
        stop_task = tasks[container]
        self.assertIs(stop_task["failed_when"], False)
        self.assertIn("no such (container|object)", tasks[verify]["ansible.builtin.assert"]["that"])
        # Runtime commands run in the unit's clean environment, so an inherited DOCKER_HOST or
        # CONTAINER_HOST cannot point them at another daemon.
        for task in (tasks[runtime], stop_task, tasks[container + 1]):
            runtime_argv = task["ansible.builtin.command"]["argv"]
            self.assertEqual(runtime_argv[:2], ["env", "-i"])
            self.assertEqual(runtime_argv[5], "{{ ferrum_nexus_runtime_bin }}")
        probe = tasks[container + 1]["ansible.builtin.command"]["argv"]
        self.assertEqual(probe[6:8], ["container", "inspect"])
        # No path-based find/chown is left: the walk is the descriptor-based helper.
        for task in tasks:
            argv = (task.get("ansible.builtin.command") or {}).get("argv") or []
            self.assertNotIn("find", argv)
            self.assertNotIn("chown", argv)

    def test_owner_helper_runs_isolated_with_the_role_ids(self) -> None:
        walk = load("tasks/data_owner_walk.yml")
        self.assertEqual(len(walk), 1)
        cmd = walk[0]["ansible.builtin.command"]
        argv = cmd["argv"]
        # python -I from /: neither the working directory nor PYTHON* variables change what it imports.
        self.assertEqual(argv[0], "{{ ansible_python_interpreter | default('python3') }}")
        self.assertEqual(argv[1:3], ["-I", "-c"])
        self.assertEqual(cmd["chdir"], "/")
        self.assertEqual(
            argv[4:],
            [
                "{{ ferrum_nexus_data_owner_mode }}",
                "{{ ferrum_nexus_data_dir }}",
                "{{ ferrum_nexus_data_owner_record }}",
                "{{ ferrum_nexus_data_owner_stat.stat.uid }}",
                "{{ ferrum_nexus_uid }}",
                "{{ ferrum_nexus_gid_runtime }}",
            ],
        )
        # The scan runs in --check too (read-only); the move is skipped there (data_owner.yml).
        self.assertIs(walk[0]["check_mode"], False)
        self.assertEqual(walk[0]["notify"], "Restart ferrum-nexus")
        # Jinja must not template the inline script.
        for delim in ("{{", "{%", "{#"):
            self.assertNotIn(delim, argv[3])
        # The record is a plain name inside the data directory (root's; kept with kept data).
        self.assertEqual(load("vars/main.yml")["ferrum_nexus_data_owner_record"], ".bastion-nexus-owner-move.json")

    def test_the_move_decision_evaluates_as_intended(self) -> None:
        try:
            import jinja2
        except ImportError:  # pragma: no cover - CI installs ansible-core, which brings jinja2
            self.skipTest("jinja2 is not installed")
        expr = by_name(self.identity)["Decide whether the data directory changes owner"]["ansible.builtin.set_fact"][
            "ferrum_nexus_data_owner_moves"
        ]
        template = jinja2.Environment().from_string(expr)

        def moves(stat: dict, record: bool) -> bool:
            out = template.render(
                ferrum_nexus_data_owner_stat={"stat": stat},
                ferrum_nexus_data_owner_record_stat={"stat": {"exists": record}},
                ferrum_nexus_uid=65531,
            ).strip()
            self.assertIn(out, ("True", "False"))
            return out == "True"

        directory = {"exists": True, "isdir": True}
        self.assertTrue(moves({**directory, "uid": 1000}, False))  # the upgrade
        self.assertFalse(moves({**directory, "uid": 65531}, False))  # moved
        self.assertFalse(moves({**directory, "uid": 0}, False))  # root's, never handed over
        self.assertTrue(moves({**directory, "uid": 0}, True))  # unfinished, closed to root
        self.assertTrue(moves({**directory, "uid": 65531}, True))  # finished but for the record
        self.assertFalse(moves({"exists": False}, False))  # fresh host
        self.assertFalse(moves({"exists": True, "isdir": False, "uid": 1000}, True))

    def test_settings_change_only_after_the_move(self) -> None:
        # A deploy refused by a key check or by the move leaves the settings a stopped Nexus would
        # start with as they were, so "start it as it was" holds.
        names = [t.get("name", "") for t in self.main]
        move = names.index("Move the data directory to the Nexus runtime account")
        self.assertLess(move, names.index("Write non-secret settings"))
        self.assertLess(move, names.index("Write secret settings"))
        self.assertLess(names.index("Write non-secret settings"), names.index("Install the systemd unit"))

    def test_an_unfinished_move_is_resumed(self) -> None:
        t = by_name(self.identity)
        names = [x.get("name", "") for x in self.identity]
        self.assertLess(
            names.index("Stat the record of an unfinished data directory move"),
            names.index("Decide whether the data directory changes owner"),
        )
        expr = t["Decide whether the data directory changes owner"]["ansible.builtin.set_fact"]["ferrum_nexus_data_owner_moves"]
        self.assertIn("!= 0", expr)  # never hands a root-owned directory over (unless a move was recorded)
        self.assertIn("!= (ferrum_nexus_uid | int)", expr)
        self.assertIn("ferrum_nexus_data_owner_record_stat.stat.exists", expr)
        record_stat = t["Stat the record of an unfinished data directory move"]["ansible.builtin.stat"]
        self.assertEqual(record_stat["path"], "{{ ferrum_nexus_data_dir }}/{{ ferrum_nexus_data_owner_record }}")

    def test_removal_deletes_only_the_account_the_role_creates(self) -> None:
        tasks = by_name(load("tasks/remove.yml"))
        user = tasks["Remove the Nexus runtime user (bastion_remove_data=true only)"]
        self.assertIn(
            "ferrum_nexus_remove_user[1:3] == [ferrum_nexus_uid | string, ferrum_nexus_gid_runtime | string]",
            user["when"],
        )
        group = tasks["Remove the Nexus runtime group (bastion_remove_data=true only)"]
        self.assertIn("ferrum_nexus_remove_group[1] == (ferrum_nexus_gid_runtime | string)", group["when"])


if __name__ == "__main__":
    unittest.main()
