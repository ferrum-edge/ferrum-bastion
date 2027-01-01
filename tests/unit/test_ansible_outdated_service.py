"""The product roles restart or reload a service that still runs with what was installed before.

A role restarts or reloads its service only when one of its tasks changed something. A run that is
killed between the change and the restart leaves the old process running, and the next run changes
nothing. `ferrum_host/tasks/outdated_service.yml` finds such a service, with the help of a record that
`ferrum_host/tasks/record_service_state.yml` keeps of the files the process was started with (issues
#171 and #173). Their script runs here against a real process (Linux only) with a stand-in for
`systemctl show`. tests/integration/ansible covers the Edge role against systemd.

Needs PyYAML.
Run: python -m unittest discover -s tests/unit -p 'test_*.py'
"""

from __future__ import annotations

import contextlib
import functools
import hashlib
import io
import itertools
import json
import os
import shutil
import stat
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path
from unittest import mock

import yaml

ROLES = Path(__file__).resolve().parents[2] / "ansible" / "roles"
STATE = ROLES / "ferrum_host" / "tasks" / "record_service_state.yml"
SECRET = "0123456789abcdef-test-only"


def load(path: Path):
    return yaml.safe_load(path.read_text(encoding="utf-8"))


@functools.cache
def script():
    argv = load(STATE)[0]["ansible.builtin.command"]["argv"]
    return compile(argv[argv.index("-c") + 1], str(STATE), "exec")


def stamp(at: float) -> str:
    return time.strftime("%a %Y-%m-%d %H:%M:%S UTC", time.gmtime(at))


@unittest.skipUnless(os.path.exists("/proc/self/stat"), "needs Linux's /proc")
class RunningService(unittest.TestCase):
    """A service with every kind of file, and what systemd says about it. Files are an hour old."""

    def setUp(self) -> None:
        self.dir = Path(tempfile.mkdtemp(prefix="bastion-outdated-"))
        self.addCleanup(shutil.rmtree, self.dir, True)
        self.binary = self.dir / "sleep"
        shutil.copy(shutil.which("sleep"), self.binary)
        self.unit = self.dir / "ferrum-edge.service"
        self.env = self.dir / "ferrum-edge.env"
        self.secrets = self.dir / "ferrum-edge.secrets.env"
        self.resources = self.dir / "resources.yaml"
        self.record = self.dir / ".bastion-service-edge.json"
        self.start_files = [self.unit, self.env, self.secrets]
        self.files = [*self.start_files, self.resources]
        for path in self.files:
            self.write(path, "first")
        self.process = None
        self.read: dict[Path, str] = {}
        self.restart()
        self.addCleanup(self.stop)

    def write(self, path: Path, text: str, age: float = 3600) -> None:
        # An hour old by default: nothing may depend on the time when there is a record.
        path.write_text(f"KEY={SECRET}-{text}\n", encoding="utf-8")
        self.touch(path, -age)

    @staticmethod
    def touch(path: Path, seconds: float) -> None:
        at = time.time() + seconds
        os.utime(path, (at, at))

    def stop(self) -> None:
        if self.process:
            self.process.kill()
            self.process.wait()

    def restart(self) -> None:
        self.stop()
        self.process = subprocess.Popen([str(self.binary), "300"])
        self.started = time.time()
        self.show = {
            "MainPID": self.process.pid, "InvocationID": os.urandom(16).hex(), "NeedDaemonReload": "no",
            "ExecMainStartTimestamp": stamp(self.started),
        }
        self.state_changed()
        self.read = {path: self.content(path) for path in self.files}

    def reload(self) -> None:
        self.state_changed()
        self.read[self.resources] = self.content(self.resources)

    def state_changed(self) -> None:
        self.show["StateChangeTimestamp"] = stamp(time.time())
        self.show["StateChangeTimestampMonotonic"] = str(time.monotonic_ns())

    @staticmethod
    def content(path: Path) -> str | None:
        return path.read_text(encoding="utf-8") if path.exists() else None

    def run_script(self, mode: str, image: str = "") -> str:
        service = {
            "unit": "ferrum-edge.service", "record": str(self.record), "binary": "" if image else str(self.binary),
            "image": image, "start_files": [*map(str, self.start_files), ""], "reload_files": [str(self.resources), ""],
        }
        show = "".join(f"{name}={value}\n" for name, value in self.show.items())
        out = io.StringIO()
        with (
            mock.patch.object(subprocess, "run", return_value=mock.Mock(stdout=show)),
            mock.patch.object(sys, "argv", ["-c", mode, json.dumps(service)]),
            contextlib.redirect_stdout(out),
        ):
            try:
                exec(script(), {"__name__": "__main__"})
            except SystemExit as end:
                if end.code:
                    raise
        return out.getvalue()

    def check(self, image: str = "") -> dict[str, list[str]]:
        return json.loads(self.run_script("check", image))

    def reasons(self, image: str = "") -> list[str]:
        found = self.check(image)
        self.assertEqual(found["reload"], [])
        return found["restart"]

    def reload_reasons(self) -> list[str]:
        found = self.check()
        self.assertEqual(found["restart"], [])
        return found["reload"]

    def assertCurrent(self) -> None:
        self.assertEqual(self.check(), {"restart": [], "reload": []})

    def recorded(self) -> dict:
        return json.loads(self.record.read_text(encoding="utf-8"))

    def replace_binary(self, suffix: bytes) -> None:
        new = self.dir / "new"
        new.write_bytes(self.binary.read_bytes() + suffix)
        new.chmod(0o755)
        new.replace(self.binary)


