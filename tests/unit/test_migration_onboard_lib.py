"""Tests for the Anvil acceptance helpers of integrations/migration/lib/onboard_lib.py (no network, no Docker).

Step 6 of integrations/migration/onboard.sh sends the routes of a generated OpenAPI suite through Anvil
and probes every other route with curl. These tests pin which routes the suite may carry and how Anvil
results are matched back to routes.

Run: python -m unittest discover -s tests/unit -p 'test_*.py'
"""

from __future__ import annotations

import contextlib
import importlib.util
import io
import json
import sys
import tempfile
import unittest
from pathlib import Path

import yaml

REPO = Path(__file__).resolve().parents[2]
_spec = importlib.util.spec_from_file_location(
    "onboard_lib", REPO / "integrations" / "migration" / "lib" / "onboard_lib.py")
ol = importlib.util.module_from_spec(_spec)
sys.modules["onboard_lib"] = ol
_spec.loader.exec_module(ol)


def proxy(pid: str, listen_path: str | None, hosts: list[str], status: str = "migrated") -> dict:
    p = {"id": pid, "name": pid, "hosts": hosts, "labels": {"ferrum-migration/status": status}}
    if listen_path is not None:
        p["listen_path"] = listen_path
    return p


class AnvilSuiteTest(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.dir = Path(self.tmp.name)

    def tearDown(self) -> None:
        self.tmp.cleanup()

    def suite(self, proxies: list[dict]) -> tuple[dict, list[str]]:
        res = self.dir / "resources.yaml"
        res.write_text(yaml.safe_dump({"version": "1", "proxies": proxies}), encoding="utf-8")
        out, ids = self.dir / "suite.yaml", self.dir / "suite.ids"
        ol.openapi(str(res), str(out), str(ids))
        doc = yaml.safe_load(out.read_text(encoding="utf-8"))
        return doc, ids.read_text(encoding="utf-8").splitlines()

    def test_shared_path_on_two_hosts_is_left_to_per_route_probes(self) -> None:
        # Issue #40: blue and green both route /orders/ (and their exact guards /orders) by host.
        doc, ids = self.suite([
            proxy("blue-orders", "/orders/", ["blue.example.test"]),
            proxy("green-orders", "/orders/", ["green.example.test"]),
            proxy("blue-orders-bare", "=/orders", ["blue.example.test"], "exact-guard"),
            proxy("green-orders-bare", "=/orders", ["green.example.test"], "exact-guard"),
            proxy("pay", "/pay/", ["pay.example.test"]),
        ])
        self.assertEqual(ids, ["pay"])
        self.assertEqual(list(doc["paths"]), ["/pay/"])
        op = doc["paths"]["/pay/"]["get"]
        self.assertTrue(op["summary"].startswith("pay ("))
        self.assertEqual(op["parameters"][0]["example"], "pay.example.test")
        self.assertNotIn("also:", json.dumps(doc))

    def test_refused_placeholders_are_left_to_per_route_probes(self) -> None:
        # Issue #41: a refused placeholder must answer exactly 503, which the non-5xx suite cannot check.
        doc, ids = self.suite([
            proxy("api", "/api/", ["a.example.com"]),
            proxy("api-refused", "/admin/", ["a.example.com"], "refused"),
        ])
        self.assertEqual(ids, ["api"])
        self.assertEqual(list(doc["paths"]), ["/api/"])

    def test_only_placeholders_give_an_empty_suite(self) -> None:
        doc, ids = self.suite([proxy("api-refused", "/api/", ["a.example.com"], "refused")])
        self.assertEqual(ids, [])
        self.assertEqual(doc["paths"], {})

    def test_skipped_routes_neither_join_nor_collide(self) -> None:
        doc, ids = self.suite([
            proxy("regex", "~^/x", ["a.example.com"]),
            proxy("plain", "/x/", ["a.example.com"]),
        ])
        self.assertEqual(ids, ["plain"])
        self.assertEqual(list(doc["paths"]), ["/x/"])


class AnvilResultsTest(unittest.TestCase):
    def results(self, steps: list[dict], ids: list[str]) -> dict[str, str]:
        with tempfile.TemporaryDirectory() as tmp:
            rep, idf = Path(tmp) / "report.json", Path(tmp) / "suite.ids"
            rep.write_text(json.dumps({"iterations": [{"steps": steps}]}), encoding="utf-8")
            idf.write_text("".join(i + "\n" for i in ids), encoding="utf-8")
            buf = io.StringIO()
            with contextlib.redirect_stdout(buf):
                ol.anvil_results(str(rep), str(idf))
        return dict(line.split("\t") for line in buf.getvalue().splitlines())

    def test_route_without_a_step_has_no_result(self) -> None:
        got = self.results([{"name": "blue (migrated, prefix /orders/)", "http_status": 200}],
                           ["blue", "green"])
        self.assertEqual(got, {"blue": "200", "green": "-"})

    def test_steps_match_by_id_not_by_prefix(self) -> None:
        got = self.results([{"name": "orders-bare (exact-guard, exact =/orders)", "http_status": 404}],
                           ["orders", "orders-bare"])
        self.assertEqual(got, {"orders": "-", "orders-bare": "404"})

    def test_a_failing_repeat_wins_and_missing_status_is_000(self) -> None:
        got = self.results([
            {"name": "a (migrated, prefix /a/)", "http_status": 200},
            {"name": "a (migrated, prefix /a/)", "http_status": 502},
            {"name": "b (migrated, prefix /b/)", "http_status": None},
        ], ["a", "b"])
        self.assertEqual(got, {"a": "502", "b": "000"})


if __name__ == "__main__":
    unittest.main()
