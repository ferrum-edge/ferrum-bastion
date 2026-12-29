"""The generated stack file reference describes every field, with an example per secret source."""

from __future__ import annotations

import json
import re
import unittest
from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parents[2]
SCHEMA = json.loads((ROOT / "schemas/ferrum-stack.v1alpha1.schema.json").read_text(encoding="utf-8"))
PAGE = (ROOT / "docs/stack-file.md").read_text(encoding="utf-8")
# Definitions with a section of their own, because several fields use them.
SHARED = {"tlsSource": "TLS source", "secretRef": "Secret reference"}


def fields(node: object, path: str = ""):
    """Every (path, schema) of a property anywhere in the schema."""
    if isinstance(node, list):
        for item in node:
            yield from fields(item, path)
    elif isinstance(node, dict):
        for key, value in node.items():
            if key == "properties":
                for name, prop in value.items():
                    yield f"{path}.{name}", prop
                    yield from fields(prop, f"{path}.{name}")
            else:
                yield from fields(value, f"{path}/{key}")


def paths(node: dict, path: str):
    """The path of every field below `node`, as the page writes it: section, then row."""
    name = node.get("$ref", "").removeprefix("#/$defs/")
    if name in SHARED:
        return
    node = {**SCHEMA["$defs"].get(name, {}), **node}
    for key, prop in node.get("properties", {}).items():
        yield f"{path}.{key}"
        yield from paths(prop, f"{path}.{key}")
    if "items" in node:
        yield from paths(node["items"], path)
    if isinstance(node.get("additionalProperties"), dict):
        yield from paths(node["additionalProperties"], f"{path}.<name>")


class StackReference(unittest.TestCase):
    def test_every_field_has_a_description(self):
        # apiVersion, kind, metadata and spec are the document itself, not settings.
        envelope = {".apiVersion", ".kind", ".metadata", ".spec"}
        missing = [
            path
            for path, prop in fields(SCHEMA)
            if path not in envelope
            and not prop.get("description")
            and not SCHEMA["$defs"].get(prop.get("$ref", "").removeprefix("#/$defs/"), {}).get("description")
        ]
        self.assertEqual(missing, [])

    def test_every_field_is_on_the_page(self):
        listed = {
            f"{title.replace('&lt;', '<')}.{name}"
            for title, table in re.findall(r"^## (.+?)\n(.*?)(?=^## |\Z)", PAGE, re.M | re.S)
            for name in re.findall(r"^\| `([^`]+)` \|", table, re.M)
        }
        defined = {path for part in ("metadata", "spec") for path in paths(SCHEMA["properties"][part], part)}
        for name, title in SHARED.items():
            defined.update(paths(SCHEMA["$defs"][name], title))
        self.assertEqual(sorted(defined ^ listed), [])

    def test_every_secret_source_has_an_example(self):
        examples = [yaml.safe_load(block)["spec"]["secrets"] for block in re.findall(r"```yaml\n(.*?)```", PAGE, re.S)]
        references = [(name, ref) for example in examples for name, ref in example.items()]
        self.assertLessEqual({name for name, _ in references}, set(SCHEMA["$defs"]["secrets"]["properties"]))
        sources = SCHEMA["$defs"]["secretRef"]["properties"]
        self.assertEqual({source for _, ref in references for source in ref}, set(sources))
        for name, ref in references:
            ((source, value),) = ref.items()
            if isinstance(value, dict):
                with self.subTest(secret=name):
                    self.assertLessEqual(set(value), set(sources[source]["properties"]))
                    self.assertLessEqual(set(sources[source].get("required", [])), set(value))

    def test_every_section_link_has_its_heading(self):
        headings = {
            re.sub(r"[^a-z0-9 _-]", "", title.replace("&lt;", "<").lower()).replace(" ", "-")
            for title in re.findall(r"^## (.+)$", PAGE, re.M)
        }
        self.assertLessEqual(set(re.findall(r"\]\(#([^)]+)\)", PAGE)), headings)


if __name__ == "__main__":
    unittest.main()
