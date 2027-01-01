"""Every Python helper the Ansible bundle runs on a host runs isolated, from / (issue #93).

The roles run inline helpers as `python3 -c '<script>'` through ansible.builtin.command, as root
(ansible.cfg sets `become = true`). Without `-I`, Python puts the working directory first on
sys.path and honours PYTHON* variables; without `chdir`, the command inherits the module's working
directory, normally the connecting user's home. A `json.py` there would then run as root. Each
helper must pass `-I` before its script and set `chdir: /`, in argv form (a command string or the
shell module would hide the interpreter's flags from this check).

Pure YAML; needs PyYAML only.
Run: python -m unittest discover -s tests/unit -p 'test_*.py'
"""

from __future__ import annotations

import re
import unittest
from pathlib import Path

import yaml

REPO = Path(__file__).resolve().parents[2]
BUNDLE = REPO / "ansible"

COMMAND_MODULES = {"command", "ansible.builtin.command", "ansible.legacy.command"}
STRING_MODULES = {
    "shell", "ansible.builtin.shell", "ansible.legacy.shell",
    "raw", "ansible.builtin.raw", "ansible.legacy.raw",
}
TASK_LISTS = ("tasks", "pre_tasks", "post_tasks", "handlers", "block", "rescue", "always")
# The interpreter as argv[0] (a path, a name or the ansible_python_interpreter template), or as a
# word of a command string.
PYTHON = re.compile(r"python")
PYTHON_WORD = re.compile(r"(?:^|[\s/])python[0-9.]*(?:\s|$)")


def task_lists(node):
    """Every task in a YAML document: plays, task files and nested blocks."""
    if isinstance(node, list):
        for item in node:
            yield from task_lists(item)
    elif isinstance(node, dict):
        yield node
        for key in TASK_LISTS:
            if isinstance(node.get(key), list):
                yield from task_lists(node[key])


def python_commands(path: Path):
    """(task name, module, args) of each command-like task that mentions a Python interpreter."""
    docs = [d for d in yaml.safe_load_all(path.read_text(encoding="utf-8")) if d is not None]
    for task in task_lists(docs):
        for module in COMMAND_MODULES | STRING_MODULES:
            if module not in task:
                continue
            args = task[module]
            argv = args.get("argv") if isinstance(args, dict) else None
            if isinstance(argv, list):
                runs_python = bool(argv) and isinstance(argv[0], str) and bool(PYTHON.search(argv[0]))
            else:
                line = args.get("cmd", "") if isinstance(args, dict) else args
                runs_python = isinstance(line, str) and bool(PYTHON_WORD.search(line))
            if runs_python:
                yield task.get("name", "<unnamed>"), module, args


def bundle_files() -> list[Path]:
    return sorted(p for p in BUNDLE.rglob("*.yml") if "/vendor/" not in p.as_posix())


def violations(path: Path) -> list[str]:
    out = []
    for name, module, args in python_commands(path):
        where = f"{path.relative_to(REPO) if path.is_relative_to(REPO) else path}: {name!r}"
        if module in STRING_MODULES or not isinstance(args, dict) or "argv" not in args:
            out.append(f"{where}: runs Python through a command string; use ansible.builtin.command argv")
            continue
        argv = args["argv"]
        flags = argv[1 : argv.index("-c")] if "-c" in argv else argv[1:2]
        if "-I" not in flags:
            out.append(f"{where}: argv {argv[:3]} lacks -I before the script")
        if args.get("chdir") != "/":
            out.append(f"{where}: chdir is {args.get('chdir')!r}, not '/'")
    return out


class PythonHelpersRunIsolated(unittest.TestCase):
    def test_every_helper_uses_isolated_mode_from_root(self) -> None:
        problems = [v for path in bundle_files() for v in violations(path)]
        self.assertEqual(problems, [], "\n".join(problems))

    def test_the_helpers_are_found(self) -> None:
        # Guards the scan itself: if it stopped seeing the helpers, the check above would pass vacuously.
        found = {
            (path.relative_to(BUNDLE).as_posix(), name)
            for path in bundle_files()
            for name, _, _ in python_commands(path)
        }
        files = {f for f, _ in found}
        self.assertGreaterEqual(len(found), 13, sorted(found))
        for expected in (
            "roles/ferrum_host/tasks/check_unmanaged_product.yml",
            "roles/ferrum_host/tasks/persist_legacy_data_dirs.yml",
            "roles/ferrum_host/tasks/record_data_dir_binding.yml",
            "roles/ferrum_host/tasks/record_product_group.yml",
            "roles/ferrum_host/tasks/record_service_state.yml",
            "roles/ferrum_host/tasks/remove.yml",
            "roles/ferrum_host/tasks/remove_verified_data_dir.yml",
            "roles/ferrum_host/tasks/resolve_paths.yml",
            "roles/ferrum_host/tasks/stop_and_disable_unit.yml",
            "roles/ferrum_host/tasks/verify_kept.yml",
            "roles/ferrum_edge/tasks/selinux_paths.yml",
            "roles/ferrum_nexus/tasks/selinux_paths.yml",
            "roles/ferrum_nexus/tasks/data_owner_walk.yml",
        ):
            self.assertIn(expected, files)

    def test_the_check_refuses_what_issue_93_describes(self) -> None:
        tmp = Path(self._tmpdir()) / "tasks.yml"
        cases = {
            "no -I": {"argv": ["{{ ansible_python_interpreter | default('python3') }}", "-c", "print(1)"], "chdir": "/"},
            "no chdir": {"argv": ["python3", "-I", "-c", "print(1)"]},
            "other chdir": {"argv": ["python3", "-I", "-c", "print(1)"], "chdir": "/tmp"},
            "-I after the script": {"argv": ["python3", "-c", "print(1)", "-I"], "chdir": "/"},
            "command string": {"cmd": "python3 -I -c 'print(1)'", "chdir": "/"},
        }
        for label, args in cases.items():
            with self.subTest(label):
                tmp.write_text(yaml.safe_dump([{"name": label, "ansible.builtin.command": args}]), encoding="utf-8")
                self.assertTrue(violations(tmp), label)
        nested = [{"name": "outer", "block": [{"name": "inner", "ansible.builtin.shell": "/usr/bin/python3 -I -c 'x'"}]}]
        tmp.write_text(yaml.safe_dump(nested), encoding="utf-8")
        self.assertTrue(violations(tmp))
        ok = {"argv": ["{{ ansible_python_interpreter | default('python3') }}", "-I", "-c", "print(1)"], "chdir": "/"}
        tmp.write_text(yaml.safe_dump([{"name": "ok", "ansible.builtin.command": ok}]), encoding="utf-8")
        self.assertEqual(violations(tmp), [])

    def _tmpdir(self) -> str:
        import shutil
        import tempfile

        d = tempfile.mkdtemp(prefix="bastion-py-helpers-")
        self.addCleanup(shutil.rmtree, d, True)
        return d


if __name__ == "__main__":
    unittest.main()
