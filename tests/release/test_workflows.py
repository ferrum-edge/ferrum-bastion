"""A release rehearsal must be unable to sign or to create a release."""

from __future__ import annotations

import unittest

import yaml

from support import ROOT


def workflow(name: str) -> dict:
    doc = yaml.safe_load((ROOT / ".github/workflows" / name).read_text(encoding="utf-8"))
    doc["on"] = doc.pop(True)  # YAML 1.1 reads the key `on` as a boolean
    return doc


class WorkflowTest(unittest.TestCase):
    def test_rehearsal_and_build_hold_only_a_read_token(self) -> None:
        for name in ("release-rehearsal.yml", "release-build.yml", "ci.yml"):
            doc = workflow(name)
            self.assertEqual(doc["permissions"], {"contents": "read"}, name)
            for job, spec in doc["jobs"].items():
                self.assertNotIn("permissions", spec, f"{name}: {job}")
                self.assertNotIn("secrets", spec, f"{name}: {job}")

    def test_rehearsal_runs_the_release_build_and_nothing_that_signs(self) -> None:
        doc = workflow("release-rehearsal.yml")
        self.assertEqual(list(doc["on"]), ["workflow_dispatch"])
        called = {spec["uses"] for spec in doc["jobs"].values() if "uses" in spec}
        self.assertEqual(called, {"./.github/workflows/release-build.yml"})
        self.assertEqual(workflow("release.yml")["jobs"]["release-build"]["uses"], *called)
        self.assertEqual(list(workflow("release-build.yml")["on"]), ["workflow_call"])

    def test_both_check_the_changelog_section(self) -> None:
        for name, job in (("release.yml", "validate"), ("release-rehearsal.yml", "version")):
            runs = " ".join(step.get("run", "") for step in workflow(name)["jobs"][job]["steps"])
            self.assertIn('release.py changelog "$version"', runs)

    def test_only_a_tag_signs_and_drafts(self) -> None:
        doc = workflow("release.yml")
        self.assertEqual(list(doc["on"]), ["push"])
        self.assertEqual(list(doc["on"]["push"]), ["tags"])
        granted = {job: spec["permissions"] for job, spec in doc["jobs"].items() if "permissions" in spec}
        self.assertEqual(
            granted,
            {
                "sign": {"id-token": "write", "attestations": "write"},
                "draft-release": {"contents": "write", "attestations": "read"},
            },
        )


if __name__ == "__main__":
    unittest.main()
