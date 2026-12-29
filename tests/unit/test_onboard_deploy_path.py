"""Which path step 5 of integrations/migration/onboard.sh takes, and what it hands over.

The script runs to the end with stubs on PATH for ferrum-migrate, docker, curl and ferrum-bastion that log
their arguments: no network, no Docker, no gateway.

Run: python -m unittest discover -s tests/unit -p 'test_*.py'
"""

from __future__ import annotations

import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ONBOARD = Path(__file__).resolve().parents[2] / "integrations" / "migration" / "onboard.sh"
IMAGE = "registry.example.com/ferrum-edge@sha256:" + "a" * 64

MIGRATE = r"""#!/usr/bin/env bash
case "$1" in
  --version) echo "ferrum-migrate $MIGRATE_VERSION" ;;
  platforms) echo "kong  Kong declarative configuration" ;;
  check) echo '{}' ;;
  convert)
    while [ "$1" != --out ]; do shift; done
    mkdir -p "$2"
    printf 'version: "1"\nproxies:\n  - {id: orders, listen_path: /orders}\n' >"$2/resources.yaml"
    printf 'FERRUM_MODE=file\nFERRUM_PROXY_HTTP_PORT=8000\n%s' "$MORE_SETTINGS" >"$2/ferrum.conf"
    echo '{"schema_version": "1", "summary": {}, "caveats": []}' >"$2/migration-report.json" ;;
esac
"""
DOCKER = r"""#!/usr/bin/env bash
echo "docker $*" >>"$CALLS"
case "$1 $2" in
  "network inspect") case "$*" in *staging*) echo id ;; *) exit 1 ;; esac ;;
  "inspect -f") echo true ;;
  *) echo id ;;
esac
"""
CURL = "#!/usr/bin/env bash\nprintf 200\n"
BASTION = '#!/usr/bin/env bash\necho "ferrum-bastion $*" >>"$CALLS"\n'


