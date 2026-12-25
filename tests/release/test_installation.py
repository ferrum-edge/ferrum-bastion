"""The archives and the documented installation, end to end, against a stand-in for the download server.

The commands come from docs/guides/installation.md itself. `curl`, `cosign` and `gh` are stand-ins that
record their arguments, so this proves the commands and the archives, not the signatures.
"""

from __future__ import annotations

import os
import re
import subprocess
import tarfile
import tempfile
import unittest
from pathlib import Path

from support import INSTALL_GUIDE, ROOT, bash_blocks, cli, cli_version, load_release_module, run_bash, section, write_stub

release = load_release_module()
# Pages for contributors link to source files that only a checkout has; the qualification records are
# history. Every other page of the archive must work without a checkout.
CHECKOUT_ONLY = ("docs/guides/adding-a-", "docs/qualification/")


class InstallationTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        tmp = tempfile.TemporaryDirectory()
        cls.addClassCleanup(tmp.cleanup)
        cls.tmp = Path(tmp.name)
        cls.version = cli_version()
        cls.server = cls.tmp / "server"
        cls.server.mkdir()
        tools = ROOT / "scripts/release"
        subprocess.run([tools / "package-bundles.sh", cls.version, cls.server], check=True)
        for platform in release.PLATFORMS:
            subprocess.run([tools / "package-cli.sh", cli(), platform, cls.version, cls.server], check=True)
            (cls.server / f"ferrum-bastion-{platform}-{cls.version}.cdx.json").write_text("{}")
        release.write_sums(cls.version, cls.server)
        (cls.server / release.SIGNATURE).write_text("{}")
        release.check_complete(cls.version, cls.server)

        blocks = bash_blocks(section(INSTALL_GUIDE, "## Download, verify and install"))
        cls.download, cls.verify, cls.install = blocks
        cls.download = re.sub(r"(?m)^VERSION=.*$", f"VERSION={cls.version}", cls.download)

        cls.stubs = cls.tmp / "stubs"
        write_stub(cls.stubs, "curl", 'for url; do :; done\ncp "$SERVER/${url##*/}" .\n')
        for tool in ("cosign", "gh"):
            write_stub(cls.stubs, tool, f'echo "{tool} $*" >>"$CALLS"\n[ "${{REFUSE:-}}" != {tool} ]\n')

    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory(dir=self.tmp)
        self.addCleanup(tmp.cleanup)
        self.work = Path(tmp.name)
        self.env = {
            "PATH": f"{self.stubs}{os.pathsep}{os.environ['PATH']}",
            "HOME": str(self.work / "home"),
            "SERVER": str(self.server),
            "CALLS": str(self.work / "calls"),
        }
        (self.work / "home").mkdir()
        (self.work / "dl").mkdir()

    def run_blocks(self, *blocks: str, **env: str) -> subprocess.CompletedProcess:
        return run_bash("\n".join(blocks), self.work / "dl", {**self.env, **env})

    def test_the_documented_commands_install_a_working_cli(self) -> None:
        smoke = '\nscripts/release/smoke-packaged-cli.sh "$(command -v ferrum-bastion)" . "$VERSION"\n'
        done = self.run_blocks("set -e", self.download, self.verify, self.install, smoke)
        self.assertEqual(done.returncode, 0, done.stdout + done.stderr)
        self.assertIn("\nverified\n", done.stdout)
        self.assertIn("every shipped example validates", done.stdout)
        self.assertTrue((self.work / "home/.local/bin/ferrum-bastion").is_file())

        tag = f"refs/tags/v{self.version}"
        workflow = "ferrum-edge/ferrum-bastion/.github/workflows/release.yml"
        calls = (self.work / "calls").read_text().splitlines()
        self.assertIn(f"--certificate-identity https://github.com/{workflow}@{tag} ", calls[0])
        attested = [c for c in calls if c.startswith("gh attestation verify")]
        self.assertEqual(len(attested), 2)
        for call in attested:
            self.assertIn(f"--signer-workflow {workflow} --source-ref {tag}", call)

    def test_verification_stops_on_any_failure(self) -> None:
        changes = {
            "a changed archive": 'printf x >>"$CLI.tar.gz"',
            "no checksum": 'grep -v "$CLI.tar.gz" SHA256SUMS >s; mv s SHA256SUMS',
            "two checksums": 'grep "$BUNDLES.tar.gz" SHA256SUMS >s; cat s >>SHA256SUMS',
        }
        for name, change in changes.items():
            with self.subTest(name):
                done = self.run_blocks(self.download, change, self.verify)
                self.assertNotEqual(done.returncode, 0)
                self.assertNotIn("verified\n", done.stdout)
        for tool in ("cosign", "gh"):
            with self.subTest(refused_by=tool):
                done = self.run_blocks(self.download, self.verify, REFUSE=tool)
                self.assertNotEqual(done.returncode, 0)
                self.assertNotIn("verified\n", done.stdout)

    def test_the_bundles_archive_is_complete_without_a_checkout(self) -> None:
        with tarfile.open(self.server / f"ferrum-bastion-bundles-{self.version}.tar.gz") as tar:
            tar.extractall(self.work, filter="data")
        root = self.work / f"ferrum-bastion-bundles-{self.version}"
        broken = []
        for page in sorted(root.rglob("*.md")):
            name = page.relative_to(root).as_posix()
            if name.startswith(CHECKOUT_ONLY) or name.startswith("kubernetes/helm/vendor/"):
                continue
            for target in re.findall(r"\]\(([^)\s]+)\)", page.read_text(encoding="utf-8")):
                path = target.split("#")[0]
                if path and not re.match(r"[a-z]+:", path) and not (page.parent / path).exists():
                    broken.append(f"{name} -> {target}")
        self.assertEqual(broken, [])
        subprocess.run([root / "scripts/verify-vendored-charts.sh"], check=True, capture_output=True)

    def test_the_documented_minimums_are_the_checked_ones(self) -> None:
        checker = (ROOT / "scripts/release/check-binary.sh").read_text()
        glibc = re.search(r"MAX_GLIBC=(\S+)", checker).group(1)
        for page in (INSTALL_GUIDE, ROOT / "README.md"):
            self.assertIn(f"glibc {glibc}", page.read_text())
        workflow = (ROOT / ".github/workflows/release-build.yml").read_text()
        self.assertRegex(workflow, r"os: macos-15, .*aarch64-apple-darwin")
        self.assertRegex(workflow, r"os: macos-15-intel, .*x86_64-apple-darwin")
        self.assertEqual(INSTALL_GUIDE.read_text().count("| macOS 15, "), 2)


if __name__ == "__main__":
    unittest.main()
