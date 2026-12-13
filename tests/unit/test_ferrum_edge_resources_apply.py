"""How the ferrum_edge role applies a changed file-mode resources document (issue #8).

The container unit bind-mounts the single resources file, and the validated swap
(ansible.builtin.copy) renames a new file over it, so a running container keeps the replaced
inode: a SIGHUP re-reads the previous document. The container method must restart; the binary
method reads the path again and keeps the hot reload. A host an earlier run left with a stale
mount (the file already current, so the copy changes nothing) is detected by comparing the inode
the running container has mounted (/proc/<pid>/root/<path>) with the live file.

Needs ansible-core (scripts/ci/requirements.txt); skipped without it.
Run: python -m unittest discover -s tests/unit -p 'test_*.py'
"""

from __future__ import annotations

import os
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

import yaml

REPO = Path(__file__).resolve().parents[2]
ROLE = REPO / "ansible" / "roles" / "ferrum_edge"
RESOURCES_TASK = "Install the resources document (validated before the swap)"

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


def _load(path: Path):
    return yaml.safe_load(path.read_text(encoding="utf-8"))


@unittest.skipIf(Templar is None, "ansible-core is not installed")
class ResourcesDocumentApply(unittest.TestCase):
    def setUp(self) -> None:
        tasks = [t for t in _load(ROLE / "tasks" / "main.yml") if t.get("name") == RESOURCES_TASK]
        self.assertEqual(len(tasks), 1, f"task {RESOURCES_TASK!r} not found exactly once")
        self.task = tasks[0]
        self.handlers = [h["name"] for h in _load(ROLE / "handlers" / "main.yml")]

    def notified(self, install_method: str) -> list[str]:
        notify = self.task["notify"]
        notify = notify if isinstance(notify, list) else [notify]
        templar = Templar(loader=DataLoader(), variables={"ferrum_edge_install_method": install_method})
        out = [templar.template(trust_as_template(n)) for n in notify]
        for name in out:
            self.assertIn(name, self.handlers, f"{install_method}: notifies unknown handler {name!r}")
        return out

    def test_container_method_restarts_to_mount_the_new_file(self) -> None:
        self.assertEqual(self.notified("container"), ["Restart ferrum-edge"])

    def test_binary_method_keeps_the_sighup_reload(self) -> None:
        self.assertEqual(self.notified("binary"), ["Reload ferrum-edge"])

    def test_the_swap_is_still_validated_first(self) -> None:
        self.assertEqual(self.task["ansible.builtin.copy"]["validate"], "{{ ferrum_edge_validate_cmd }}")


STALE_TASKS = "Find the running Edge container's process"


@unittest.skipIf(shutil.which("ansible-playbook") is None, "ansible-playbook is not installed")
class StaleContainerMount(unittest.TestCase):
    """Runs the role's own detection tasks on the controller with stand-in files: the container's
    /proc/<pid>/root is a directory under a temporary root, and the runtime's `inspect` prints a
    fixed pid."""

    PID = "4242"

    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp(prefix="bastion-edge-stale-"))
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.live = self.tmp / "etc" / "ferrum" / "resources.yaml"
        self.live.parent.mkdir(parents=True)
        self.live.write_text("version: '1'\n", encoding="utf-8")
        # What the role stats: /proc/<pid>/root + the live path, under the temporary root.
        self.mounted = Path(f"{self.tmp}/proc/{self.PID}/root{self.live}")
        self.mounted.parent.mkdir(parents=True)
        tasks = _load(ROLE / "tasks" / "main.yml")
        start = next(i for i, t in enumerate(tasks) if t.get("name") == STALE_TASKS)
        selected = tasks[start : start + 3]
        self.inspect = selected[0]["ansible.builtin.command"]
        argv = self.inspect["argv"]
        # Clean environment (no DOCKER_HOST/CONTAINER_HOST from the host's), then the runtime.
        self.assertEqual(argv[:2], ["/usr/bin/env", "-i"], argv)
        self.assertEqual(argv[argv.index("{{ ferrum_edge_runtime_bin }}") + 1], "inspect", argv)
        self.inspect["argv"] = ["echo", self.PID]
        for i in (0, 1):
            proc = selected[1]["loop"][i]
            self.assertTrue(proc.startswith("/proc/"), proc)
            selected[1]["loop"][i] = f"{self.tmp}{proc}"
        self.selected = selected
        playbook = [
            {
                "hosts": "localhost",
                "gather_facts": False,
                "vars": {
                    "ferrum_edge_mode": "file",
                    "ferrum_edge_runtime_bin": "/usr/bin/docker",
                    "ferrum_edge_container_name": "ferrum-edge",
                    "ferrum_edge_resources_path": str(self.live),
                },
                "tasks": selected,
                "handlers": [{"name": "Restart ferrum-edge", "ansible.builtin.debug": {"msg": "RESTART-HANDLER"}}],
            }
        ]
        self.playbook_data = playbook
        self.playbook = self.tmp / "playbook.yml"

    def run_playbook(self, install_method: str):
        self.playbook.write_text(yaml.safe_dump(self.playbook_data, sort_keys=False), encoding="utf-8")
        env = dict(os.environ, ANSIBLE_LOCAL_TEMP=str(self.tmp / ".ansible"), ANSIBLE_NOCOLOR="1")
        return subprocess.run(
            ["ansible-playbook", "-i", "localhost,", "-c", "local", str(self.playbook),
             "-e", f"ferrum_edge_install_method={install_method}"],
            capture_output=True, text=True, env=env, timeout=300, check=False,
        )

    def restarts(self, install_method: str = "container") -> bool:
        out = self.run_playbook(install_method)
        self.assertEqual(out.returncode, 0, out.stdout + out.stderr)
        return "RESTART-HANDLER" in out.stdout

    def test_current_mount_does_not_restart(self) -> None:
        os.link(self.live, self.mounted)
        self.assertFalse(self.restarts())

    def test_replaced_document_still_mounted_restarts(self) -> None:
        os.link(self.live, self.mounted)
        swap = self.live.with_name(".resources.tmp")
        swap.write_text("version: '1'\nproxies: []\n", encoding="utf-8")
        os.replace(swap, self.live)  # what ansible.builtin.copy does
        self.assertTrue(self.restarts())

    def test_running_container_without_the_document_mounted_restarts(self) -> None:
        # For example the resources path changed and the run that changed it never restarted.
        self.assertTrue(self.restarts())

    def test_no_running_container_does_not_restart(self) -> None:
        self.inspect["argv"] = ["echo", "0"]  # a stopped container
        self.assertFalse(self.restarts())
        self.inspect["argv"] = ["sh", "-c", "echo 'Error: No such container: ferrum-edge' >&2; exit 1"]
        self.assertFalse(self.restarts())
        shutil.rmtree(self.tmp / "proc")  # a pid without a mount namespace to look into
        self.inspect["argv"] = ["echo", self.PID]
        self.assertFalse(self.restarts())

    def test_other_inspect_errors_fail_the_run(self) -> None:
        self.inspect["argv"] = ["sh", "-c", "echo 'Cannot connect to the Docker daemon' >&2; exit 1"]
        out = self.run_playbook("container")
        self.assertNotEqual(out.returncode, 0, out.stdout)
        self.assertNotIn("RESTART-HANDLER", out.stdout)

    def test_binary_method_skips_the_check(self) -> None:
        self.assertFalse(self.restarts("binary"))


if __name__ == "__main__":
    unittest.main()
