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

import json
import os
import re
import shlex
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


def _load_role_vars(loader, path: Path) -> dict:
    """A role's variable file as Ansible loads it (its templates trusted, ansible-core 2.19+)."""
    try:
        return loader.load_from_file(str(path), trusted_as_template=True)
    except TypeError:  # pragma: no cover - older ansible-core
        return loader.load_from_file(str(path))


@unittest.skipIf(Templar is None, "ansible-core is not installed")
class ResourcesDocumentBeforeHostChanges(unittest.TestCase):
    """Issue #94: the binary, the unit and ferrum-edge.env name the resources document. On a host
    another installer set up with another path (edge-cloud-init serves /etc/ferrum/config.yaml), a
    run that wrote them before installing the document, and then failed its validation, left a host
    that could not restart. The document is validated with the release this run installs (the
    staged binary or the pulled image) and installed before anything that names it changes."""

    def setUp(self) -> None:
        self.tasks = _load(ROLE / "tasks" / "main.yml")
        self.names = [t.get("name") for t in self.tasks]

    def index_of_include(self, file: str) -> int:
        found = [i for i, t in enumerate(self.tasks) if t.get("ansible.builtin.include_tasks") == file]
        self.assertEqual(len(found), 1, f"{file} is not included exactly once")
        return found[0]

    def test_document_is_installed_after_the_fetch_and_before_the_install(self) -> None:
        doc = self.names.index(RESOURCES_TASK)
        for fetch in ("binary_fetch.yml", "container_image.yml"):
            self.assertLess(self.index_of_include(fetch), doc, fetch)
        for later in ("binary.yml", "container.yml"):
            self.assertGreater(self.index_of_include(later), doc, later)
        for later in ("Write non-secret settings", "Write secret settings"):
            self.assertGreater(self.names.index(later), doc, later)

    def test_fetching_changes_nothing_edge_runs_from(self) -> None:
        # Only the download cache and the runtime's image store: no binary, unit or settings.
        for fetch in ("binary_fetch.yml", "container_image.yml"):
            for task in _load(ROLE / "tasks" / fetch):
                modules = set(task) - {"name", "register", "when", "notify", "changed_when", "failed_when", "check_mode"}
                self.assertTrue(
                    modules <= {"ansible.builtin.file", "ansible.builtin.get_url", "ansible.builtin.stat",
                                "ansible.builtin.assert", "ansible.builtin.command"},
                    f"{fetch}: {task.get('name')}: {modules}",
                )
                args = next(iter(task[m] for m in modules))
                if isinstance(args, dict):
                    for key in ("dest", "path"):
                        if key in args:
                            self.assertIn(args[key], ("{{ ferrum_edge_download_dir }}", "{{ ferrum_edge_staged_binary }}",
                                                      "{{ ferrum_edge_runtime_bin }}"), f"{fetch}: {task.get('name')}")
                    argv = args.get("argv") or []
                    if argv:
                        self.assertIn(argv[1], ("image", "pull"), f"{fetch}: {task.get('name')}")
        binary = {t.get("name") for t in _load(ROLE / "tasks" / "binary.yml")}
        self.assertIn("Install the verified binary", binary)
        container = {t.get("name") for t in _load(ROLE / "tasks" / "container.yml")}
        self.assertIn("Install the container systemd unit", container)

    def role_template(self, expr: str, **overrides):
        loader = DataLoader()
        variables = {}
        for part in ("defaults", "vars"):
            variables.update(_load_role_vars(loader, ROLE / part / "main.yml"))
        variables.update({"ansible_facts": {"architecture": "x86_64"}})
        variables.update(overrides)
        return Templar(loader=loader, variables=variables).template(trust_as_template(expr))

    def test_binary_method_validates_with_the_staged_verified_binary(self) -> None:
        cmd = self.role_template("{{ ferrum_edge_validate_cmd }}", ferrum_edge_install_method="binary")
        staged = self.role_template("{{ ferrum_edge_staged_binary }}")
        self.assertEqual(cmd, f"{staged} validate --mode file --spec %s")
        self.assertTrue(staged.startswith(self.role_template("{{ ferrum_edge_download_dir }}/")), staged)
        # The staged file must be executable (by root only) to run the validation.
        download = next(t for t in _load(ROLE / "tasks" / "binary_fetch.yml") if "ansible.builtin.get_url" in t)
        self.assertEqual(download["ansible.builtin.get_url"]["mode"], "0700")
        self.assertEqual(download["ansible.builtin.get_url"]["checksum"], "sha256:{{ ferrum_edge_expected_sha256 }}")
        mkdir = next(t for t in _load(ROLE / "tasks" / "binary_fetch.yml") if "ansible.builtin.file" in t)
        self.assertEqual((mkdir["ansible.builtin.file"]["owner"], mkdir["ansible.builtin.file"]["mode"]), ("root", "0700"))

    def test_the_staged_binary_path_is_quoted(self) -> None:
        # copy's validate splits the command like a shell: a download directory with a space must
        # still name one executable.
        cmd = self.role_template("{{ ferrum_edge_validate_cmd }}", ferrum_edge_install_method="binary",
                                 ferrum_edge_download_dir="/srv/Ferrum Cache")
        argv = shlex.split(cmd % "/tmp/candidate")
        self.assertEqual(argv[0], self.role_template("{{ ferrum_edge_staged_binary }}", ferrum_edge_download_dir="/srv/Ferrum Cache"))
        self.assertEqual(argv[1:], ["validate", "--mode", "file", "--spec", "/tmp/candidate"])

    def test_a_directory_is_refused_as_the_document(self) -> None:
        check = next(t for t in self.tasks if t.get("name") == "Validate Ferrum Edge inputs")
        rules = [r for r in check["ansible.builtin.assert"]["that"] if "ferrum_edge_config_src" in r]
        self.assertEqual(len(rules), 2, rules)
        tmp = Path(tempfile.mkdtemp(prefix="bastion-edge-src-"))
        self.addCleanup(shutil.rmtree, tmp, True)
        (tmp / "resources.yaml").write_text("version: '1'\n", encoding="utf-8")
        # A relative src goes through Ansible's search paths; the live-document validation covers it.
        for src, ok in (("", True), (str(tmp / "resources.yaml"), True), ("resources.yaml", True),
                        (str(tmp), False), (f"{tmp}/", False), ("files/", False)):
            with self.subTest(src=src):
                got = all(self.role_template("{{ (" + r + ") | bool }}", ferrum_edge_config_src=src) for r in rules)
                self.assertIs(got, ok)

    def test_the_candidate_is_validated_on_every_run_before_the_swap(self) -> None:
        # The copy validates replaced content only: an unchanged document after a release change,
        # one whose owner or mode it only corrects, or the same one already in place would pass
        # unvalidated. A private copy of the candidate is validated first, every run, so a failure
        # leaves the live file (and the reload it would need) for the next run.
        name = "Validate the resources document with the release this run installs"
        i = self.names.index(name)
        for fetch in ("binary_fetch.yml", "container_image.yml"):
            self.assertLess(self.index_of_include(fetch), i, fetch)
        self.assertLess(i, self.names.index(RESOURCES_TASK))
        block = self.tasks[i]
        self.assertEqual(block["when"], ["ferrum_edge_mode == 'file'", "not ansible_check_mode"])
        tmp, copy, check = block["block"]
        self.assertEqual(tmp["ansible.builtin.tempfile"]["state"], "file")
        # Edge picks its parser by the extension: the private copy keeps the document's.
        for path, suffix in (("/etc/ferrum/resources.yaml", ".resources.yaml"), ("/etc/ferrum/r.json", ".resources.json")):
            self.assertEqual(self.role_template(tmp["ansible.builtin.tempfile"]["suffix"], ferrum_edge_resources_path=path), suffix)
        # The same source the install copies; a private destination, never the live file (a container
        # validation relabels its mount with SELinux Z).
        install = self.tasks[self.names.index(RESOURCES_TASK)]["ansible.builtin.copy"]
        self.assertEqual(copy["ansible.builtin.copy"]["src"], install["src"])
        self.assertNotIn("remote_src", copy["ansible.builtin.copy"])
        self.assertEqual(copy["ansible.builtin.copy"]["dest"], "{{ ferrum_edge_resources_check.path }}")
        self.assertEqual((copy["ansible.builtin.copy"]["owner"], copy["ansible.builtin.copy"]["mode"]), ("root", "0600"))
        cmd = check["ansible.builtin.command"]
        self.assertEqual(cmd["chdir"], "/")
        self.assertEqual(check["environment"], "{{ ferrum_edge_env | combine(ferrum_edge_role_env) }}")
        for method, expected_head in (
            ("binary", [self.role_template("{{ ferrum_edge_staged_binary }}"), "validate"]),
            ("container", ["/usr/bin/docker", "run"]),
        ):
            with self.subTest(method):
                argv = shlex.split(self.role_template(cmd["cmd"], ferrum_edge_install_method=method,
                                                      ferrum_edge_resources_check={"path": "/tmp/x y.resources.yaml"}))
                self.assertEqual(argv[:2], expected_head)
                if method == "binary":
                    self.assertEqual(argv[2:], ["--mode", "file", "--spec", "/tmp/x y.resources.yaml"])
                else:
                    self.assertIn("/tmp/x y.resources.yaml:/tmp/resources.yaml:ro", argv)
        # Nothing it does counts as a change (a converged host stays at changed=0), and the private
        # file is removed whatever happens.
        for task in (tmp, copy, check):
            self.assertIs(task["changed_when"], False, task["name"])
        (cleanup,) = block["always"]
        self.assertEqual(cleanup["ansible.builtin.file"],
                         {"path": "{{ ferrum_edge_resources_check.path }}", "state": "absent"})

    def test_container_validation_keeps_the_document_extension(self) -> None:
        cmd = self.role_template("{{ ferrum_edge_validate_cmd }}", ferrum_edge_install_method="container",
                                 ferrum_edge_resources_path="/etc/ferrum/resources.json")
        self.assertIn(" --volume %s:/tmp/resources.json:ro ", cmd)
        self.assertTrue(cmd.endswith(" validate --mode file --spec /tmp/resources.json"), cmd)

    def test_container_method_validates_with_the_pinned_image(self) -> None:
        cmd = self.role_template("{{ ferrum_edge_validate_cmd }}", ferrum_edge_install_method="container")
        image = self.role_template("{{ ferrum_edge_image }}")
        self.assertIn(f" {image} validate --mode file --spec /tmp/resources.yaml", cmd)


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