class WithoutARecord(RunningService):
    """A host that an earlier version deployed, or whose record was deleted."""

    def test_a_current_service_has_no_reason(self) -> None:
        self.assertCurrent()
        self.assertFalse(self.record.exists())

    def test_a_replaced_binary(self) -> None:
        self.replace_binary(b"\n")
        self.assertEqual(self.reasons(), [f"it runs another binary than {self.binary}"])

    def test_the_same_binary_installed_again(self) -> None:
        self.replace_binary(b"")
        self.assertCurrent()

    def test_a_file_written_after_the_start(self) -> None:
        self.touch(self.unit, 60)
        self.assertEqual(self.reasons(), [f"{self.unit} was written after it started"])

    def test_a_clock_set_back_after_the_start(self) -> None:
        # systemd recorded the start an hour ahead of today's clock, and the file was written before it.
        self.touch(self.unit, 3500)
        self.show["ExecMainStartTimestamp"] = stamp(self.started + 3600)
        self.assertCurrent()

    def test_a_clock_set_forward_after_the_start(self) -> None:
        # Booted with a clock a day behind: the file is newer than what systemd recorded, not than the start.
        self.touch(self.unit, -60)
        self.show["ExecMainStartTimestamp"] = stamp(self.started - 86400)
        self.assertCurrent()

    def test_another_image(self) -> None:
        # The image is a whole argument of the main process; "300" stands in for it here. The unit file
        # is older than the process, as after a container that ended and was started again.
        self.assertEqual(self.reasons(image="300"), [])
        for other in ("301", "30"):
            self.assertEqual(self.reasons(image=other), [f"it runs another image than {other}"])

    def test_a_service_that_does_not_run(self) -> None:
        self.touch(self.unit, 60)
        self.stop()
        self.assertCurrent()
        self.show["MainPID"] = 0
        self.assertCurrent()
        self.run_script("seed")
        self.assertFalse(self.record.exists())

    def test_a_missed_reload(self) -> None:
        # Issue #171. The unit's state has changed since the last reload, or since the start.
        self.show["StateChangeTimestamp"] = stamp(self.started - 60)
        self.show["ExecMainStartTimestamp"] = stamp(self.started - 86400)
        self.touch(self.resources, 60)
        self.assertEqual(self.reload_reasons(), [f"{self.resources} was written after its last start or reload"])
        # The service was reloaded after that: nothing to do, on a converged host neither.
        self.show["StateChangeTimestamp"] = stamp(self.started + 60)
        self.assertCurrent()

    def test_a_restart_loads_what_a_reload_would(self) -> None:
        self.touch(self.resources, 60)
        self.touch(self.env, 60)
        self.assertEqual(self.reasons(), [f"{self.env} was written after it started"])

    def test_the_first_record_does_not_hide_an_outdated_file(self) -> None:
        for path, kind in ((self.env, "restart"), (self.resources, "reload")):
            with self.subTest(path.name):
                self.record.unlink(missing_ok=True)
                self.touch(path, 60)
                self.run_script("seed")
                self.assertIsNone(self.recorded()["files"][str(path)])
                self.touch(path, -3600)  # whatever the time says from now on
                self.assertIn(str(path), self.check()[kind][0])
                self.restart()

    def test_an_unloaded_unit(self) -> None:
        self.show["NeedDaemonReload"] = "yes"
        self.assertEqual(self.reasons(), ["systemd has not loaded its current unit and drop-ins"])
        # A run that ended between `systemctl daemon-reload` and the restart.
        self.run_script("seed")
        self.show["NeedDaemonReload"] = "no"
        self.assertEqual(self.reasons(), [f"{self.unit} may have changed since it started"])


