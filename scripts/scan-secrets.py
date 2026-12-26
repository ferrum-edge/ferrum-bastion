#!/usr/bin/env python3
"""Scan every file that can be committed for secrets, with gitleaks.

`gitleaks dir .` also reads what git ignores (build output, test work directories with throwaway
keys) and reports it. This copies the tracked files and the untracked ones git does not ignore, as
they are in the working tree, to a temporary directory and scans that. A tracked file is scanned
even when an ignore rule matches it. In a clean checkout, as in CI, these are all the files.

Usage: scripts/scan-secrets.py [gitleaks options]     exit status: that of gitleaks; 2 when the files
cannot be listed or copied, or gitleaks is missing. Findings name paths relative to the repository.
"""

from __future__ import annotations

import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


def committable_files(root: Path) -> list[str]:
    listed = subprocess.run(
        ["git", "-C", str(root), "ls-files", "-z", "--cached", "--others", "--exclude-standard"], capture_output=True, check=True
    )
    return sorted({p for p in listed.stdout.decode("utf-8", "surrogateescape").split("\0") if p})


def main(argv: list[str]) -> int:
    gitleaks = shutil.which("gitleaks")
    if gitleaks is None:
        print("scan-secrets: gitleaks is required", file=sys.stderr)
        return 2
    try:
        files = committable_files(ROOT)
        with tempfile.TemporaryDirectory(prefix="bastion-secrets-") as tmp:
            copied = 0
            for rel in files:
                source, target = ROOT / rel, Path(tmp) / rel
                if source.is_symlink() or not source.is_file():
                    continue  # a deleted file, a link (its target is listed itself) or another repository
                target.parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(source, target)
                copied += 1
            if not copied:
                print("scan-secrets: git lists no file to scan", file=sys.stderr)
                return 2
            print(f"scan-secrets: {copied} tracked or new files", file=sys.stderr)
            return subprocess.run([gitleaks, "dir", "--no-banner", "--redact", *argv, "."], cwd=tmp, check=False).returncode
    except subprocess.CalledProcessError as exc:
        print(f"scan-secrets: git cannot list the files: {exc.stderr.decode('utf-8', 'replace').strip()}", file=sys.stderr)
    except OSError as exc:
        print(f"scan-secrets: {exc}", file=sys.stderr)
    return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
