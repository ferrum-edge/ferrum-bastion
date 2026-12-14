"""ferrum_container_runtime installs python3-debian before deb822_repository needs it (issue #50).

`ansible.builtin.deb822_repository` imports the `debian` Python library on the target. Minimal
Ubuntu 24.04 and Debian 12 hosts do not ship `python3-debian`, and ansible-core 2.17's module has
no `install_python_debian` option, so the role must install the package with apt, unconditionally,
before the repository task.

Run: python -m unittest discover -s tests/unit -p 'test_*.py'
"""

from __future__ import annotations

import unittest
from pathlib import Path

import yaml

REPO = Path(__file__).resolve().parents[2]
TASKS = REPO / "ansible" / "roles" / "ferrum_container_runtime" / "tasks" / "docker_debian.yml"


def _names(value) -> list:
    return value if isinstance(value, list) else [value]


def _module(task: dict) -> str | None:
    for key in task:
        if key.startswith("ansible.builtin."):
            return key.removeprefix("ansible.builtin.")
    return None


class PythonDebianBeforeDeb822(unittest.TestCase):
    def test_python3_debian_installed_before_repository(self) -> None:
        tasks = yaml.safe_load(TASKS.read_text(encoding="utf-8"))
        modules = [_module(t) for t in tasks]
        self.assertIn("deb822_repository", modules)
        repo_at = modules.index("deb822_repository")
        installs = [
            t
            for t in tasks[:repo_at]
            if _module(t) == "apt"
            and "python3-debian" in _names(t["ansible.builtin.apt"]["name"])
        ]
        self.assertEqual(len(installs), 1, "python3-debian must be installed with apt before deb822_repository")
        install = installs[0]
        self.assertEqual(install["ansible.builtin.apt"].get("state", "present"), "present")
        self.assertNotIn("when", install, "the python3-debian install must not be skipped on any Debian-family host")


if __name__ == "__main__":
    unittest.main()