class WithARecord(RunningService):
    def setUp(self) -> None:
        super().setUp()
        self.run_script("seed")

    def test_a_changed_file_whose_time_says_nothing(self) -> None:
        # Issue #173: an old time that was kept, a clock that was set back or forward, the same second.
        for path in self.start_files:
            with self.subTest(path.name):
                self.write(path, "second")
                self.assertEqual(self.reasons(), [f"{path} changed since it started"])
                self.write(path, "first")
                self.assertCurrent()

    def test_a_changed_document_whose_time_says_nothing(self) -> None:
        self.write(self.resources, "second")
        self.assertEqual(self.reload_reasons(), [f"{self.resources} changed since its last start or reload"])

    def test_a_removed_and_an_added_file(self) -> None:
        self.secrets.unlink()
        self.assertEqual(self.reasons(), [f"{self.secrets} changed since it started"])
        self.restart()
        self.run_script("commit")
        self.assertEqual(self.recorded()["files"][str(self.secrets)], "missing")
        self.assertCurrent()
        self.write(self.secrets, "first")
        self.assertEqual(self.reasons(), [f"{self.secrets} changed since it started"])

    def test_the_same_content_written_again(self) -> None:
        for path in self.files:
            self.touch(path, 60)
        self.assertCurrent()

    def test_another_process_with_the_same_files(self) -> None:
        # It crashed, the host was restarted, or somebody restarted it. It must not restart once more.
        self.restart()
        self.assertCurrent()
        self.run_script("seed")
        self.assertEqual(self.recorded()["invocationId"], self.show["InvocationID"])
        self.assertCurrent()

    def test_files_changed_and_put_back_around_a_restart(self) -> None:
        # The process runs with settings that are neither recorded nor installed; only the time shows it.
        self.write(self.env, "by hand")
        self.restart()
        self.write(self.env, "first", age=-60)
        self.assertEqual(self.reasons(), [f"{self.env} was written after it started"])

    def test_a_document_changed_and_put_back_around_a_reload(self) -> None:
        self.write(self.resources, "by hand")
        self.reload()
        self.write(self.resources, "first", age=-60)
        self.assertEqual(self.reload_reasons(), [f"{self.resources} was written after its last start or reload"])

    def test_seed_keeps_the_digest_of_what_the_process_reads(self) -> None:
        before = self.recorded()["files"]
        self.write(self.env, "second")
        self.write(self.resources, "second")
        self.run_script("seed")
        self.assertEqual(self.recorded()["files"], before)
        # Another process may have read either version.
        self.restart()
        self.run_script("seed")
        self.assertEqual({p for p, d in self.recorded()["files"].items() if d is None}, {str(self.env), str(self.resources)})

    def test_commit_refuses_a_service_that_was_not_restarted_or_reloaded(self) -> None:
        for path in self.files:
            with self.subTest(path.name):
                before = self.record.read_text(encoding="utf-8")
                self.write(path, "second")
                with self.assertRaisesRegex(SystemExit, f"^ferrum-edge.service still runs with an earlier {path}. Deploy again.$"):
                    self.run_script("commit")
                self.assertEqual(self.record.read_text(encoding="utf-8"), before)
                self.write(path, "first")

    def test_commit_refuses_a_service_that_does_not_run(self) -> None:
        self.stop()
        for pid in (self.process.pid, 0):
            self.show["MainPID"] = pid
            with self.assertRaisesRegex(SystemExit, "^ferrum-edge.service does not run.$"):
                self.run_script("commit")

    def test_commit_does_not_rewrite_an_unchanged_record(self) -> None:
        before = self.record.stat()
        self.run_script("commit")
        self.run_script("seed")
        self.assertEqual((self.record.stat().st_ino, self.record.stat().st_mtime_ns), (before.st_ino, before.st_mtime_ns))


