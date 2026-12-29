"""The archives and the documented installation, end to end, against a stand-in for the download server.

The commands come from docs/guides/installation.md itself. `curl`, `cosign` and `gh` are stand-ins that
record their arguments, so this proves the commands and the archives, not the signatures.
"""

from __future__ import annotations

import os
import re
import shutil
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


# BREAK=<file> makes that file's transfer fail half way; TAMPER is a command run in the download
# directory after the last file arrived.
CURL = """for url; do :; done
name="${url##*/}"
if [ "$name" = "${BREAK:-}" ]; then echo partial >"$name"; exit 22; fi
cp "$SERVER/$name" . || exit 22
[ "$name" != SHA256SUMS.sigstore.json ] || eval "${TAMPER:-}"
"""
# REFUSE=<text> makes the check whose arguments contain that text fail. As the real tools do, a check
# also fails when a file it reads is missing.
VERIFIER = """case "$*" in *"${REFUSE:-nothing to refuse}"*) echo refused >&2; exit 1 ;; esac
for arg; do case "$arg" in *.json|*.tar.gz|SHA256SUMS) [ -s "$arg" ] || exit 1 ;; esac; done
"""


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

        cls.install, cls.enter = bash_blocks(section(INSTALL_GUIDE, "## Download, verify and install"))
        cls.install, count = re.subn(r"(?m)^VERSION=\d+\.\d+\.\d+$", f"VERSION={cls.version}", cls.install)
        assert count == 1, "the version is the only thing a user edits"

        cls.stubs = cls.tmp / "stubs"
        write_stub(cls.stubs, "curl", CURL)
        for tool in ("cosign", "gh"):
            write_stub(cls.stubs, tool, f'echo "{tool} $*" >>"$CALLS"\n{VERIFIER}')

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
        done = self.run_blocks(self.install, self.enter, smoke)
        self.assertEqual(done.returncode, 0, done.stdout + done.stderr)
        self.assertIn(f"\nferrum-bastion {self.version} is verified and installed\n", done.stdout)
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

    def test_any_failure_stops_before_extraction_and_keeps_the_shell(self) -> None:
        """The published text, pasted as it is into a shell without `set -e`."""
        platform = subprocess.run(["uname", "-sm"], capture_output=True, text=True, check=True).stdout.split()
        name = {"Linux": "linux", "Darwin": "macos"}[platform[0]]
        arch = {"arm64": "aarch64"}.get(platform[1], platform[1])
        cli_archive = f"ferrum-bastion-{name}-{arch}-{self.version}.tar.gz"
        bundles = f"ferrum-bastion-bundles-{self.version}.tar.gz"
        failures: dict[str, dict[str, str]] = {
            "wrong checksum": {"TAMPER": f"printf x >>{cli_archive}"},
            "wrong checksum of the bundles": {"TAMPER": f"printf x >>{bundles}"},
            "no checksum": {"TAMPER": f"grep -v {bundles} SHA256SUMS >s; mv s SHA256SUMS"},
            "two checksums": {"TAMPER": f"grep {bundles} SHA256SUMS >s; cat s >>SHA256SUMS"},
            "missing signature": {"TAMPER": "rm SHA256SUMS.sigstore.json"},
            "refused signature": {"REFUSE": "verify-blob"},
            "refused provenance": {"REFUSE": f"attestation verify {cli_archive}"},
            "refused provenance of the bundles": {"REFUSE": f"attestation verify {bundles}"},
            "unsupported platform": {},
        }
        for file in (cli_archive, bundles, release.SUMS, release.SIGNATURE):
            failures[f"failed download of {file}"] = {"BREAK": file}
        unsupported = self.work / "unsupported"
        write_stub(unsupported, "uname", "echo Plan9\n")
        shells = [s for s in ("bash", "zsh") if shutil.which(s)]
        for name, env in failures.items():
            for shell in shells:
                with self.subTest(name, shell=shell):
                    directory = self.work / f"{name} {shell}".replace(" ", "-")
                    directory.mkdir()
                    if name == "unsupported platform":
                        env["PATH"] = f"{unsupported}{os.pathsep}{self.env['PATH']}"
                    script = f"{self.install}\n{self.enter}\necho the shell is still open\n"
                    argv = [shell, "-f", "-c", script] if shell == "zsh" else [shell, "-c", script]
                    everything = {**os.environ, **self.env, **env}
                    done = subprocess.run(argv, cwd=directory, env=everything, capture_output=True, text=True)
                    self.assertIn("the shell is still open", done.stdout)
                    self.assertNotIn("verified and installed", done.stdout)
                    self.assertFalse((self.work / "home/.local").exists(), "a program was installed")
                    extracted = [p.name for p in directory.iterdir() if p.is_dir()]
                    self.assertEqual(extracted, [], "an archive was extracted")

    def test_the_block_works_in_zsh(self) -> None:
        if shutil.which("zsh") is None:
            self.skipTest("zsh not installed")
        argv = ["zsh", "-f", "-c", f"{self.install}\n{self.enter}\nls examples"]
        env = {**os.environ, **self.env}
        done = subprocess.run(argv, cwd=self.work / "dl", env=env, capture_output=True, text=True)
        self.assertEqual(done.returncode, 0, done.stdout + done.stderr)
        self.assertIn("kubernetes-evaluation", done.stdout)

    def test_published_blocks_have_no_comments(self) -> None:
        """An interactive zsh, the default shell of macOS, runs a pasted `# comment` as a command."""
        hand_install = section(ROOT / "kubernetes/README.md", "## Hand install (without Bastion)")
        releasing = section(ROOT / "docs/guides/releasing.md", "## 5. Publish by hand")
        for block in [self.install, self.enter, *bash_blocks(hand_install), *bash_blocks(releasing)]:
            self.assertNotRegex(block, r"(?m)(^|\s)#\s")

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
