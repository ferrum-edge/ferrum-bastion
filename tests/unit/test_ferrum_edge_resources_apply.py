"""How the ferrum_edge role applies a changed file-mode resources document (issue #8).

The container unit bind-mounts the single resources file, and the validated swap
(ansible.builtin.copy) renames a new file over it, so a running container keeps the replaced
inode: a SIGHUP re-reads the previous document. The container method must restart; the binary
method reads the path again and keeps the hot reload.

Needs ansible-core (scripts/ci/requirements.txt); skipped without it.
Run: python -m unittest discover -s tests/unit -p 'test_*.py'
"""

from __future__ import annotations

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


if __name__ == "__main__":
    unittest.main()
