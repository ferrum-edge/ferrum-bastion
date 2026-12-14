"""Tests for `retry_proxies` in integrations/migration/lib/onboard_lib.py (no network, no Docker).

The migration cutover plan names the converted proxies that carry a `retry` policy, because GitForgeOps
v1.0.1 imports them in a form its own `validate` rejects (`retry.backoff: invalid type: map`).

Run: python -m unittest discover -s tests/unit -p 'test_*.py'
"""

from __future__ import annotations

import importlib.util
import sys
import tempfile
import unittest
from pathlib import Path

import yaml

REPO = Path(__file__).resolve().parents[2]
_spec = importlib.util.spec_from_file_location(
    "onboard_lib_retry", REPO / "integrations" / "migration" / "lib" / "onboard_lib.py")
ol = importlib.util.module_from_spec(_spec)
sys.modules["onboard_lib_retry"] = ol
_spec.loader.exec_module(ol)


class RetryProxiesTest(unittest.TestCase):
    def ids(self, proxies: list[dict]) -> list[str]:
        with tempfile.TemporaryDirectory() as tmp:
            res = Path(tmp) / "resources.yaml"
            res.write_text(yaml.safe_dump({"version": "1", "proxies": proxies}), encoding="utf-8")
            return ol.retry_proxies(str(res))

    def test_lists_only_proxies_with_a_retry_policy(self) -> None:
        # Shape of ferrum-migration 1.0.1's Kong example (tests/fixtures/kong/kong.yaml, kong-orders-api).
        got = self.ids([
            {"id": "kong-orders-api", "listen_path": "/orders",
             "retry": {"max_retries": 3, "retry_on_connect_failure": True, "retryable_status_codes": [502]}},
            {"id": "kong-catalog-public", "listen_path": "/catalog"},
            {"id": "kong-legacy-root", "listen_path": "/", "retry": None},
        ])
        self.assertEqual(got, ["kong-orders-api"])

    def test_empty_retry_mapping_is_detected(self) -> None:
        got = self.ids([
            {"id": "default-retry", "listen_path": "/default", "retry": {}},
            {"id": "no-retry", "listen_path": "/plain", "retry": None},
        ])
        self.assertEqual(got, ["default-retry"])

    def test_no_proxies(self) -> None:
        self.assertEqual(self.ids([]), [])


if __name__ == "__main__":
    unittest.main()