class RecordFile(RunningService):
    def test_only_root_can_read_it_and_it_gives_no_secret_away(self) -> None:
        old = os.umask(0)
        self.addCleanup(os.umask, old)
        printed = "".join(self.run_script(mode) for mode in ("seed", "check", "commit"))
        self.write(self.secrets, "second")
        printed += self.run_script("check")
        found = self.record.lstat()
        self.assertEqual((stat.S_IMODE(found.st_mode), found.st_uid), (0o600, os.geteuid()))
        content = self.recorded()
        self.assertEqual(
            set(content),
            {"version", "unit", "invocationId", "mainPid", "stateChange", "hmacKey", "files"},
        )
        self.assertRegex(content["hmacKey"], "^[0-9a-f]{64}$")
        plain = {hashlib.sha256(path.read_bytes()).hexdigest() for path in self.files}
        for path in self.files:
            self.assertRegex(content["files"][str(path)], "^[0-9a-f]{64}$")
            self.assertNotIn(content["files"][str(path)], plain)
        self.assertNotIn(SECRET, self.record.read_text(encoding="utf-8"))
        for value in (SECRET, content["hmacKey"], *content["files"].values()):
            self.assertNotIn(value, printed)
        # Two hosts with the same secret do not show that.
        self.record.unlink()
        self.run_script("seed")
        self.assertNotEqual(self.recorded()["files"][str(self.env)], content["files"][str(self.env)])

    def test_anything_else_in_its_place_is_refused(self) -> None:
        other = self.dir / "other"
        other.write_text("{}", encoding="utf-8")
        other.chmod(0o600)

        def readable() -> None:
            self.run_script("seed")
            self.record.chmod(0o640)

        for name, put in {
            "symlink": lambda: self.record.symlink_to(other),
            "dangling symlink": lambda: self.record.symlink_to(self.dir / "nothing"),
            "directory": self.record.mkdir,
            "pipe": lambda: os.mkfifo(self.record, 0o600),
            "readable by a group": readable,
        }.items():
            put()
            for mode in ("seed", "check", "commit"):
                with self.subTest(name, mode=mode), self.assertRaisesRegex(SystemExit, f"^Refusing {self.record}: "):
                    self.run_script(mode)
            self.record.rmdir() if name == "directory" else self.record.unlink()
        self.assertEqual(other.read_text(encoding="utf-8"), "{}")

    def test_a_write_does_not_follow_a_link_and_replaces_an_unfinished_one(self) -> None:
        other = self.dir / "other"
        other.write_text("kept", encoding="utf-8")
        temporary = Path(f"{self.record}.tmp")
        for put in (lambda: temporary.symlink_to(other), lambda: temporary.write_text("{", encoding="utf-8")):
            self.record.unlink(missing_ok=True)
            put()
            self.run_script("seed")
            self.assertCurrent()
            self.assertFalse(os.path.lexists(temporary))
        self.assertEqual(other.read_text(encoding="utf-8"), "kept")

    def test_content_of_another_version_counts_as_no_record(self) -> None:
        self.run_script("seed")
        good = self.recorded()
        for bad in ("", "[]", "{}", json.dumps(good | {"version": 2}), json.dumps(good | {"hmacKey": "00"}), json.dumps(good | {"files": 1})):
            with self.subTest(bad[:20]):
                self.record.write_text(bad, encoding="utf-8")
                self.assertCurrent()
                self.run_script("seed")
                self.assertEqual(self.recorded()["version"], 1)
                self.assertCurrent()


