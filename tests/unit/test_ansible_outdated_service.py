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
import fcntl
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
import threading
import time
import types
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
        self.lock = self.dir / "lock"
        self.start_files = [self.unit, self.env, self.secrets]
        self.reload_files = [self.resources]
        self.files = [*self.start_files, self.resources]
        for path in self.files:
            self.write(path, "first")
        self.process = None
        self.prepared_run = ""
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
            "image": image, "start_files": [*map(str, self.start_files), ""], "reload_files": [*map(str, self.reload_files), ""],
            "document": str(self.resources),
        }
        show = "".join(f"{name}={value}\n" for name, value in self.show.items())
        run = self.prepared_run if mode == "commit" else ""
        out = io.StringIO()
        real_open, locks = os.open, []

        def open_here(path, *args, **kwargs):
            if os.fspath(path) != f"/run/bastion-{service['unit']}.lock":
                return real_open(path, *args, **kwargs)
            locks.append(real_open(self.lock, *args, **kwargs))  # /run is root's
            return locks[-1]

        with (
            contextlib.ExitStack() as at_exit,
            mock.patch.object(os, "open", open_here),
            mock.patch.object(subprocess, "run", return_value=mock.Mock(stdout=show)),
            mock.patch.object(sys, "argv", ["-c", mode, json.dumps(service), run]),
            contextlib.redirect_stdout(out),
        ):
            at_exit.callback(lambda: [os.close(fd) for fd in locks])  # as at the end of the process
            try:
                exec(script(), {"__name__": "__main__"})
            except SystemExit as end:
                if end.code:
                    raise
        if mode == "prepare":
            self.prepared_run = out.getvalue().strip()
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

    def test_an_unloaded_unit_between_two_automatic_starts(self) -> None:
        # There is no process, and systemd starts the next one with the unit that it has loaded.
        self.show |= {"MainPID": 0, "InvocationID": "", "NeedDaemonReload": "yes"}
        self.assertEqual(self.reasons(), ["systemd has not loaded its current unit and drop-ins"])
        self.stop()
        self.show["MainPID"] = self.process.pid  # it ends while the script runs
        self.assertEqual(self.reasons(), ["systemd has not loaded its current unit and drop-ins"])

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
        self.run_script("prepare")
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
                self.write(path, "second")
                self.run_script("prepare")
                before = self.record.read_text(encoding="utf-8")
                with self.assertRaisesRegex(SystemExit, f"^ferrum-edge.service still runs with an earlier {path}. Deploy again.$"):
                    self.run_script("commit")
                self.assertEqual(self.record.read_text(encoding="utf-8"), before)
                self.write(path, "first")
                self.run_script("prepare")
                self.restart()
                self.run_script("commit")

    def test_commit_refuses_a_file_that_changed_while_the_service_restarted_or_reloaded(self) -> None:
        # Another run, or a person, replaced it after the service had read this run's.
        for path, apply in ((self.env, self.restart), (self.resources, self.reload)):
            with self.subTest(path.name):
                self.write(path, "second")
                self.run_script("prepare")
                apply()
                self.write(path, "third")
                with self.assertRaisesRegex(
                    SystemExit, f"^Changed while this run restarted or reloaded ferrum-edge.service: {path}. Deploy again.$"
                ):
                    self.run_script("commit")
                # It was changed back already: the service can have read the other version.
                self.write(path, "second", age=60)
                with self.assertRaisesRegex(SystemExit, "^Changed while this run "):
                    self.run_script("commit")
                # The next run, and verify.yml, still find it, also if somebody puts the first version back.
                for text in ("third", "first"):
                    self.write(path, text)
                    found = self.check()
                    self.assertIn(str(path), " ".join(found["restart"] + found["reload"]))
                self.run_script("prepare")
                apply()
                self.run_script("commit")
                self.assertCurrent()

    def test_no_step_reads_a_file_twice(self) -> None:
        # Another run can replace it between two reads, and the record must not mix both versions.
        real_open, read = open, []

        def count(path, *args, **kwargs):
            read.append(str(path))
            return real_open(path, *args, **kwargs)

        for record in (False, True):
            for mode in ("seed", "check", "prepare", "commit"):
                with self.subTest(mode, record=record):
                    if not record and mode != "commit":  # which needs the note of 'prepare'
                        self.record.unlink(missing_ok=True)
                    read.clear()
                    with mock.patch("builtins.open", count):
                        self.run_script(mode)
                    for path in self.files:
                        self.assertLessEqual(read.count(str(path)), 1, path)

    def test_a_file_that_changes_while_it_is_read_ends_the_run(self) -> None:
        # Its content and its time would be of two versions, or not of the installed one.
        def replace() -> None:
            other = self.resources.with_suffix(".new")
            self.write(other, "other")
            other.replace(self.resources)

        def overwrite_with_an_old_time() -> None:
            self.write(self.resources, "other", age=-60)

        def overwrite_with_the_same_size() -> None:
            self.resources.write_text(self.resources.read_text()[::-1])

        def append_and_keep_the_time() -> None:
            old = self.resources.stat().st_mtime_ns
            self.resources.write_text(self.resources.read_text() + "other")
            os.utime(self.resources, ns=(old, old))

        # These two are only visible in the time and the size if an earlier change, such as one of the
        # permissions, was within the same tick of the file system's clock.
        same_tick = (overwrite_with_the_same_size, append_and_keep_the_time)
        names = ("st_dev", "st_ino", "st_ctime_ns", "st_mtime_ns", "st_size")
        real_fstat = os.fstat
        for mode in ("seed", "check", "commit"):
            for change in (self.resources.unlink, replace, overwrite_with_an_old_time, *same_tick):
                with self.subTest(mode=mode, change=change.__name__):
                    self.write(self.resources, "second")
                    if mode == "commit":
                        self.run_script("prepare")
                        self.reload()
                    else:
                        self.record.unlink(missing_ok=True)
                    before = self.record.read_bytes() if self.record.exists() else None

                    inode = self.resources.stat().st_ino

                    def fstat_and_change(descriptor):
                        found = real_fstat(descriptor)
                        if found.st_ino == inode and self.resources.exists():
                            time.sleep(0.02)  # The clock of a file system can be this coarse.
                            change()
                            if change in same_tick:
                                found = types.SimpleNamespace(**{name: getattr(found, name) for name in names})
                                found.st_ctime_ns = self.resources.stat().st_ctime_ns
                        return found

                    with mock.patch("os.fstat", fstat_and_change):
                        with self.assertRaisesRegex(SystemExit, "was changed while it was read"):
                            self.run_script(mode)
                    after = self.record.read_bytes() if self.record.exists() else None
                    self.assertEqual(after, before)

    def test_commit_refuses_the_note_of_another_run(self) -> None:
        self.write(self.env, "second")
        self.run_script("prepare")
        this = self.prepared_run
        self.restart()
        self.write(self.env, "third")
        self.run_script("prepare")
        other = self.prepared_run
        self.restart()
        for run in (this, ""):
            self.prepared_run = run
            with self.assertRaisesRegex(
                SystemExit, "^Another run worked on ferrum-edge.service while this run restarted or reloaded it. Deploy again.$"
            ):
                self.run_script("commit")
        self.prepared_run = other
        self.run_script("commit")
        self.assertCurrent()

    def test_a_unit_that_only_a_replaced_note_knew_counts_until_a_run_is_complete(self) -> None:
        # A run installed another unit and did not end, and the next ones put the recorded unit back.
        # systemd may still have the other one loaded.
        running = dict(self.show)
        for show, reason in (
            (running, f"{self.unit} may have changed since it started"),
            (running | {"MainPID": 0, "InvocationID": ""}, f"systemd may still have an earlier {self.unit} loaded"),
        ):
            with self.subTest(reason):
                self.show = dict(show)
                for text in ("second", "first", "first"):
                    self.write(self.unit, text)
                    self.run_script("prepare")
                self.assertEqual(self.reasons(), [reason])
                self.show = dict(running)
                self.restart()
                self.run_script("commit")
                self.restart()
                self.assertCurrent()

    def test_another_unit_than_the_recorded_one_between_two_automatic_starts(self) -> None:
        # ansible-core before 2.17.5 keeps the old time on a file it replaces, and systemd compares times.
        self.show |= {"MainPID": 0, "InvocationID": ""}
        self.write(self.env, "second")  # the next start reads it
        self.assertCurrent()
        self.write(self.unit, "second")
        self.assertEqual(self.reasons(), [f"systemd may still have an earlier {self.unit} loaded"])

    def test_a_first_start_records_what_was_prepared(self) -> None:
        self.record.unlink()
        running = self.show
        self.show = {"MainPID": 0, "InvocationID": "", "NeedDaemonReload": "no"}
        self.run_script("seed")
        self.assertFalse(self.record.exists())
        self.run_script("prepare")
        self.assertEqual(self.recorded()["files"], {})
        self.assertCurrent()
        self.show = running
        self.run_script("commit")
        self.assertEqual(set(self.recorded()["files"]), set(map(str, self.files)))
        self.assertCurrent()

    def test_another_mode_does_not_forget_the_document(self) -> None:
        # A file mode run ends before the reload, and a run in database mode ends after its first step.
        self.write(self.resources, "second")
        self.reload_files = []
        self.run_script("seed")
        self.assertCurrent()
        self.reload_files = [self.resources]
        self.run_script("seed")
        self.assertEqual(self.reload_reasons(), [f"{self.resources} changed since its last start or reload"])
        # Once Edge runs in database mode, the document is no longer recorded.
        self.reload_files = []
        self.run_script("prepare")
        self.restart()
        self.run_script("commit")
        self.assertEqual(set(self.recorded()["files"]), set(map(str, self.start_files)))

    def test_a_document_of_another_mode_that_a_reload_by_hand_replaced(self) -> None:
        self.write(self.resources, "second")
        self.reload()
        self.reload_files = []
        self.run_script("seed")
        self.write(self.resources, "first")
        self.reload_files = [self.resources]
        self.assertEqual(self.reload_reasons(), [f"{self.resources} may have changed since its last start or reload"])

    def test_a_reload_that_a_run_with_another_install_method_finds(self) -> None:
        # A binary run ends between the reload and its commit. The next one installs the container, for which
        # the document is a start file, puts the recorded document back and ends before it changes the unit.
        self.write(self.resources, "second")
        self.run_script("prepare")
        self.reload()
        self.start_files, self.reload_files = [*self.start_files, self.resources], []
        self.run_script("seed")
        self.write(self.resources, "first")
        container = self.reasons()
        self.start_files, self.reload_files = self.start_files[:-1], [self.resources]
        self.assertEqual(self.reload_reasons(), [f"{self.resources} may have changed since its last start or reload"])
        self.assertEqual(container, [f"{self.resources} may have changed since it started"])
        # Another start file is not read on a reload: one by hand does not make it uncertain.
        self.run_script("prepare")
        self.reload()
        self.run_script("commit")
        self.write(self.env, "second")
        self.reload()
        self.assertEqual(self.reasons(), [f"{self.env} changed since it started"])

    def test_commit_refuses_a_service_that_does_not_run(self) -> None:
        self.stop()
        for pid in (self.process.pid, 0):
            self.show["MainPID"] = pid
            with self.assertRaisesRegex(SystemExit, "^ferrum-edge.service does not run.$"):
                self.run_script("commit")

    def test_commit_does_not_rewrite_an_unchanged_record(self) -> None:
        self.run_script("prepare")
        before = self.record.stat()
        for mode in ("commit", "seed"):
            self.run_script(mode)
        self.assertEqual((self.record.stat().st_ino, self.record.stat().st_mtime_ns), (before.st_ino, before.st_mtime_ns))


