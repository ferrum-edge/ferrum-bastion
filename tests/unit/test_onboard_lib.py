"""Tests for integrations/migration/lib/onboard_lib.py (no network, no Docker).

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

REPO = Path(__file__).resolve().parents[2]
_spec = importlib.util.spec_from_file_location("onboard_lib", REPO / "integrations" / "migration" / "lib" / "onboard_lib.py")
ol = importlib.util.module_from_spec(_spec)
sys.modules["onboard_lib"] = ol
_spec.loader.exec_module(ol)

# What ferrum-migrate 1.0.1 writes for HTTPS-only routes whose source names no certificate.
HTTPS_ONLY = """FERRUM_MODE=file
FERRUM_PROXY_HTTP_PORT=0
FERRUM_PROXY_HTTPS_PORT=8443
# REQUIRED for HTTPS: set the frontend certificate and key.
# FERRUM_FRONTEND_TLS_CERT_PATH=/etc/ferrum/tls/server.crt
# FERRUM_FRONTEND_TLS_KEY_PATH=/etc/ferrum/tls/server.key
"""


def listeners(text: str) -> dict:
    return ol.listeners(dict(ol.parse_conf(text)))


class EvaluationConfTest(unittest.TestCase):
    def test_https_only_routes_without_certificate_get_evaluation_paths(self) -> None:
        self.assertFalse(listeners(HTTPS_ONLY)["https_enabled"])  # what onboard.sh used to run
        text, added = ol.evaluation_conf(HTTPS_ONLY, "https")
        self.assertTrue(added)
        self.assertTrue(text.startswith(HTTPS_ONLY))
        got = listeners(text)
        self.assertTrue(got["https_enabled"])
        self.assertFalse(got["http_enabled"])
        self.assertEqual(got["cert_path"], ol.EVAL_CERT_PATH)
        self.assertEqual(got["key_path"], ol.EVAL_KEY_PATH)

    def test_source_certificate_paths_are_kept(self) -> None:
        conf = HTTPS_ONLY + "FERRUM_FRONTEND_TLS_CERT_PATH=/s/c.crt\nFERRUM_FRONTEND_TLS_KEY_PATH=/s/c.key\n"
        self.assertEqual(ol.evaluation_conf(conf, "https"), (conf, False))

    def test_other_protocols_and_disabled_https_are_unchanged(self) -> None:
        for protocols in ("http", "both", ""):
            self.assertEqual(ol.evaluation_conf(HTTPS_ONLY, protocols), (HTTPS_ONLY, False))
        no_https = HTTPS_ONLY.replace("FERRUM_PROXY_HTTPS_PORT=8443", "FERRUM_PROXY_HTTPS_PORT=0")
        self.assertEqual(ol.evaluation_conf(no_https, "https"), (no_https, False))

    def test_half_a_certificate_pair_is_refused(self) -> None:
        with self.assertRaises(ol.Refused):
            ol.evaluation_conf(HTTPS_ONLY + "FERRUM_FRONTEND_TLS_CERT_PATH=/s/c.crt\n", "https")

    def test_write_evaluation_conf_reads_the_report_summary(self) -> None:
        with tempfile.TemporaryDirectory() as d:
            conf, report, out = Path(d, "ferrum.conf"), Path(d, "report.json"), Path(d, "eval.conf")
            conf.write_text(HTTPS_ONLY, encoding="utf-8")
            report.write_text(json.dumps({"summary": {"frontend_protocols": "https"}}), encoding="utf-8")
            with contextlib.redirect_stdout(io.StringIO()) as printed:
                ol.write_evaluation_conf(str(conf), str(report), str(out))
            self.assertEqual(printed.getvalue(), "evaluation_tls_paths=added\n")
            self.assertTrue(listeners(out.read_text(encoding="utf-8"))["https_enabled"])
            self.assertEqual(conf.read_text(encoding="utf-8"), HTTPS_ONLY)


def write_stack(directory: str, *options: str) -> str:
    conf, stack = Path(directory, "ferrum.conf"), Path(directory, "ferrum-stack.yaml")
    conf.write_text("FERRUM_MODE=file\nFERRUM_PROXY_HTTPS_PORT=8443\n", encoding="utf-8")
    ol.write_stack([str(stack), "shop-mig-eval", "local", str(conf), "kong", "18080", "18443", "https", *options])
    return stack.read_text(encoding="utf-8")


class StackTest(unittest.TestCase):
    def test_the_evaluation_certificate_uses_only_fields_bastion_reads(self) -> None:
        with tempfile.TemporaryDirectory() as d:
            edge = ol.yaml.safe_load(write_stack(d))["spec"]["products"]["edge"]
        self.assertEqual(edge["frontendTls"], {
            "mode": "existing", "certFile": "tls/eval.crt", "keyFile": {"file": "tls/eval.key"}})

    def test_a_disabled_http_listener_is_not_expressible_however_zero_is_written(self) -> None:
        for port, enabled in (("0", False), ("00", False), ("08000", True)):
            with self.subTest(port=port):
                conf = {"FERRUM_PROXY_HTTP_PORT": port}
                self.assertEqual(ol.listeners(conf)["http_enabled"], enabled)
                ok, reasons, _ = ol.stack_expressible(conf)
                self.assertEqual(ok, enabled)
                self.assertEqual([r.split("=")[0] for r in reasons], [] if enabled else ["FERRUM_PROXY_HTTP_PORT"])

    def test_only_settings_a_compose_target_applies_are_expressible(self) -> None:
        applied = {"FERRUM_MODE": "file", "FERRUM_LOG_LEVEL": "info", "FERRUM_ADMIN_BIND_ADDRESS": "127.0.0.1",
                   "FERRUM_PROXY_HTTPS_PORT": "8443", "FERRUM_FRONTEND_TLS_CERT_PATH": "/s/c.crt"}
        self.assertEqual(ol.stack_expressible(applied), (True, [], {}))
        for key, value in {"FERRUM_TRUSTED_PROXIES": "192.0.2.0/24", "FERRUM_REAL_IP_HEADER": "x-client-value",
                           "FERRUM_ADMIN_BIND_ADDRESS": "192.0.2.1", "FERRUM_LOG_LEVEL": "loud"}.items():
            with self.subTest(key=key):
                ok, reasons, _ = ol.stack_expressible({**applied, key: value})
                self.assertFalse(ok)
                self.assertEqual(len(reasons), 1)
                self.assertTrue(reasons[0].startswith(key + " "), reasons)
                self.assertNotIn(value, reasons[0])


if __name__ == "__main__":
    unittest.main()
