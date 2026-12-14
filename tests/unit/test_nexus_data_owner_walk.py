"""Runs the ferrum_nexus data-directory ownership helper (tasks/data_owner_walk.yml) on real trees.

The helper is the inline Python of that task, extracted and run as the role runs it (python -I -c).
Without root the move gives the caller's own files to the caller (same UID, so chown is permitted):
that exercises the walk, the refusals, the ACL and mode changes and the move record. As root (for
example in a throwaway container) the tests move files between two unused UIDs and also check that
root's files stay root's. Linux only: the helper relies on /proc and *at() system calls.
"""

from __future__ import annotations

import ast
import errno
import json
import os
import shutil
import stat
import struct
import subprocess
import sys
import tempfile
import threading
import unittest
from pathlib import Path

import yaml

REPO = Path(__file__).resolve().parents[2]
TASKS = REPO / "ansible" / "roles" / "ferrum_nexus" / "tasks" / "data_owner_walk.yml"
ROOT = hasattr(os, "geteuid") and os.geteuid() == 0
RECORD = yaml.safe_load((REPO / "ansible" / "roles" / "ferrum_nexus" / "vars" / "main.yml").read_text(encoding="utf-8"))[
    "ferrum_nexus_data_owner_record"
]
ACCESS_ACL = "system.posix_acl_access"
DEFAULT_ACL = "system.posix_acl_default"


def helper_script() -> str:
    task = yaml.safe_load(TASKS.read_text(encoding="utf-8"))[0]
    argv = task["ansible.builtin.command"]["argv"]
    assert argv[1:3] == ["-I", "-c"], argv[:3]
    return argv[3]


def acl_xattr(uid: int) -> bytes:
    """A POSIX ACL granting `uid` rwx (the kernel's xattr encoding, version 2); owner keeps rwx."""
    entries = [(0x01, 7, 0xFFFFFFFF), (0x02, 7, uid), (0x04, 5, 0xFFFFFFFF), (0x10, 7, 0xFFFFFFFF), (0x20, 5, 0xFFFFFFFF)]
    return struct.pack("<I", 2) + b"".join(struct.pack("<HHI", *e) for e in entries)


class DataOwnerWalkSource(unittest.TestCase):
    """Deterministic guard for what the race test can only sample: nothing is changed by path."""

    def test_changes_go_through_descriptors_or_dir_fd_without_following(self) -> None:
        tree = ast.parse(helper_script())
        calls = [n for n in ast.walk(tree) if isinstance(n, ast.Call)]

        def os_call(n: ast.Call, name: str) -> bool:
            f = n.func
            return isinstance(f, ast.Attribute) and f.attr == name and isinstance(f.value, ast.Name) and f.value.id == "os"

        def kw(n: ast.Call, name: str):
            return next((k.value for k in n.keywords if k.arg == name), None)

        seen = 0
        for n in calls:
            if any(os_call(n, m) for m in ("chown", "chmod", "removexattr", "getxattr")):
                seen += 1
                first = n.args[0]
                self.assertIsInstance(first, ast.Name, ast.unparse(n))
                if first.id == "name":  # a link's own owner, by name in its (closed) directory
                    self.assertIsNotNone(kw(n, "dir_fd"), ast.unparse(n))
                    self.assertIs(getattr(kw(n, "follow_symlinks"), "value", None), False, ast.unparse(n))
                else:
                    self.assertIn(first.id, ("target", "fd", "top"), ast.unparse(n))
            if os_call(n, "open") and isinstance(n.args[0], ast.Name) and n.args[0].id == "name":
                self.assertIsNotNone(kw(n, "dir_fd"), ast.unparse(n))
                self.assertIn("O_NOFOLLOW", ast.unparse(n.args[1]) + ast.unparse(n))
            if os_call(n, "lstat"):
                self.assertIsNotNone(kw(n, "dir_fd"), ast.unparse(n))
            if isinstance(n.func, ast.Name) and n.func.id in ("fix", "drop_acls", "close_mode"):
                target = n.args[0]
                ok = (isinstance(target, ast.Name) and target.id in ("fd", "target", "top")) or (
                    isinstance(target, ast.BinOp) and getattr(target.left, "value", None) == "/proc/self/fd/%d")
                self.assertTrue(ok, ast.unparse(n))
        self.assertGreaterEqual(seen, 5)