class RecordFile(RunningService):
    def test_only_root_can_read_it_and_it_gives_no_secret_away(self) -> None:
        old = os.umask(0)
        self.addCleanup(os.umask, old)
        printed = "".join(self.run_script(mode) for mode in ("seed", "prepare", "check", "commit"))
        self.write(self.secrets, "second")
        printed += self.run_script("check")
        found = self.record.lstat()
        self.assertEqual((stat.S_IMODE(found.st_mode), found.st_uid), (0o600, os.geteuid()))
        content = self.recorded()
        self.assertEqual(
            set(content),
            {"version", "unit", "invocationId", "mainPid", "stateChange", "hmacKey", "files", "prepared"},
        )
        self.assertEqual(set(content["prepared"]), {"run", "invocationId", "mainPid", "stateChange", "files", "times", "others"})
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
            for mode in ("seed", "prepare", "check", "commit"):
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

    def test_two_writers_take_turns_and_reading_does_not_wait(self) -> None:
        other = os.open(self.lock, os.O_RDWR | os.O_CREAT, 0o600)
        self.addCleanup(os.close, other)
        fcntl.flock(other, fcntl.LOCK_EX)
        found = []

        def read() -> None:
            try:
                found.append(json.loads(self.run_script("check")))
            except BaseException as error:  # a thread that fails does not fail the test
                found.append(error)

        reader = threading.Thread(target=read, daemon=True)
        reader.start()
        reader.join(30)
        self.assertEqual(found, [{"restart": [], "reload": []}])
        writer = threading.Thread(target=self.run_script, args=("seed",), daemon=True)
        writer.start()
        writer.join(0.5)
        self.assertTrue(writer.is_alive())
        self.assertEqual([p.name for p in self.dir.glob(f"{self.record.name}*")], [])
        fcntl.flock(other, fcntl.LOCK_UN)
        writer.join(60)
        self.assertEqual(stat.S_IMODE(self.lock.stat().st_mode), 0o600)
        self.assertCurrent()
        self.assertTrue(self.record.exists())

    def test_content_of_another_version_counts_as_no_record(self) -> None:
        self.run_script("seed")
        good = self.recorded()
        bad = {text: text for text in ("", "[]", "{}")}
        for change in ({"version": 2}, {"hmacKey": "00"}, {"files": []}, {"prepared": None},
                       *({"prepared": good["prepared"] | part} for part in ({"files": []}, {"times": []}, {"others": None},
                                                             {"others": [[]]}))):
            bad[f"{change}"] = json.dumps(good | change)
        for name, content in bad.items():
            with self.subTest(name):
                self.record.write_text(content, encoding="utf-8")
                self.assertCurrent()
                self.run_script("seed")
                self.assertEqual(self.recorded()["version"], 1)
                self.assertNotEqual(self.recorded()["hmacKey"], good["hmacKey"])
                self.assertCurrent()


