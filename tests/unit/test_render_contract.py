"""The render contract lists every parameter in the CLI's golden renders."""

from __future__ import annotations

import re
import unittest
from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parents[2]
GOLDEN = ROOT / "cli/tests/golden"
CONTRACT = (ROOT / "docs/architecture/render-contract.md").read_text()


def section(heading: str) -> str:
    """The text below the heading that starts with `heading`, up to the next one of its level."""
    level = heading.split(" ", 1)[0]
    body = CONTRACT.split(f"\n{heading}", 1)[1]
    return re.split(rf"\n#{{2,{len(level)}}} ", body, maxsplit=1)[0]


def names(text: str) -> set[str]:
    """The words in backticks, with `a.{b,c}` as `a.b` and `a.c`, and `a.*` as `a`."""
    found = set()
    for word in re.findall(r"`([^`\n]+)`", text):
        group = re.fullmatch(r"(.*)\{([^}]+)\}", word)
        words = [group[1] + part for part in group[2].split(",")] if group else [word]
        found.update(w.removesuffix(".*") for w in words)
    return found


def leaves(node: object, path: str = "") -> list[str]:
    """The dotted path of every value; one with a dotted key (an annotation) ends at its map."""
    if not isinstance(node, dict) or not node or any("." in key for key in node):
        return [path]
    return [leaf for key, value in node.items() for leaf in leaves(value, f"{path}.{key}".lstrip("."))]


def listed(path: str, contract: set[str]) -> bool:
    parts = path.split(".")
    return any(".".join(parts[:n]) in contract for n in range(1, len(parts) + 1))


def golden(pattern: str) -> list[Path]:
    paths = sorted(GOLDEN.glob(pattern))
    assert paths, pattern
    return paths


class RenderContractTest(unittest.TestCase):
    def missing(self, pattern: str, contract: set[str]) -> dict[str, list[str]]:
        """Values of the golden files that `contract` does not list, by file."""
        out = {}
        for path in golden(pattern):
            absent = [p for p in leaves(yaml.safe_load(path.read_text())) if not listed(p, contract)]
            if absent:
                out[str(path.relative_to(GOLDEN))] = absent
        return out

    def test_compose_variables(self) -> None:
        contract = names(section("## 2. "))
        for path in golden("**/bastion.env"):
            keys = re.findall(r"(?m)^([A-Z0-9_]+)=", path.read_text())
            self.assertEqual([k for k in keys if k not in contract], [], path)

    def test_edge_chart_values(self) -> None:
        contract = names(section("### 3.1 "))
        for release in ("ferrum-edge", "ferrum-cp", "ferrum-dp"):
            self.assertEqual(self.missing(f"**/values/{release}.yaml", contract), {})

    def test_bastion_chart_values(self) -> None:
        for heading, release in (
            ("### 3.2 ", "ferrum-foundry"),
            ("### 3.3 ", "ferrum-nexus"),
            ("### 3.3a ", "ferrum-postgres"),
        ):
            block = re.search(r"```yaml\n(.*?)```", section(heading), re.S)
            assert block, heading
            contract = set(leaves(yaml.safe_load(block[1])))
            self.assertEqual(self.missing(f"**/values/{release}.yaml", contract), {})

    def test_ansible_variables(self) -> None:
        block = re.search(r"```yaml\n(.*?)```", section("## 4. "), re.S)
        assert block
        contract = set(yaml.safe_load(block[1]))
        self.assertEqual(self.missing("**/group_vars/**/bastion.yml", contract), {})

    def test_ansible_variables_of_a_run(self) -> None:
        # The golden files do not have these: the CLI passes them on the command line.
        _, block = re.findall(r"```yaml\n(.*?)```", section("## 4. "), re.S)
        passed = {name for source in ("exec", "app")
                  for name in re.findall(r'"(bastion_[a-z_]+)"', (ROOT / f"cli/src/{source}.rs").read_text())}
        self.assertEqual(passed, set(yaml.safe_load(block)))


if __name__ == "__main__":
    unittest.main()
