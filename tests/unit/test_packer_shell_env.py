"""The AMI template's shell provisioner hands its environment_vars to the script (issue #28).

A custom `execute_command` replaces Packer's default `chmod +x {{.Path}}; {{.Vars}} {{.Path}}`, so it
must interpolate `{{ .Vars }}` itself; `sudo -E` keeps only the caller's environment, which does not
hold the provisioner's variables, and the inline script (run with `sh -eu`) then stops at the first
`$ASSET_URL`. This test renders `execute_command` the way Packer does (`{{ .Vars }}` becomes
`KEY='value' ` pairs, `{{ .Path }}` the uploaded script) and runs it with a `sudo` stand-in, then
checks the script saw both variables.

Run: python -m unittest discover -s tests/unit -p 'test_*.py'
"""

from __future__ import annotations

import os
import re
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
TEMPLATE = REPO / "vm" / "packer" / "ferrum-edge.pkr.hcl"

# A sudo that drops its options and runs the command, as passwordless sudo on the build host does.
FAKE_SUDO = """#!/bin/sh
while [ "$#" -gt 0 ]; do
  case "$1" in
    -*) shift ;;
    *) break ;;
  esac
done
exec "$@"
"""


def _shell_provisioner() -> str:
    text = TEMPLATE.read_text(encoding="utf-8")
    match = re.search(r'provisioner "shell" \{(.*?)\n  \}\n', text, re.S)
    if match is None:
        raise AssertionError(f"no shell provisioner in {TEMPLATE}")
    return match.group(1)


def _environment_var_names(block: str) -> list[str]:
    match = re.search(r"environment_vars = \[(.*?)\]", block, re.S)
    if match is None:
        raise AssertionError("the shell provisioner declares no environment_vars")
    return re.findall(r'"([A-Z0-9_]+)=', match.group(1))


def _execute_command(block: str) -> str:
    match = re.search(r'execute_command = "((?:[^"\\]|\\.)*)"', block)
    if match is None:
        raise AssertionError("the shell provisioner sets no execute_command")
    return match.group(1)


def _render(command: str, env: dict[str, str], path: Path) -> str:
    # Packer's default env_var_format for the shell provisioner is "%s='%s' ".
    pairs = "".join(f"{k}='{v}' " for k, v in env.items())
    return re.sub(r"\{\{\s*\.Path\s*\}\}", str(path), re.sub(r"\{\{\s*\.Vars\s*\}\}", pairs, command))


@unittest.skipIf(shutil.which("sh") is None, "sh is required")
class PackerShellProvisionerEnvironment(unittest.TestCase):
    def test_execute_command_passes_environment_vars_to_the_script(self) -> None:
        block = _shell_provisioner()
        names = _environment_var_names(block)
        self.assertEqual(names, ["ASSET_URL", "ASSET_SHA256"])
        command = _execute_command(block)
        self.assertRegex(command, r"\{\{\s*\.Vars\s*\}\}")
        env = {
            "ASSET_URL": "https://example.invalid/ferrum-edge",
            "ASSET_SHA256": "0" * 64,
            "PACKER_BUILD_NAME": "ubuntu",
        }
        with tempfile.TemporaryDirectory() as tmp:
            work = Path(tmp)
            bin_dir = work / "bin"
            bin_dir.mkdir()
            sudo = bin_dir / "sudo"
            sudo.write_text(FAKE_SUDO, encoding="utf-8")
            sudo.chmod(0o755)
            out = work / "seen"
            script = work / "script.sh"
            script.write_text(
                f'printf "%s\\n%s\\n" "$ASSET_URL" "$ASSET_SHA256" > "{out}"\n', encoding="utf-8"
            )
            caller_env = {k: v for k, v in os.environ.items() if not k.startswith("ASSET_")}
            caller_env["PATH"] = f"{bin_dir}{os.pathsep}{caller_env.get('PATH', '')}"
            result = subprocess.run(
                ["sh", "-c", _render(command, env, script)],
                env=caller_env,
                capture_output=True,
                text=True,
                timeout=30,
                check=False,
            )
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(
                out.read_text(encoding="utf-8").splitlines(),
                [env["ASSET_URL"], env["ASSET_SHA256"]],
            )


if __name__ == "__main__":
    unittest.main()