class SimulatedRuns(RunningService):
    """The steps of a product role that change one file, without the notification of its task. Every file
    keeps an old time, so that only the record shows what the process has read."""

    STEPS = ("seed", "write", "prepare", "check", "apply", "commit")

    def setUp(self) -> None:
        super().setUp()
        self.enterContext(mock.patch.object(os, "fsync"))  # thousands of records

    def restart(self) -> None:
        if not self.process:
            super().restart()
        self.show["InvocationID"] = os.urandom(16).hex()
        self.state_changed()
        self.read = {path: self.content(path) for path in self.files}

    def step(self, run: dict, name: str) -> None:
        if name == "write":
            self.write(run["path"], run["text"])
        elif name == "check":
            found = self.check()
            run["action"] = "restart" if found["restart"] else "reload" if found["reload"] else None
        elif name == "apply":
            if run["action"]:
                getattr(self, run["action"])()
        elif name == "commit":
            self.prepared_run = run["prepared_run"]
            self.run_script(name)
        else:
            self.run_script(name)
            if name == "prepare":
                run["prepared_run"] = self.prepared_run

    def deploy(self, path: Path, text: str, last: str = "commit") -> str | None:
        """One run up to this step. What it did with the service."""
        run = {"path": path, "text": text, "action": None}
        for name in self.STEPS[:self.STEPS.index(last) + 1]:
            self.step(run, name)
        return run["action"] if last in ("apply", "commit") else None

    def assertNoticed(self, path: Path) -> None:
        if self.read[path] != self.content(path):
            found = self.check()
            self.assertIn(str(path), " ".join(found["restart"] + found["reload"]))


