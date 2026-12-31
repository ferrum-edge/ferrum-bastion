"""Tests for terraform/modules/azure/edge-vmss-fleet/files/ferrum-edge-azure-secrets.py (no network, no root).

The unit fetches the secrets of Ferrum Edge from Key Vault at every boot of a fleet instance and writes
them where Edge reads them. IMDS and Key Vault are answered by a function here.

Run: python -m unittest discover -s tests/unit -p 'test_*.py'
"""

from __future__ import annotations

import contextlib
import importlib.util
import io
import json
import os
import stat
import tempfile
import types
import unittest
import urllib.error
import urllib.parse
from pathlib import Path
from unittest import mock

REPO = Path(__file__).resolve().parents[2]
_spec = importlib.util.spec_from_file_location(
    "ferrum_edge_azure_secrets",
    REPO / "terraform" / "modules" / "azure" / "edge-vmss-fleet" / "files" / "ferrum-edge-azure-secrets.py")
fetcher = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(fetcher)

VAULT = "https://kv.vault.azure.net/secrets"
JWT, HMAC = "FERRUM_ADMIN_JWT_SECRET", "FERRUM_BASIC_AUTH_HMAC_SECRET"
VALUE = "jwt-value-never-shown\n"


class Clock:
    """The `time` module of the unit: sleeping only advances it."""

    def __init__(self) -> None:
        self.now, self.pauses = 0.0, []

    def monotonic(self) -> float:
        return self.now

    def sleep(self, seconds: float) -> None:
        self.pauses.append(seconds)
        self.now += seconds


