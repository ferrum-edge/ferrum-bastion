"""The product roles restart a service that still runs with what was installed before.

A role restarts its service only when one of its tasks changed something. A run that is killed
between the change and the restart leaves the old process running, and the next run changes nothing.
`ferrum_host/tasks/outdated_service.yml` finds such a service; its script runs here against a real
process (Linux only) with a stand-in for `systemctl show`. tests/integration/ansible covers the
Edge role against systemd.

Needs PyYAML.
Run: python -m unittest discover -s tests/unit -p 'test_*.py'
"""

from __future__ import annotations

import contextlib
import io
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path
from unittest import mock

import yaml

ROLES = Path(__file__).resolve().parents[2] / "ansible" / "roles"
CHECK = ROLES / "ferrum_host" / "tasks" / "outdated_service.yml"


def tasks(path: Path) -> list[dict]:
    return yaml.safe_load(path.read_text(encoding="utf-8"))


def script() -> str:
    argv = tasks(CHECK)[0]["ansible.builtin.command"]["argv"]
    return argv[argv.index("-c") + 1]


def check_vars(path: Path) -> dict:
    """The variables a role's task file passes to the check."""
    [task] = [
        t for t in tasks(path)
        if t.get("ansible.builtin.include_role", {}).get("tasks_from") == "outdated_service.yml"
    ]
    return task["vars"]


@unittest.skipUnless(os.path.exists("/proc/self/stat"), "needs Linux's /proc")
class OutdatedService(unittest.TestCase):
    def setUp(self) -> None:
        self.dir = Path(tempfile.mkdtemp(prefix="bastion-outdated-"))
        self.addCleanup(shutil.rmtree, self.dir, True)
        self.binary = self.dir / "sleep"
        shutil.copy(shutil.which("sleep"), self.binary)
        self.unit = self.dir / "ferrum-edge.service"
        self.unit.write_text("[Service]\n", encoding="utf-8")
        self.process = subprocess.Popen([str(self.binary), "300"])
        self.addCleanup(self.stop)
        self.started = time.time()

    def stop(self) -> None:
        self.process.kill()
        self.process.wait()

    def reasons(self, pid: int | None = None, recorded: float | None = None, image: str = "") -> list[str]:
        stamp = time.strftime("%a %Y-%m-%d %H:%M:%S UTC", time.gmtime(recorded or self.started))
        show = f"MainPID={self.process.pid if pid is None else pid}\nExecMainStartTimestamp={stamp}\n"
        argv = ["-c", "ferrum-edge.service", "" if image else str(self.binary), image,
                json.dumps([str(self.unit), str(self.dir / "absent.env")])]
        out = io.StringIO()
        with (
            mock.patch.object(subprocess, "run", return_value=mock.Mock(stdout=show)),
            mock.patch.object(sys, "argv", argv),
            contextlib.redirect_stdout(out),
            contextlib.suppress(SystemExit),
        ):
            exec(compile(script(), str(CHECK), "exec"), {"__name__": "__main__"})
        return json.loads(out.getvalue())

    def write_later(self, seconds: float) -> None:
        os.utime(self.unit, (self.started + seconds, self.started + seconds))

    def replace_binary(self, suffix: bytes) -> None:
        new = self.dir / "new"
        new.write_bytes(self.binary.read_bytes() + suffix)
        new.chmod(0o755)
        new.replace(self.binary)

    def test_a_current_service_has_no_reason(self) -> None:
        self.write_later(-60)
        self.assertEqual(self.reasons(), [])

    def test_a_replaced_binary(self) -> None:
        self.write_later(-60)
        self.replace_binary(b"\n")
        self.assertEqual(self.reasons(), [f"it runs another binary than {self.binary}"])

    def test_the_same_binary_installed_again(self) -> None:
        self.write_later(-60)
        self.replace_binary(b"")
        self.assertEqual(self.reasons(), [])

    def test_a_file_written_after_the_start(self) -> None:
        self.write_later(60)
        self.assertEqual(self.reasons(), [f"{self.unit} was written after it started"])

    def test_a_clock_set_back_after_the_start(self) -> None:
        # systemd recorded the start an hour ahead of today's clock, and the file was written before it.
        self.write_later(3500)
        self.assertEqual(self.reasons(recorded=self.started + 3600), [])

    def test_a_clock_set_forward_after_the_start(self) -> None:
        # Booted with a clock a day behind: the file is newer than what systemd recorded, not than the start.
        self.write_later(-60)
        self.assertEqual(self.reasons(recorded=self.started - 86400), [])

    def test_another_image(self) -> None:
        # The image is a whole argument of the main process; "300" stands in for it here. The unit file
        # is older than the process, as after a container that ended and was started again.
        self.write_later(-60)
        self.assertEqual(self.reasons(image="300"), [])
        for other in ("301", "30"):
            self.assertEqual(self.reasons(image=other), [f"it runs another image than {other}"])

    def test_a_service_that_does_not_run(self) -> None:
        self.write_later(60)
        self.assertEqual(self.reasons(pid=0), [])
        self.stop()
        self.assertEqual(self.reasons(), [])


class RolesUseTheCheck(unittest.TestCase):
    PRODUCTS = ("edge", "foundry", "nexus")

    def test_every_file_a_restart_loads_is_compared(self) -> None:
        for product in self.PRODUCTS:
            with self.subTest(product):
                role = ROLES / f"ferrum_{product}" / "tasks"
                restart = f"Restart ferrum-{product}"
                written = {
                    task[module]["dest"]
                    for path in role.glob("*.yml")
                    for task in tasks(path)
                    if task.get("notify") == restart
                    for module in ("ansible.builtin.copy", "ansible.builtin.template")
                    if module in task
                }
                given = check_vars(role / "main.yml")
                compared = set(given["ferrum_host_outdated_files"])
                self.assertIn(f"ferrum_{product}_image", given["ferrum_host_outdated_image"])
                if product == "edge":
                    self.assertIn("ferrum_edge_binary_path", given["ferrum_host_outdated_binary"])
                    self.assertIn("== 'container'", given["ferrum_host_outdated_image"])
                    compared.add("{{ ferrum_edge_binary_path }}")
                self.assertEqual(written, compared)

    def test_deploy_restarts_before_the_handlers_run_and_verify_refuses(self) -> None:
        for product in self.PRODUCTS:
            with self.subTest(product):
                role = ROLES / f"ferrum_{product}" / "tasks"
                main = tasks(role / "main.yml")
                when = "ferrum_host_outdated_reasons | length > 0"
                [restart] = [i for i, t in enumerate(main) if t.get("when") == when]
                self.assertEqual(main[restart]["notify"], f"Restart ferrum-{product}")
                [flush] = [i for i, t in enumerate(main) if t.get("ansible.builtin.meta") == "flush_handlers"]
                self.assertLess(restart, flush)
                self.assertEqual(check_vars(role / "verify.yml"), check_vars(role / "main.yml"))
                self.assertTrue(any(
                    t.get("ansible.builtin.assert", {}).get("that") == "ferrum_host_outdated_reasons | length == 0"
                    for t in tasks(role / "verify.yml")
                ))


if __name__ == "__main__":
    unittest.main()
