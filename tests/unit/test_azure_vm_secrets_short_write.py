"""ferrum-edge-azure-secrets.py stores a whole value or none (no network, no root).

Run: python -m unittest discover -s tests/unit -p 'test_*.py'
"""

from __future__ import annotations

import importlib.util
import os
import tempfile
import unittest
from pathlib import Path
from unittest import mock

REPO = Path(__file__).resolve().parents[2]
_spec = importlib.util.spec_from_file_location(
    "ferrum_edge_azure_secrets_writer",
    REPO / "terraform" / "modules" / "azure" / "edge-vmss-fleet" / "files" / "ferrum-edge-azure-secrets.py")
fetcher = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(fetcher)

NAME = "FERRUM_ADMIN_JWT_SECRET"


class ShortWriteTest(unittest.TestCase):
    def setUp(self) -> None:
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.dir = Path(temporary.name)

    def write(self, accepted: int) -> None:
        """Store a value where each write accepts at most `accepted` bytes."""
        real = os.write
        with (mock.patch.object(fetcher.os, "fchown"),
              mock.patch.object(fetcher.os, "write", lambda fd, data: real(fd, bytes(data)[:accepted]))):
            fetcher.write_secret(str(self.dir), NAME, "s\u00e9cret", os.getgid())

    def test_a_value_is_written_to_its_end(self) -> None:
        self.write(accepted=2)
        self.assertEqual((self.dir / NAME).read_text(encoding="utf-8"), "s\u00e9cret")

    def test_a_write_without_progress_keeps_the_earlier_value(self) -> None:
        (self.dir / NAME).write_text("earlier", encoding="utf-8")
        with self.assertRaisesRegex(OSError, NAME):
            self.write(accepted=0)
        self.assertEqual((self.dir / NAME).read_text(encoding="utf-8"), "earlier")


if __name__ == "__main__":
    unittest.main()
