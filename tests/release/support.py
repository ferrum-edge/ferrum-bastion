"""Shared helpers for the release tests: the repository, its built CLI, documented commands, stubs."""

from __future__ import annotations

import importlib.util
import os
import re
import subprocess
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
INSTALL_GUIDE = ROOT / "docs/guides/installation.md"


def load_release_module():
    spec = importlib.util.spec_from_file_location("bastion_release", ROOT / "scripts/release/release.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def cli() -> Path:
    """The built CLI (`make cli-build`), or BASTION_BIN. Missing is an error: a skip would hide the test."""
    path = Path(os.environ.get("BASTION_BIN", ROOT / "target/release/ferrum-bastion"))
    if not path.is_file():
        raise RuntimeError(f"no CLI at {path}: run `make cli-build` first, or set BASTION_BIN")
    return path


def cli_version() -> str:
    return subprocess.run([cli(), "--version"], capture_output=True, text=True, check=True).stdout.split()[1]


def section(path: Path, heading: str) -> str:
    """The text below `heading` (written with its #s) up to the next heading of the same or a higher level."""
    level = heading.split(" ")[0]
    text = path.read_text(encoding="utf-8")
    start = text.index(f"\n{heading}\n") + len(heading) + 2
    # A `# comment` inside a fenced block is not a heading: skip each block as a whole.
    for match in re.compile(rf"^```.*?^```$|^#{{1,{len(level)}}} ", re.M | re.S).finditer(text, start):
        if match.group().startswith("#"):
            return text[start : match.start()]
    return text[start:]


def bash_blocks(text: str) -> list[str]:
    return re.findall(r"^```bash\n(.*?)^```$", text, re.M | re.S)


def write_stub(directory: Path, name: str, body: str) -> None:
    """An executable stand-in for `name`, first on PATH when `directory` is."""
    directory.mkdir(parents=True, exist_ok=True)
    path = directory / name
    path.write_text("#!/usr/bin/env bash\n" + body, encoding="utf-8")
    path.chmod(0o755)


def run_bash(script: str, cwd: Path, env: dict[str, str]) -> subprocess.CompletedProcess:
    bash = os.environ.get("BASH_UNDER_TEST", "bash")
    return subprocess.run(
        [bash, "-c", script], cwd=cwd, env={**os.environ, **env}, capture_output=True, text=True, timeout=300
    )
