"""Offline tests for tests/e2e/cli/anvil_h3_check.py, the HTTP/3 acceptance check of the CLI
Compose e2e (scenario 6). They run in `make test-unit`, so the check is covered even on hosts where
the live UDP request is skipped.

The fixtures in tests/unit/fixtures/anvil-h3/ are reduced Anvil `send --json` execution records
(field names from ferrum-anvil anvil-v1.0.0 contracts/schemas/ExecutionRecord.schema.json).
`h3-200.json` has the shape Anvil 1.0.0 wrote for a real HTTP/3 200 through Edge (issue #6); it is
the only one that must pass.

Run: python -m unittest discover -s tests/unit -p 'test_*.py'
"""

from __future__ import annotations

import copy
import importlib.util
import json
import subprocess
import sys
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
SCRIPT = REPO / "tests" / "e2e" / "cli" / "anvil_h3_check.py"
FIXTURES = Path(__file__).resolve().parent / "fixtures" / "anvil-h3"
_spec = importlib.util.spec_from_file_location("anvil_h3_check", SCRIPT)
check = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(check)


def fixture(name: str) -> dict:
    return json.loads((FIXTURES / name).read_text(encoding="utf-8"))


class AnvilH3CheckTest(unittest.TestCase):
    def test_only_a_completed_http3_200_passes(self):
        expected = {"h3-200.json": True, "h2-200.json": False, "h3-503.json": False, "no-response.json": False}
        self.assertEqual(sorted(p.name for p in FIXTURES.glob("*.json")), sorted(expected))
        for name, passed in expected.items():
            with self.subTest(fixture=name):
                self.assertEqual(check.evaluate(fixture(name))[0], passed)

    def test_the_protocol_family_is_not_the_http_version(self):
        # outcome.protocol_status.protocol is "http" for every HTTP version; the old check read it
        # and per-attempt statuses under a "response" key that attempts do not have.
        rec = fixture("h3-200.json")
        self.assertEqual(rec["outcome"]["protocol_status"]["protocol"], "http")
        self.assertNotIn("response", rec["attempts"][0])
        self.assertTrue(check.evaluate(rec)[0])

    def test_http3_200_needs_a_completed_transport_and_a_matching_attempt(self):
        rec = fixture("h3-200.json")
        for mutate in (
            lambda r: r["outcome"].update(transport="incomplete"),
            lambda r: r["attempts"][0]["connection"].update(protocol="h2"),
            lambda r: r["attempts"][0].update(response_status=503),
            lambda r: r.update(attempts=[]),
            lambda r: r["response"].update(status="200"),
        ):
            changed = copy.deepcopy(rec)
            mutate(changed)
            self.assertFalse(check.evaluate(changed)[0], changed)
        # an h3 attempt that failed and an h2 attempt that succeeded are not one successful h3 attempt
        split = copy.deepcopy(rec)
        split["attempts"] = [
            {"index": 0, "connection": {"protocol": "h3"}, "response_status": None},
            {"index": 1, "connection": {"protocol": "h2"}, "response_status": 200},
        ]
        self.assertFalse(check.evaluate(split)[0])

    def test_malformed_records_fail_without_raising(self):
        for rec in (None, [], "x", {"outcome": None, "response": [], "attempts": {"a": 1}}, {"attempts": [None, 1]}):
            with self.subTest(record=rec):
                self.assertFalse(check.evaluate(rec)[0])

    def test_command_line_exit_codes(self):
        def run(*args: str) -> int:
            return subprocess.run([sys.executable, str(SCRIPT), *args], capture_output=True, text=True, check=False).returncode

        self.assertEqual(run(str(FIXTURES / "h3-200.json")), 0)
        self.assertEqual(run(str(FIXTURES / "h2-200.json")), 1)
        self.assertEqual(run(str(FIXTURES / "missing.json")), 2)
        self.assertEqual(run(), 2)


if __name__ == "__main__":
    unittest.main()