class DeployPathTest(unittest.TestCase):
    def setUp(self) -> None:
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.dir = Path(temporary.name)
        self.calls = self.dir / "calls"
        self.runs = 0
        for name, body in (("ferrum-migrate", MIGRATE), ("docker", DOCKER), ("curl", CURL), ("ferrum-bastion", BASTION)):
            stub = self.dir / "bin" / name
            stub.parent.mkdir(exist_ok=True)
            stub.write_text(body, encoding="utf-8")
            stub.chmod(0o755)
        (self.dir / "kong.yaml").write_text("_format_version: '3.0'\n", encoding="utf-8")
        self.extra = self.dir / "extra.pem"
        self.extra.write_text("extra\n", encoding="utf-8")
        self.secrets = self.dir / "secret.env"
        self.secrets.write_text("FERRUM_EXAMPLE=value\n", encoding="utf-8")
        self.secrets.chmod(0o600)

    def onboard(self, *options: str, settings: str = "") -> subprocess.CompletedProcess[str]:
        """One run with its own log of calls and its own work directory; the conversion adds `settings`."""
        self.calls.write_text("", encoding="utf-8")
        self.runs += 1
        version = next(line.split('"')[1] for line in ONBOARD.read_text(encoding="utf-8").splitlines()
                       if line.startswith("readonly MIGRATION_VERSION="))
        return subprocess.run(
            ["bash", str(ONBOARD), "--from", "kong", "--input", str(self.dir / "kong.yaml"), "--name", "shop",
             "--workdir", str(self.workdir()), "--acceptance", "curl", *options],
            env={**os.environ, "PATH": f"{self.dir / 'bin'}{os.pathsep}{os.environ['PATH']}",
                 "CALLS": str(self.calls), "MIGRATE_VERSION": version, "MORE_SETTINGS": settings, "FERRUM_MIGRATE_PYTHON": sys.executable,
                 "FERRUM_MIGRATE": str(self.dir / "bin" / "ferrum-migrate")},
            capture_output=True, text=True, timeout=120, check=False,
        )

    def container_only(self) -> dict[str, tuple[str, str]]:
        """Option -> its value, and the argument of `docker run -d` that applies it."""
        return {
            "--eval-network": ("staging", "--network staging"),
            "--edge-image": (IMAGE, f"{IMAGE} run --settings"),
            "--mount": (f"{self.extra}:/etc/extra.pem", f"-v {self.extra}:/etc/extra.pem:ro"),
            "--secret-env-file": (str(self.secrets), f"--env-file {self.secrets}"),
        }

    def workdir(self) -> Path:
        return self.dir / f"wd{self.runs}"

    def evaluation(self, name: str) -> str:
        return (self.workdir() / "05-evaluation" / name).read_text(encoding="utf-8")

    def test_without_those_options_ferrum_bastion_deploys(self) -> None:
        done = self.onboard()
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertEqual(self.evaluation("deploy-path.txt"), "bastion\n")
        self.assertNotIn("NOTE", self.evaluation("ferrum-stack.yaml"))
        calls = self.calls.read_text(encoding="utf-8").splitlines()
        self.assertIn("ferrum-bastion lock", calls)
        self.assertIn("ferrum-bastion deploy --env evaluation --non-interactive", calls)
        self.assertFalse([c for c in calls if c.startswith("docker run -d")], calls)

    def test_an_option_the_stack_cannot_carry_takes_the_container_path(self) -> None:
        for option, (value, argument) in self.container_only().items():
            with self.subTest(option=option):
                done = self.onboard(option, value)
                self.assertEqual(done.returncode, 0, done.stderr)
                path = self.evaluation("deploy-path.txt")
                self.assertTrue(path.startswith("container\n"), path)
                self.assertIn(f"{option} cannot be passed on to ferrum-bastion", path)
                self.assertIn("# NOTE", self.evaluation("ferrum-stack.yaml"))
                calls = self.calls.read_text(encoding="utf-8").splitlines()
                self.assertFalse([c for c in calls if c.startswith("ferrum-bastion")], calls)
                self.assertIn(argument, next(c for c in calls if c.startswith("docker run -d")))

    def test_a_setting_that_compose_targets_ignore_takes_the_container_path(self) -> None:
        setting = "FERRUM_TRUSTED_PROXIES=192.0.2.0/24\n"
        done = self.onboard(settings=setting)
        self.assertEqual(done.returncode, 0, done.stderr)
        path = self.evaluation("deploy-path.txt")
        self.assertTrue(path.startswith("container\n"), path)
        self.assertIn("FERRUM_TRUSTED_PROXIES is not applied by ferrum-bastion", path)
        self.assertNotIn("192.0.2.0", path)
        env = (self.workdir() / "03-config" / "ferrum.env").read_text(encoding="utf-8")
        self.assertIn(setting, env)
        self.assertNotIn("ferrum-bastion", self.calls.read_text(encoding="utf-8"))

        done = self.onboard("--deploy-via", "bastion", settings=setting)
        self.assertEqual(done.returncode, 6, done.stderr)
        self.assertIn("FERRUM_TRUSTED_PROXIES is not applied by ferrum-bastion", done.stderr)
        self.assertNotIn("192.0.2.0", done.stdout + done.stderr)
        calls = self.calls.read_text(encoding="utf-8")
        self.assertNotIn("ferrum-bastion", calls)
        self.assertNotIn("docker run -d", calls)

    def test_deploy_via_bastion_refuses_such_an_option_before_any_step(self) -> None:
        for option, (value, _) in [*self.container_only().items(), ("--ready-timeout", ("5", ""))]:
            with self.subTest(option=option):
                done = self.onboard("--deploy-via", "bastion", option, value)
                self.assertEqual(done.returncode, 2, done.stderr)
                self.assertIn(f"--deploy-via bastion cannot apply {option}", done.stderr)
                self.assertFalse(self.workdir().exists())
                self.assertEqual(self.calls.read_text(encoding="utf-8"), "")

    def test_a_ready_timeout_becomes_the_timeout_of_ferrum_bastion(self) -> None:
        done = self.onboard("--ready-timeout", "240")
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertIn("ferrum-bastion deploy --env evaluation --non-interactive --timeout 240\n",
                      self.calls.read_text(encoding="utf-8"))

    def test_a_ready_timeout_is_decimal_and_below_ten_takes_the_container_path(self) -> None:
        for given, bastion in (("5", None), ("08", None), ("10", "10"), ("010", "10")):
            with self.subTest(given=given):
                done = self.onboard("--ready-timeout", given)
                self.assertEqual(done.returncode, 0, done.stderr)
                calls = self.calls.read_text(encoding="utf-8")
                if bastion:
                    self.assertIn(f"--non-interactive --timeout {bastion}\n", calls)
                else:
                    self.assertNotIn("ferrum-bastion", calls)
                    self.assertIn(f"--ready-timeout {int(given)} cannot", self.evaluation("deploy-path.txt"))


if __name__ == "__main__":
    unittest.main()