class AzureSecretsTest(unittest.TestCase):
    def setUp(self) -> None:
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.dir = Path(temporary.name)
        self.out = self.dir / "ferrum-secrets"
        self.clock = Clock()
        self.requests: list[tuple[str, dict]] = []
        self.answers: dict[str, list] = {}

    def answer(self, request, timeout: float):
        """One response per request: the next answer for the URL's path; the last one repeats."""
        url = urllib.parse.urlsplit(request.full_url)
        self.requests.append((request.full_url, dict(request.header_items())))
        if url.hostname == "169.254.169.254":
            body = {"access_token": "imds-token"}
        else:
            queue = self.answers[f"{url.scheme}://{url.netloc}{url.path}"]
            body = queue.pop(0) if len(queue) > 1 else queue[0]
        if isinstance(body, int):
            raise urllib.error.HTTPError(request.full_url, body, "refused", {}, None)
        return contextlib.closing(io.BytesIO(json.dumps(body).encode()))

    def fetch(self, secrets: dict[str, str]) -> tuple[int, str]:
        """Run the unit; returns its exit status and what it logged."""
        config = self.dir / "azure-secrets.json"
        config.write_text(json.dumps({
            "identity_client_id": "client-1", "output_dir": str(self.out),
            "secrets": [{"env": env, "url": url} for env, url in secrets.items()]}), encoding="utf-8")
        log = io.StringIO()
        group = types.SimpleNamespace(gr_gid=os.getgid())
        with (mock.patch.object(fetcher, "CONFIG_PATH", str(config)), mock.patch.object(fetcher, "time", self.clock),
              mock.patch.object(fetcher.grp, "getgrnam", return_value=group),
              mock.patch.object(fetcher.os, "chown"), mock.patch.object(fetcher.os, "fchown"),
              mock.patch.object(fetcher.urllib.request, "urlopen", self.answer), contextlib.redirect_stdout(log)):
            status = fetcher.main()
        return status, log.getvalue()

    def test_a_secret_is_written_as_it_is_and_only_its_name_is_logged(self) -> None:
        self.answers = {f"{VAULT}/jwt": [{"value": VALUE}]}
        status, log = self.fetch({JWT: f"{VAULT}/jwt"})
        self.assertEqual(status, 0, log)
        path = self.out / JWT
        self.assertEqual(path.read_text(encoding="utf-8"), VALUE)
        self.assertEqual(stat.S_IMODE(path.stat().st_mode), 0o440)
        self.assertEqual(stat.S_IMODE(self.out.stat().st_mode), 0o750)
        self.assertEqual(os.listdir(self.out), [JWT])
        self.assertIn(JWT, log)
        self.assertNotIn(VALUE.strip(), log)
        self.assertNotIn("imds-token", log)
        (imds, imds_headers), (vault, vault_headers) = self.requests
        self.assertEqual(imds_headers, {"Metadata": "true"})
        self.assertEqual(urllib.parse.parse_qs(urllib.parse.urlsplit(imds).query)["client_id"], ["client-1"])
        self.assertEqual(vault, f"{VAULT}/jwt?api-version=7.4")
        self.assertEqual(vault_headers, {"Authorization": "Bearer imds-token"})

    def test_a_refused_secret_is_retried_without_the_ones_already_written(self) -> None:
        # The role assignment of the second secret has not propagated yet.
        self.answers = {f"{VAULT}/jwt": [{"value": VALUE}], f"{VAULT}/hmac": [403, 403, {"value": "hmac"}]}
        status, log = self.fetch({HMAC: f"{VAULT}/hmac", JWT: f"{VAULT}/jwt"})
        self.assertEqual(status, 0, log)
        self.assertEqual((self.out / HMAC).read_text(encoding="utf-8"), "hmac")
        paths = [urllib.parse.urlsplit(url).path for url, _ in self.requests if url.startswith(VAULT)]
        self.assertEqual(paths.count("/secrets/hmac"), 3)
        self.assertEqual(paths.count("/secrets/jwt"), 1)
        self.assertEqual(self.clock.pauses, [2, 4])
        self.assertIn(f"HTTP 403 while resolving {HMAC}", log)

    def test_a_secret_that_stays_refused_fails_the_unit_at_the_deadline(self) -> None:
        # Edge requires the unit: a success without the secret would start the gateway without it.
        self.answers = {f"{VAULT}/jwt": [403]}
        status, log = self.fetch({JWT: f"{VAULT}/jwt"})
        self.assertEqual(status, 1)
        self.assertIn(f"giving up; unresolved: {JWT}", log)
        self.assertFalse((self.out / JWT).exists())
        self.assertGreaterEqual(self.clock.now, fetcher.DEADLINE_SECONDS)
        self.assertLess(self.clock.now, fetcher.DEADLINE_SECONDS + 60)
        self.assertEqual(max(self.clock.pauses), 30)

    def test_the_token_is_never_sent_without_tls(self) -> None:
        self.answers = {"http://kv.vault.azure.net/secrets/jwt": [{"value": VALUE}]}
        status, _ = self.fetch({JWT: "http://kv.vault.azure.net/secrets/jwt"})
        self.assertEqual(status, 1)
        self.assertEqual(self.clock.pauses, [])
        self.assertFalse([headers for _, headers in self.requests if "Authorization" in headers])

    def test_a_value_that_edge_cannot_read_fails_at_once_and_is_not_written(self) -> None:
        limit = 65536  # what Edge reads of a _FILE source at most
        for value in ("nul\0byte", "x" * (limit + 1), "\u00e9" * (limit // 2 + 1)):
            with self.subTest(size=len(value)):
                self.answers = {f"{VAULT}/jwt": [{"value": value}]}
                status, log = self.fetch({JWT: f"{VAULT}/jwt"})
                self.assertEqual(status, 1)
                self.assertEqual(self.clock.pauses, [])
                self.assertEqual(os.listdir(self.out), [])
                self.assertNotIn(value[:8], log)
        self.answers = {f"{VAULT}/jwt": [{"value": "x" * limit}]}
        self.assertEqual(self.fetch({JWT: f"{VAULT}/jwt"})[0], 0)

    def test_a_link_left_at_the_temporary_name_is_not_followed(self) -> None:
        victim = self.dir / "victim"
        victim.write_text("unchanged", encoding="utf-8")
        self.out.mkdir()
        (self.out / f"{JWT}.tmp").symlink_to(victim)
        self.answers = {f"{VAULT}/jwt": [{"value": VALUE}]}
        self.assertEqual(self.fetch({JWT: f"{VAULT}/jwt"})[0], 0)
        self.assertEqual(victim.read_text(encoding="utf-8"), "unchanged")
        self.assertFalse((self.out / JWT).is_symlink())
        self.assertEqual((self.out / JWT).read_text(encoding="utf-8"), VALUE)


if __name__ == "__main__":
    unittest.main()