class Interruptions(RunningService):
    """A run can end after any step. What the process has not read must never go unnoticed, and the next
    run restarts or reloads the service at most once. Every file keeps an old time."""

    STEPS = ("seed", "write", "apply", "commit")

    def deploy(self, path: Path, text: str, last: str = "commit") -> list[str]:
        """The steps of a product role that change one file, without the notification of its task."""
        done = []
        for step in self.STEPS:
            if step == "write":
                self.write(path, text)
            elif step == "apply":
                found = self.check()
                if found["restart"]:
                    self.restart()
                    done.append("restart")
                elif found["reload"]:
                    self.reload()
                    done.append("reload")
            else:
                self.run_script(step)
            if step == last:
                break
        return done

    def assertNoticed(self) -> None:
        for path in self.files:
            if self.read[path] != self.content(path):
                found = self.check()
                self.assertIn(str(path), " ".join(found["restart"] + found["reload"]))

    def test_no_state_goes_unnoticed(self) -> None:
        nothing = lambda: None  # noqa: E731
        for path in self.files:
            for first, between, text, second in itertools.product(
                self.STEPS, (nothing, self.restart), ("second", "first"), self.STEPS
            ):
                # Deploy "second" up to one step; maybe the service restarts by itself; then deploy the same
                # again, or go back to "first", up to another step; then deploy that to the end.
                with self.subTest(path.name, first=first, restarted=between is self.restart, then=text, second=second):
                    self.record.unlink(missing_ok=True)
                    self.write(path, "first")
                    self.restart()
                    self.assertEqual(self.deploy(path, "first"), [])  # the first record restarts nothing
                    self.deploy(path, "second", last=first)
                    self.assertNoticed()
                    between()
                    self.assertNoticed()
                    self.deploy(path, text, last=second)
                    self.assertNoticed()
                    self.assertLessEqual(len(self.deploy(path, text)), 1)
                    self.assertEqual(self.read, {p: self.content(p) for p in self.files})
                    self.assertEqual(self.deploy(path, text), [])
                    self.assertCurrent()