class Interruptions(SimulatedRuns):
    """A run can end after any step. What the process has not read must never go unnoticed, and the next
    run does what is needed, and at most one restart or reload that was not."""

    def begin(self, path: Path) -> None:
        self.record.unlink(missing_ok=True)
        self.write(path, "first")
        self.restart()
        self.assertIsNone(self.deploy(path, "first"))  # the first record restarts nothing
        self.committed, self.unsure = self.content(path), False

    def has_read(self, path: Path) -> None:
        """The process has read the file. Another version than the last complete run's is not recorded yet."""
        self.unsure = self.unsure or self.content(path) != self.committed

    def cut_off(self, path: Path, text: str, last: str) -> None:
        if self.deploy(path, text, last=last):
            self.has_read(path)
        if last == "commit":
            self.committed, self.unsure = self.content(path), False
        self.assertNoticed(path)

    def test_after_one_run_that_ended_early(self) -> None:
        for path in self.files:
            act = "reload" if path == self.resources else "restart"
            # systemd may have loaded the "second" unit. The task that puts "first" back restarts for it anyway.
            loaded = act if path == self.unit else None
            # After each step of a run that installs "second": what the next run does to install it again,
            # and what it does to go back to "first".
            for last, again, back in (
                ("seed", act, None),
                ("write", act, None),
                ("prepare", act, loaded),
                ("check", act, loaded),
                ("apply", act, act),  # again: not needed, but the run did not record that it restarted
                ("commit", None, act),
            ):
                for text, expected in (("second", again), ("first", back)):
                    with self.subTest(path.name, last=last, then=text):
                        self.begin(path)
                        self.cut_off(path, "second", last)
                        self.assertEqual([self.deploy(path, text), self.deploy(path, text)], [expected, None])
                        self.assertCurrent()

    def test_after_two_runs_that_ended_early(self) -> None:
        for path, first, crash, text, second in itertools.product(
            self.files, self.STEPS, (False, True), ("second", "first"), self.STEPS
        ):
            with self.subTest(path.name, first=first, started_by_itself=crash, then=text, second=second):
                self.begin(path)
                self.cut_off(path, "second", first)
                if crash:
                    self.restart()
                    self.has_read(path)
                    self.assertNoticed(path)
                self.cut_off(path, text, second)
                needed = self.read[path] != f"KEY={SECRET}-{text}\n"
                act = "reload" if path == self.resources else "restart"
                # Only a complete run shows that systemd does not have the unit loaded that the first one installed.
                loaded = path == self.unit and text == "first" and first in ("prepare", "check") and second != "commit"
                expected = act if needed or self.unsure or loaded else None
                self.assertEqual([self.deploy(path, text), self.deploy(path, text)], [expected, None])
                self.assertEqual(self.read[path], self.content(path))
                self.assertCurrent()


