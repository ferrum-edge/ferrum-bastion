"""Tests for scripts/build-nexus-image.sh: the file modes that reach the image (fake docker, local Git repository).

COPY keeps the modes of the build context, and Nexus does not always run as the image's own user (the Ansible role
uses uid 65531), so every file must be readable for everyone, whatever umask the caller has.

Run: python -m unittest discover -s tests/unit -p 'test_*.py'
"""

from __future__ import annotations

import json
import os
import subprocess
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().parents[2] / "scripts/build-nexus-image.sh"
URL = "https://github.com/ferrum-edge/ferrum-nexus.git"
IMAGE_ID = "sha256:" + "1" * 64
DOCKER = f"""#!/bin/sh
for context; do :; done
case "$1 $2" in
  "buildx version") ;;
  "buildx build")
    umask >"$SEEN/umask"
    cd "$context" || exit 1
    find . -type f ! -path './.git/*' | sort >"$SEEN/files"
    find . -mindepth 1 -name .git -prune -o -type f ! -perm -004 -print -o -type d ! -name . ! -perm -005 -print >"$SEEN/unreadable"
    find . -type f ! -path './.git/*' -perm -001 >"$SEEN/executable" ;;
  "image inspect") case "$4" in *revision*) echo "$COMMIT" ;; *) echo {IMAGE_ID} ;; esac ;;
  *) exit 2 ;;
esac
"""


class BuildNexusImageTest(unittest.TestCase):
    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.tmp = Path(tmp.name)
        self.upstream, bin_dir = self.tmp / "upstream", self.tmp / "bin"
        for rel in ("docker/Dockerfile", "shared/package.json", "server/src/index.ts", "tools/run.sh"):
            path = self.upstream / rel
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text("text\n", encoding="utf-8")
        (self.upstream / "tools/run.sh").chmod(0o755)
        bin_dir.mkdir()
        (bin_dir / "docker").write_text(DOCKER, encoding="utf-8")
        (bin_dir / "docker").chmod(0o755)
        config = self.tmp / "gitconfig"
        config.write_text(f'[user]\n\tname = t\n\temail = t@localhost\n[url "{self.upstream}"]\n\tinsteadOf = {URL}\n', encoding="utf-8")
        self.env = {**os.environ, "PATH": f"{bin_dir}{os.pathsep}{os.environ['PATH']}", "TMPDIR": str(self.tmp)}
        self.env |= {"GIT_CONFIG_GLOBAL": str(config), "GIT_CONFIG_NOSYSTEM": "1"}
        self.git("init", "-q")
        self.git("add", ".")
        self.git("commit", "-q", "-m", "release")
        self.env["COMMIT"] = self.git("rev-parse", "HEAD")

    def git(self, *args: str) -> str:
        return subprocess.run(["git", "-C", str(self.upstream), *args], check=True, capture_output=True, text=True, env=self.env, timeout=60).stdout.strip()

    def test_the_files_are_readable_for_every_user_whatever_the_umask(self) -> None:
        for umask in (0o022, 0o027, 0o077):
            with self.subTest(umask=f"{umask:03o}"):
                seen = self.tmp / f"seen-{umask:03o}"
                seen.mkdir()
                argv = ["bash", str(SCRIPT), "--commit", self.env["COMMIT"], "--tag", "test/nexus:1"]
                result = subprocess.run(argv, capture_output=True, text=True, check=False, timeout=300, umask=umask, env={**self.env, "SEEN": str(seen)})
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(json.loads(result.stdout), {"image": "test/nexus:1", "id": IMAGE_ID})
                files = (seen / "files").read_text().split()
                self.assertEqual(files, ["./docker/Dockerfile", "./server/src/index.ts", "./shared/package.json", "./tools/run.sh"])
                self.assertEqual((seen / "unreadable").read_text(), "")
                self.assertEqual((seen / "executable").read_text().split(), ["./tools/run.sh"])
                # Only the checkout gets the wider modes: what the build itself writes keeps the caller's umask.
                self.assertEqual(int((seen / "umask").read_text(), 8), umask)


if __name__ == "__main__":
    unittest.main()