@unittest.skipUnless(sys.platform.startswith("linux"), "the helper is Linux-only (/proc, *at calls)")
class DataOwnerWalk(unittest.TestCase):
    script: str

    @classmethod
    def setUpClass(cls) -> None:
        cls.script = helper_script()

    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp(prefix="nexus-owner-"))
        os.chmod(self.tmp, 0o755)
        self.addCleanup(shutil.rmtree, self.tmp, True)
        if ROOT:
            self.old_uid, self.old_gid = 61001, 61001
            self.new_uid, self.new_gid = 61002, 61002
        else:
            self.old_uid, self.old_gid = os.getuid(), os.getgid()
            self.new_uid, self.new_gid = self.old_uid, self.old_gid
        self.data = self.tmp / "data"
        self.record = self.data / RECORD
        self.outside = self.tmp / "outside"
        self.outside.mkdir()
        (self.outside / "victim").write_text("x")
        (self.outside / "sub").mkdir()
        (self.outside / "sub" / "deep").write_text("y")
        for p in (self.outside / "victim", self.outside / "sub" / "deep"):
            os.chmod(p, 0o666)
        os.chmod(self.outside / "sub", 0o777)

    # ---- helpers -------------------------------------------------------------------------------

    def make_tree(self) -> None:
        d = self.data
        (d / "uploads" / "nested").mkdir(parents=True)
        (d / "nexus.sqlite").write_text("db")
        (d / "nexus.sqlite-wal").write_text("wal")
        (d / "uploads" / "a.png").write_text("a")
        (d / "uploads" / "nested" / "b.png").write_text("b")
        os.chmod(d, 0o750)
        os.chmod(d / "uploads", 0o777)
        os.chmod(d / "uploads" / "nested", 0o775)
        for f in ("nexus.sqlite", "nexus.sqlite-wal", "uploads/a.png", "uploads/nested/b.png"):
            os.chmod(d / f, 0o666)
        self.own_tree(d)

    def own_tree(self, top: Path) -> None:
        if not ROOT:
            return
        for dirpath, dirnames, filenames in os.walk(top):
            for name in [*dirnames, *filenames]:
                os.lchown(os.path.join(dirpath, name), self.old_uid, self.old_gid)
        os.lchown(top, self.old_uid, self.old_gid)

    def argv(self, mode: str, data: Path | None = None, arg_uid: int | None = None) -> list[str]:
        return [sys.executable, "-I", "-c", self.script, mode, str(data or self.data), RECORD,
                str(self.old_uid if arg_uid is None else arg_uid), str(self.new_uid), str(self.new_gid)]

    def run_helper(self, mode: str, data: Path | None = None, arg_uid: int | None = None):
        return subprocess.run(self.argv(mode, data, arg_uid), capture_output=True, text=True, timeout=300, cwd="/")

    def ok(self, result) -> dict:
        self.assertEqual(result.returncode, 0, result.stderr)
        return json.loads(result.stdout)

    def refused(self, result, *needles: str) -> str:
        self.assertNotEqual(result.returncode, 0, result.stdout)
        for needle in needles:
            self.assertIn(needle, result.stderr)
        return result.stderr

    def modes(self, top: Path) -> dict[str, tuple[int, int]]:
        out = {}
        for dirpath, dirnames, filenames in os.walk(top):
            for name in [".", *dirnames, *filenames]:
                p = os.path.join(dirpath, name)
                st = os.lstat(p)
                out[os.path.normpath(p)] = (stat.S_IMODE(st.st_mode), st.st_uid)
        return out

    def assert_outside_untouched(self) -> None:
        self.assertEqual(stat.S_IMODE(os.stat(self.outside / "victim").st_mode), 0o666)
        self.assertEqual(stat.S_IMODE(os.stat(self.outside / "sub").st_mode), 0o777)
        self.assertEqual(stat.S_IMODE(os.stat(self.outside / "sub" / "deep").st_mode), 0o666)
        for p in (self.outside / "victim", self.outside / "sub", self.outside / "sub" / "deep"):
            self.assertEqual(os.lstat(p).st_uid, os.getuid())

    def assert_moved(self) -> None:
        for dirpath, dirnames, filenames in os.walk(self.data):
            for name in [*dirnames, *filenames]:
                p = os.path.join(dirpath, name)
                st = os.lstat(p)
                if ROOT and name.startswith(".bastion"):
                    self.assertEqual(st.st_uid, 0, p)
                    continue
                self.assertEqual((st.st_uid, st.st_gid), (self.new_uid, self.new_gid), p)
                if not stat.S_ISLNK(st.st_mode):
                    self.assertEqual(st.st_mode & 0o022, 0, p)
        top = os.lstat(self.data)
        self.assertEqual((top.st_uid, top.st_gid, stat.S_IMODE(top.st_mode)), (self.new_uid, self.new_gid, 0o750))
        self.assertFalse(self.record.exists())

    # ---- tests -----------------------------------------------------------------------------------

    def test_scan_reports_what_would_change_and_changes_nothing(self) -> None:
        self.make_tree()
        before = self.modes(self.data)
        report = self.ok(self.run_helper("scan"))
        self.assertEqual(report["mode"], "scan")
        self.assertFalse(report["changed"])
        self.assertEqual(report["count"], 7)  # the directory, 2 subdirectories, 4 files
        self.assertIn(str(self.data / "uploads" / "nested" / "b.png"), report["entries"])
        self.assertEqual(self.modes(self.data), before)
        self.assertFalse(self.record.exists())

    def test_move_changes_owners_clears_group_and_other_write_and_removes_the_record(self) -> None:
        self.make_tree()
        if ROOT:
            (self.data / ".bastion-id").write_text("id\n")
            os.chmod(self.data / ".bastion-id", 0o644)
        report = self.ok(self.run_helper("move"))
        self.assertTrue(report["changed"])
        self.assert_moved()
        self.assertIn(str(self.data / "uploads"), report["write_cleared"])
        if ROOT:
            self.assertEqual(os.lstat(self.data / ".bastion-id").st_uid, 0)
        # Running it again changes nothing that matters (the role does not: the directory is moved).
        self.ok(self.run_helper("move", arg_uid=self.new_uid))
        self.assert_moved()

    def test_acls_are_removed_from_the_directory_and_moved_entries(self) -> None:
        self.make_tree()
        targets = [self.data, self.data / "uploads", self.data / "nexus.sqlite"]
        try:
            for t in targets:
                os.setxattr(t, ACCESS_ACL, acl_xattr(4242))
            os.setxattr(self.data, DEFAULT_ACL, acl_xattr(4242))
        except OSError as e:
            if e.errno in (errno.ENOTSUP, errno.EOPNOTSUPP):
                # No ACL support here: the move must still succeed (it tolerates ENOTSUP).
                self.ok(self.run_helper("move"))
                self.assert_moved()
                self.skipTest("this filesystem has no POSIX ACL support")
            raise
        report = self.ok(self.run_helper("move"))
        for t in targets:
            self.assertNotIn(ACCESS_ACL, os.listxattr(t), t)
            self.assertIn(str(t), report["acl_removed"])
        self.assertNotIn(DEFAULT_ACL, os.listxattr(self.data))
        self.assert_moved()

    def test_links_are_never_followed_at_any_level(self) -> None:
        self.make_tree()
        os.symlink(self.outside / "victim", self.data / "file-link")
        os.symlink(self.outside / "sub", self.data / "dir-link")
        os.symlink(self.outside, self.data / "uploads" / "nested" / "up-link")
        os.symlink("../../outside/sub/deep", self.data / "uploads" / "rel-link")
        self.own_tree(self.data)
        report = self.ok(self.run_helper("move"))
        self.assert_outside_untouched()
        for entry in report["entries"]:
            self.assertFalse(entry.startswith(str(self.outside)), entry)
        self.assertNotIn(str(self.data / "dir-link" / "deep"), report["entries"])
        self.assert_moved()

    def test_a_configured_path_through_a_link_walks_its_real_directory(self) -> None:
        # ferrum_nexus_data_dir may name a link root made (to a data disk, say): the walk starts at the
        # real directory, opened without following a link, and must be owned by the previous owner.
        self.make_tree()
        link = self.tmp / "data-link"
        os.symlink(self.data, link)
        report = self.ok(self.run_helper("move", data=link))
        self.assertTrue(all(e.startswith(str(self.data)) for e in report["entries"]), report["entries"])
        self.assert_moved()
        if ROOT:
            # A link to a directory the previous owner does not own is refused before anything changes.
            other = self.tmp / "other-link"
            os.symlink(self.outside, other)
            self.refused(self.run_helper("move", data=other), "owner changed")
            self.assert_outside_untouched()

    def test_a_directory_swapped_for_a_link_during_the_move_is_not_followed(self) -> None:
        # The racer keeps replacing a directory of the tree with a link to a directory outside it
        # while the helper runs; whatever the helper sees, it must never touch the outside files.
        self.make_tree()
        swap = self.data / "swap"
        for i in range(1000):
            (self.data / f"pad{i:03d}").write_text("p")
        stop = threading.Event()

        def racer() -> None:
            parked = self.tmp / "parked"
            while not stop.is_set():
                try:
                    if swap.is_symlink():
                        swap.unlink()
                        os.rename(parked, swap)
                    else:
                        os.rename(swap, parked)
                        os.symlink(self.outside, swap)
                except OSError:
                    pass

        outcomes = set()
        for _ in range(25):
            if swap.is_symlink():
                swap.unlink()
            if not swap.exists():
                if (self.tmp / "parked").exists():
                    os.rename(self.tmp / "parked", swap)
                else:
                    # The same names as outside, so a walk that resolved a path again would reach them.
                    (swap / "sub").mkdir(parents=True)
                    (swap / "victim").write_text("i")
                    (swap / "sub" / "deep").write_text("i")
            for p in [swap, swap / "sub", swap / "victim", swap / "sub" / "deep"]:
                os.chmod(p, 0o777 if p.is_dir() else 0o666)
            self.own_tree(self.data)
            if self.record.exists():
                self.record.unlink()
            t = threading.Thread(target=racer)
            t.start()
            try:
                result = self.run_helper("move", arg_uid=self.old_uid)
            finally:
                stop.set()
                t.join()
                stop.clear()
            outcomes.add(result.returncode)
            if result.returncode:
                self.assertIn("Refusing to give", result.stderr)
            self.assert_outside_untouched()
        self.assertTrue(outcomes)

    def test_hard_linked_files_are_refused_before_any_change(self) -> None:
        self.make_tree()
        os.link(self.data / "nexus.sqlite", self.tmp / "second-name")
        before = self.modes(self.data)
        for mode in ("scan", "move"):
            with self.subTest(mode=mode):
                err = self.refused(self.run_helper(mode), "hard links", json.dumps(str(self.data / "nexus.sqlite")))
                self.assertIn('find "$(findmnt -n -o TARGET -T FILE)" -xdev -samefile FILE', err)
                self.assertEqual(self.modes(self.data), before)
                self.assertFalse(self.record.exists())
        (self.tmp / "second-name").unlink()
        self.ok(self.run_helper("move"))
        self.assert_moved()

    def test_hostile_names_are_moved_and_quoted(self) -> None:
        self.make_tree()
        names = ["new\nline", "-rf", " space ", "semi;colon", "dollar$(x)"]
        for n in names:
            (self.data / n).write_text("h")
            os.chmod(self.data / n, 0o666)
        raw = os.fsencode(str(self.data)) + b"/bad\xff\xfename"
        with open(raw, "wb") as fh:
            fh.write(b"h")
        os.chmod(raw, 0o666)
        os.mkfifo(self.data / "pipe", 0o666)
        self.own_tree(self.data)
        self.ok(self.run_helper("move"))  # a FIFO is moved without being opened (no hang)
        self.assert_moved()
        # A refusal names such a file escaped, on one line.
        os.link(self.data / "new\nline", self.tmp / "other")
        if ROOT:
            os.lchown(self.data / "new\nline", self.old_uid, self.old_gid)
            os.lchown(self.data, self.old_uid, self.old_gid)
        err = self.refused(self.run_helper("scan"), "hard links")
        self.assertIn('new\\nline', err)
        self.assertEqual(err.strip().count("\n"), 0)

    def test_a_process_holding_a_file_refuses_the_move_before_any_change(self) -> None:
        self.make_tree()
        before = self.modes(self.data)
        fd = os.open(self.data / "uploads" / "a.png", os.O_RDONLY)
        kwargs = {"user": self.old_uid} if ROOT else {}
        holder = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(120)"], pass_fds=[fd], **kwargs)
        os.close(fd)
        try:
            # The scan runs while Nexus still runs (its own process holds the files), so it does not look.
            self.ok(self.run_helper("scan"))
            err = self.refused(self.run_helper("move"), f"PID {holder.pid}", "nothing else was changed")
            self.assertIn("reboot", err)
            self.assertNotIn("not readable", err)  # found by its descriptor, not refused for want of access
            self.assertEqual(self.modes(self.data), before)
            self.assertFalse(self.record.exists())
        finally:
            holder.kill()
            holder.wait()
        self.ok(self.run_helper("move"))
        self.assert_moved()

    def write_record(self, uid: int, new_uid: int | None = None) -> None:
        new_uid = self.new_uid if new_uid is None else new_uid
        self.record.write_text(json.dumps({"uid": uid, "gid": uid, "new_uid": new_uid, "new_gid": new_uid}) + "\n")
        os.chmod(self.record, 0o600)

    def close_as_interrupted(self) -> None:
        os.chmod(self.data, 0o700)
        if ROOT:
            os.chown(self.data, 0, 0)

    def test_an_unfinished_move_is_finished_from_its_record(self) -> None:
        # Interrupted after the directory was closed (root's, 0700) and one directory below it had
        # changed owner but not yet mode: the next run finishes it instead of refusing that directory.
        self.make_tree()
        self.write_record(self.old_uid)
        os.chmod(self.data, 0o700)
        if ROOT:
            os.chown(self.data, 0, 0)
            os.chown(self.data / "uploads", self.new_uid, self.new_gid)  # still 0777
        report = self.ok(self.run_helper("scan", arg_uid=os.stat(self.data).st_uid))
        self.assertGreater(report["count"], 0)
        report = self.ok(self.run_helper("move", arg_uid=os.stat(self.data).st_uid))
        self.assertTrue(report["changed"])
        self.assert_moved()

    def test_a_refusal_while_resuming_does_not_suggest_the_old_unit(self) -> None:
        # The directory is root's by then; the old unit cannot use it, so the message must not offer it.
        self.make_tree()
        self.write_record(self.old_uid)
        os.chmod(self.data, 0o700)
        if ROOT:
            os.chown(self.data, 0, 0)
        os.link(self.data / "nexus.sqlite", self.tmp / "second-name")
        for mode in ("scan", "move"):
            with self.subTest(mode=mode):
                err = self.refused(self.run_helper(mode, arg_uid=os.stat(self.data).st_uid), "hard links",
                                   "the move is unfinished")
                self.assertNotIn("start Nexus as it was", err)
                self.assertNotIn("Nexus was not stopped", err)

    def test_an_unfinished_move_is_not_finished_with_other_ids(self) -> None:
        # Entries already given to the recorded account must not end up split between two accounts.
        self.make_tree()
        self.write_record(self.old_uid, new_uid=self.new_uid + 7)
        self.close_as_interrupted()
        before = self.modes(self.data)
        for mode in ("scan", "move"):
            with self.subTest(mode=mode):
                self.refused(self.run_helper(mode, arg_uid=os.stat(self.data).st_uid),
                             "gives UID %d's entries to %d:%d, not %d:%d"
                             % (self.old_uid, self.new_uid + 7, self.new_uid + 7, self.new_uid, self.new_gid),
                             "the move is unfinished")
                self.assertEqual(self.modes(self.data), before)
        self.write_record(self.old_uid)
        self.ok(self.run_helper("move", arg_uid=os.stat(self.data).st_uid))
        self.assert_moved()

    def test_a_move_interrupted_after_the_directory_changed_owner_is_finished(self) -> None:
        # The directory already has the Nexus account and only the record is left.
        self.make_tree()
        self.ok(self.run_helper("move"))
        self.write_record(self.old_uid)
        report = self.ok(self.run_helper("move", arg_uid=self.new_uid))
        if ROOT:
            self.assertEqual(report["count"], 1)  # the directory itself
        self.assert_moved()

    @unittest.skipUnless(ROOT, "telling the role's record from another account's needs two owners")
    def test_a_record_the_role_did_not_write_is_not_trusted(self) -> None:
        self.make_tree()
        # Left by the previous owner in a directory it still owns: ignored and replaced.
        self.write_record(4242)
        os.lchown(self.record, self.old_uid, self.old_gid)
        self.ok(self.run_helper("move"))
        self.assert_moved()
        self.assertEqual(os.lstat(self.outside / "victim").st_uid, 0)
        # In a directory the move closed, a record that is not root's refuses.
        self.make_tree_again_closed()
        self.write_record(self.old_uid)
        os.lchown(self.record, self.new_uid, self.new_gid)
        self.refused(self.run_helper("move", arg_uid=0), "not a move record this role wrote")

    def make_tree_again_closed(self) -> None:
        os.chown(self.data, 0, 0)
        os.chmod(self.data, 0o700)

    def test_a_link_named_like_the_record_is_replaced_without_being_followed(self) -> None:
        self.make_tree()
        os.symlink(self.outside / "victim", self.record)
        self.own_tree(self.data)
        self.ok(self.run_helper("move"))
        self.assert_moved()
        self.assert_outside_untouched()
        self.assertEqual((self.outside / "victim").read_text(), "x")

    def test_a_directory_named_like_the_record_is_refused_before_any_change(self) -> None:
        self.make_tree()
        self.record.mkdir()
        self.own_tree(self.data)
        before = self.modes(self.data)
        self.refused(self.run_helper("move"), "is a directory")
        self.assertEqual(self.modes(self.data), before)

    def test_another_filesystem_below_the_directory_is_not_crossed(self) -> None:
        self.make_tree()
        (self.data / "mnt").mkdir()
        (self.data / "bind").mkdir()
        self.own_tree(self.data)
        script = (
            'mount -t tmpfs none "$1/mnt" && echo x > "$1/mnt/f" && chmod 666 "$1/mnt/f" && '
            'mount --bind "$2" "$1/bind" && shift 2 && exec "$@"'
        )
        prefix = ["unshare", "--mount", "--propagation", "private"] if ROOT else ["unshare", "--user", "--map-root-user", "--mount"]
        probe = subprocess.run([*prefix, "sh", "-c", script, "sh", str(self.data), str(self.outside), "true"],
                               capture_output=True, text=True)
        if probe.returncode != 0:
            self.skipTest("cannot mount here: " + probe.stderr.strip())
        before = self.modes(self.data)
        for mode in ("scan", "move"):
            with self.subTest(mode=mode):
                result = subprocess.run([*prefix, "sh", "-c", script, "sh", str(self.data), str(self.outside),
                                         *self.argv(mode)], capture_output=True, text=True, timeout=120)
                self.refused(result, "mounted below it", json.dumps(str(self.data / "mnt")))
                self.assertEqual(self.modes(self.data), before)
                self.assertFalse(self.record.exists())
        # Found while resuming: the message must say the move is unfinished, not that nothing changed.
        self.write_record(self.old_uid)
        self.close_as_interrupted()
        for mode in ("scan", "move"):
            with self.subTest(mode=mode, resuming=True):
                result = subprocess.run([*prefix, "sh", "-c", script, "sh", str(self.data), str(self.outside),
                                         *self.argv(mode, arg_uid=os.stat(self.data).st_uid)],
                                        capture_output=True, text=True, timeout=120)
                err = self.refused(result, "mounted below it", "the move is unfinished")
                self.assertNotIn("Nothing was changed", err)
        self.assert_outside_untouched()


if __name__ == "__main__":
    unittest.main()