class TwoRunsAtOnce(SimulatedRuns):
    """Nothing keeps two runs off one host: the CLI's lock is on the operator's machine."""

    def setUp(self) -> None:
        super().setUp()
        self.loaded = ""  # the unit that systemd has loaded

    def snapshot(self):
        return (
            {p: (p.read_bytes(), p.stat().st_mtime_ns) for p in (*self.files, self.record) if p.exists()},
            dict(self.show), dict(self.read), self.loaded,
        )

    def restore(self, snapshot) -> None:
        for path, (content, at) in snapshot[0].items():
            path.write_bytes(content)
            os.utime(path, ns=(at, at))
        self.show, self.read, self.loaded = dict(snapshot[1]), dict(snapshot[2]), snapshot[3]

    def step(self, run: dict, name: str) -> None:
        if name not in ("load", "stop", "start"):
            super().step(run, name)
        elif name == "load":  # the manager, by the handler or by the task that enables the service
            if run["action"] or "start" not in run["left"]:
                self.loaded = self.content(self.unit)
            if "start" not in run["left"]:
                self.start()
        elif run["action"] and name == "stop":
            self.show |= {"MainPID": 0, "InvocationID": ""}
        elif run["action"]:
            self.start()

    def start(self) -> None:
        if not self.show["MainPID"]:
            self.show["MainPID"] = self.process.pid
            self.restart()
            self.read[self.unit] = self.loaded

    def assertUnitNoticed(self) -> None:
        # Without a process it is the next one that systemd starts with the unit it has loaded.
        runs = self.read[self.unit] if self.show["MainPID"] else self.loaded
        if runs != self.content(self.unit):
            self.assertNotEqual(self.check()["restart"], [])

    def explore(self, path: Path, runs: list[dict], done: list[str]) -> None:
        """Every order of the remaining steps, and an end after each of them."""
        self.states += 1
        with self.subTest(path.name, steps=" ".join(done)):
            self.assertUnitNoticed() if path == self.unit else self.assertNoticed(path)
        before = self.snapshot()
        for i, run in enumerate(runs):
            if not run["left"]:
                continue
            name, *left = run["left"]
            now = dict(run, left=left)
            try:
                self.step(now, name)
            except SystemExit:
                now["left"] = []  # the commit refused, and the run failed
            self.explore(path, [*runs[:i], now, *runs[i + 1:]], [*done, f"{run['name']}:{name}"])
            self.restore(before)

    def test_what_edge_has_not_read_is_noticed_in_every_order(self) -> None:
        for path in (self.env, self.resources):
            for text in ("first", "third"):
                self.record.unlink(missing_ok=True)
                self.write(path, "first")
                self.restart()
                self.deploy(path, "first")
                self.states = 0
                self.explore(path, [
                    {"name": "one", "path": path, "text": "second", "action": None, "left": self.STEPS},
                    {"name": "two", "path": path, "text": text, "action": None, "left": self.STEPS},
                ], [])
                self.assertGreater(self.states, 1000)

    def test_a_unit_that_systemd_has_loaded_is_noticed_in_every_order(self) -> None:
        # systemd can start the service with run one's unit after run two has installed its own. The units keep
        # their old times, so systemd does not report that one is not loaded (NeedDaemonReload). Run two either
        # ends before its restart, or is a whole one while run one waits for the service to stop.
        steps = ("seed", "write", "prepare", "check", "load", "stop", "start", "load", "commit")
        for text, (done, left) in itertools.product(("first", "third"), ((0, steps[:3]), (5, steps))):
            self.record.unlink(missing_ok=True)
            self.write(self.unit, "first")
            self.restart()
            self.loaded = self.content(self.unit)
            self.deploy(self.unit, "first")
            self.states = 0
            one = {"name": "one", "path": self.unit, "text": "second", "action": None, "left": steps[done:]}
            for name in steps[:done]:
                self.step(one, name)
            self.explore(self.unit, [
                one, {"name": "two", "path": self.unit, "text": text, "action": None, "left": left},
            ], [])
            self.assertGreater(self.states, 500)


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
                [_, prepare, check, _] = self.included(product, "main.yml")
                self.assertEqual(prepare[1:], ("record_service_state.yml", "prepare"))
                self.assertEqual(check[1:], ("outdated_service.yml", None))
                # Nothing else notifies or writes between the note and the handlers.
                self.assertEqual([i for i in range(prepare[0], flush) if "notify" not in main[i]], [prepare[0], check[0]])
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
                [seed, prepare, _, commit] = self.included(product, "main.yml")
                self.assertEqual(seed[1:], ("record_service_state.yml", "seed"))
                self.assertEqual(commit[1:], ("record_service_state.yml", "commit"))
                writes = [
                    i for i, t in enumerate(main)
                    if "ansible.builtin.template" in t or "ansible.builtin.copy" in t
                    or t.get("ansible.builtin.include_tasks") in ("binary.yml", "container.yml")
                ]
                self.assertLess(seed[0], min(writes))
                self.assertGreater(prepare[0], max(writes))
                refusals = [i for i, t in enumerate(main) if "ansible.builtin.assert" in t or "ansible.builtin.fail" in t]
                self.assertGreater(seed[0], max(refusals))
                self.assertEqual(commit[0], len(main) - 1)
                self.assertIn("ansible.builtin.uri", main[commit[0] - 1])

    def test_check_mode_only_compares(self) -> None:
        [task, keep] = load(STATE)
        # The identifier that 'prepare' prints reaches this run's 'commit'.
        self.assertEqual(keep["when"], "ferrum_host_state_mode == 'prepare' and not ansible_check_mode")
        self.assertEqual(keep["ansible.builtin.set_fact"], {"ferrum_host_prepared_run": "{{ ferrum_host_service_state.stdout }}"})
        self.assertEqual(task["ansible.builtin.command"]["argv"][-1], "{{ ferrum_host_prepared_run | default('') }}")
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
                self.assertIn(f"{variable}.tmp", known)
                # Every list that names the secret settings file by its path names the record too.
                host = ROLES / "ferrum_host" / "tasks"
                for file in ("main.yml", "verify_remove.yml"):
                    loops = [str(t["loop"]) for t in load(host / file) if f"/ferrum-{product}.env'" in str(t.get("loop"))]
                    self.assertEqual(len(loops), 0 if (product, file) == ("foundry", "verify_remove.yml") else 1, file)
                    for loop in loops:
                        self.assertIn(f"'{name}'", loop)
                        self.assertIn(f"'{name}.tmp'", loop)


if __name__ == "__main__":
    unittest.main()