@unittest.skipIf(Templar is None, "ansible-core is not installed")
class MissedReload(unittest.TestCase):
    """Issue #171: a run that ended after it replaced the document and before the SIGHUP. The next run
    finds the document in place, so the copy does not notify; what the running Edge has read is compared
    instead (test_ansible_outdated_service.py runs that comparison)."""

    def service(self, **overrides) -> dict:
        loader = DataLoader()
        variables = {}
        for part in ("defaults", "vars"):
            variables.update(_load_role_vars(loader, ROLE / part / "main.yml"))
        variables.update(ansible_facts={"architecture": "x86_64"}, ferrum_edge_config_dir="/etc/f")
        variables.update(overrides)
        # As the shared task passes it to its script.
        text = Templar(loader=loader, variables=variables).template(trust_as_template("{{ ferrum_edge_service | to_json }}"))
        return json.loads(text)

    def test_the_document_counts_as_read_when_the_method_reads_it(self) -> None:
        start = ["/etc/systemd/system/ferrum-edge.service", "/etc/f/ferrum-edge.env", "/etc/f/ferrum-edge.secrets.env"]
        for method, mode, at_start, at_reload in (
            ("binary", "file", "", "/etc/f/resources.yaml"),  # SIGHUP reads the path again
            ("container", "file", "/etc/f/resources.yaml", ""),  # only a new container mounts the new file
            ("binary", "database", "", ""),
            ("container", "dp", "", ""),
        ):
            with self.subTest(method=method, mode=mode):
                service = self.service(ferrum_edge_install_method=method, ferrum_edge_mode=mode)
                self.assertEqual(service["start_files"], [*start, at_start])
                self.assertEqual(service["reload_files"], [at_reload])
                self.assertEqual(service["document"], "/etc/f/resources.yaml")
                self.assertEqual(service["record"], "/etc/f/.bastion-service-edge.json")
                self.assertEqual(bool(service["binary"]), method == "binary")
                self.assertEqual(bool(service["image"]), method == "container")

    @unittest.skipIf(shutil.which("ansible-playbook") is None, "ansible-playbook is not installed")
    def test_it_is_reloaded_and_a_restart_takes_its_place(self) -> None:
        tmp = Path(tempfile.mkdtemp(prefix="bastion-edge-reload-"))
        self.addCleanup(shutil.rmtree, tmp, True)
        tasks = _load(ROLE / "tasks" / "main.yml")
        act = [t for t in tasks if "ferrum_host_outdated" in str(t.get("when"))]
        self.assertEqual(len(act), 2)
        handlers = _load(ROLE / "handlers" / "main.yml")
        for handler in handlers:  # the role's handlers with their conditions; only what they run is replaced
            state = handler.pop("ansible.builtin.systemd_service")["state"]
            handler["ansible.builtin.debug"] = {"msg": f"HANDLER-{state}"}
        playbook = tmp / "playbook.yml"
        playbook.write_text(yaml.safe_dump(
            [{"hosts": "localhost", "gather_facts": False, "tasks": act, "handlers": handlers}], sort_keys=False
        ), encoding="utf-8")
        env = dict(os.environ, ANSIBLE_LOCAL_TEMP=str(tmp / ".ansible"), ANSIBLE_NOCOLOR="1")
        for restart, reload, expected in (
            ([], ["it serves another document"], ["HANDLER-reloaded"]),
            (["it runs another binary"], [], ["HANDLER-restarted"]),
            (["it runs another binary"], ["it serves another document"], ["HANDLER-restarted"]),
            ([], [], []),
        ):
            with self.subTest(restart=bool(restart), reload=bool(reload)):
                facts = {"ferrum_host_outdated_reasons": restart, "ferrum_host_outdated_reload_reasons": reload}
                out = subprocess.run(
                    ["ansible-playbook", "-i", "localhost,", "-c", "local", str(playbook), "-e", json.dumps(facts)],
                    capture_output=True, text=True, env=env, timeout=300, check=False,
                )
                self.assertEqual(out.returncode, 0, out.stdout + out.stderr)
                self.assertEqual(re.findall(r"HANDLER-\w+", out.stdout), expected)


if __name__ == "__main__":
    unittest.main()