class RolesUseTheCheck(unittest.TestCase):
    PRODUCTS = ("edge", "foundry", "nexus")

    def included(self, product: str, file: str) -> list[tuple[int, str, str | None]]:
        """(position, task file, mode) of each use of the shared tasks, for this product's service."""
        out = []
        for i, task in enumerate(load(ROLES / f"ferrum_{product}" / "tasks" / file)):
            shared = task.get("ansible.builtin.include_role", {}).get("tasks_from")
            if shared in ("outdated_service.yml", "record_service_state.yml"):
                self.assertEqual(task["vars"]["ferrum_host_service"], f"{{{{ ferrum_{product}_service }}}}")
                self.assertNotIn("when", task)
                out.append((i, shared, task["vars"].get("ferrum_host_state_mode")))
        return out

    def test_every_file_a_restart_loads_is_compared(self) -> None:
        for product in self.PRODUCTS:
            with self.subTest(product):
                role = ROLES / f"ferrum_{product}"
                restart = f"Restart ferrum-{product}"
                written = {
                    task[module]["dest"]
                    for path in (role / "tasks").glob("*.yml")
                    for task in load(path)
                    if task.get("notify") == restart
                    for module in ("ansible.builtin.copy", "ansible.builtin.template")
                    if module in task
                }
                service = load(role / "vars" / "main.yml")[f"ferrum_{product}_service"]
                self.assertEqual(service["unit"], f"ferrum-{product}.service")
                # The resources document, by method: test_ferrum_edge_resources_apply.py.
                compared = {path for path in service["start_files"] if "ferrum_edge_resources_path" not in path}
                self.assertIn(f"ferrum_{product}_image", service["image"])
                if product == "edge":
                    self.assertIn("ferrum_edge_binary_path", service["binary"])
                    self.assertIn("== 'container'", service["image"])
                    compared.add("{{ ferrum_edge_binary_path }}")
                else:
                    self.assertEqual(service["reload_files"], [])
                self.assertEqual(written, compared)

    def test_deploy_restarts_before_the_handlers_run_and_verify_refuses(self) -> None:
        for product in self.PRODUCTS:
            with self.subTest(product):
                role = ROLES / f"ferrum_{product}" / "tasks"
                main = load(role / "main.yml")
                [flush] = [i for i, t in enumerate(main) if t.get("ansible.builtin.meta") == "flush_handlers"]
                [seed, check, commit] = self.included(product, "main.yml")
                self.assertEqual(check[1:], ("outdated_service.yml", None))
                expected = {"ferrum_host_outdated_reasons | length > 0": f"Restart ferrum-{product}"}
                if product == "edge":
                    expected["ferrum_host_outdated_reload_reasons | length > 0"] = "Reload ferrum-edge"
                acts = {t["when"]: (i, t["notify"]) for i, t in enumerate(main) if "outdated" in str(t.get("when"))}
                self.assertEqual({when: notify for when, (_, notify) in acts.items()}, expected)
                for i, _ in acts.values():
                    self.assertTrue(check[0] < i < flush)
                self.assertEqual([use[1] for use in self.included(product, "verify.yml")], ["outdated_service.yml"])
                [refusal] = [
                    t["ansible.builtin.assert"] for t in load(role / "verify.yml")
                    if "ferrum_host_outdated_reasons" in str(t.get("ansible.builtin.assert", {}).get("that"))
                ]
                self.assertEqual(
                    refusal["that"], "(ferrum_host_outdated_reasons + ferrum_host_outdated_reload_reasons) | length == 0"
                )
                self.assertIn("'restarts' if ferrum_host_outdated_reasons | length > 0 else 'reloads'", refusal["fail_msg"])

    def test_the_record_is_written_before_the_first_change_and_after_the_health_gate(self) -> None:
        for product in self.PRODUCTS:
            with self.subTest(product):
                main = load(ROLES / f"ferrum_{product}" / "tasks" / "main.yml")
                [seed, _, commit] = self.included(product, "main.yml")
                self.assertEqual(seed[1:], ("record_service_state.yml", "seed"))
                self.assertEqual(commit[1:], ("record_service_state.yml", "commit"))
                writes = [
                    i for i, t in enumerate(main)
                    if "ansible.builtin.template" in t or "ansible.builtin.copy" in t
                    or t.get("ansible.builtin.include_tasks") in ("binary.yml", "container.yml")
                ]
                self.assertLess(seed[0], min(writes))
                refusals = [i for i, t in enumerate(main) if "ansible.builtin.assert" in t or "ansible.builtin.fail" in t]
                self.assertGreater(seed[0], max(refusals))
                self.assertEqual(commit[0], len(main) - 1)
                self.assertIn("ansible.builtin.uri", main[commit[0] - 1])

    def test_check_mode_only_compares(self) -> None:
        [task] = load(STATE)
        self.assertEqual(task["when"], "ferrum_host_state_mode == 'check' or not ansible_check_mode")
        self.assertIs(task["check_mode"], False)
        self.assertIs(task["changed_when"], False)
        [check, _] = load(STATE.with_name("outdated_service.yml"))
        self.assertEqual(check["vars"], {"ferrum_host_state_mode": "check"})

    def test_every_list_of_a_products_files_has_the_record(self) -> None:
        for product in self.PRODUCTS:
            with self.subTest(product):
                role = ROLES / f"ferrum_{product}"
                variable = f"{{{{ ferrum_{product}_service_record }}}}"
                name = f"/.bastion-service-{product}.json"
                values = load(role / "vars" / "main.yml")
                self.assertEqual(values[f"ferrum_{product}_service_record"], f"{{{{ ferrum_{product}_config_dir }}}}{name}")
                self.assertEqual(values[f"ferrum_{product}_service"]["record"], variable)
                [removed] = [t["loop"] for t in load(role / "tasks" / "remove.yml") if t.get("name") == f"Remove ferrum-{product} files"]
                self.assertIn(variable, removed)
                self.assertIn(f"{variable}.tmp", removed)
                [known] = [
                    t["vars"]["ferrum_host_check_files"] for t in load(role / "tasks" / "main.yml")
                    if "ferrum_host_check_files" in t.get("vars", {})
                ]
                self.assertIn(variable, known)
                # Every list that names the secret settings file by its path names the record too.
                host = ROLES / "ferrum_host" / "tasks"
                for file in ("main.yml", "verify_remove.yml"):
                    loops = [str(t["loop"]) for t in load(host / file) if f"/ferrum-{product}.env'" in str(t.get("loop"))]
                    self.assertEqual(len(loops), 0 if (product, file) == ("foundry", "verify_remove.yml") else 1, file)
                    for loop in loops:
                        self.assertIn(f"'{name}'", loop)


if __name__ == "__main__":
    unittest.main()
