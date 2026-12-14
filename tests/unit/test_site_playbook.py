"""Invariants of ansible/playbooks/site.yml, the playbook `ferrum-bastion deploy` runs for VM targets.

Edge restarts on a changed setting, secret, unit or binary (role handlers). Without `serial`, every
host of a target converges in parallel and restarts in the same handler flush, taking all of the
target's gateways offline at once (issue #43). The Edge plays must roll in batches, stop at the
first failed host, and rely on the role's /health ready wait as the per-host gate.
"""

from __future__ import annotations

import unittest
from pathlib import Path

import yaml

REPO = Path(__file__).resolve().parents[2]
SITE = REPO / "ansible" / "playbooks" / "site.yml"
ROLE_TASKS = REPO / "ansible" / "roles" / "ferrum_edge" / "tasks" / "main.yml"


def edge_plays() -> list[dict]:
    plays = yaml.safe_load(SITE.read_text(encoding="utf-8"))
    return [
        p
        for p in plays
        if any(r == "ferrum_edge" or (isinstance(r, dict) and r.get("role") == "ferrum_edge") for r in p.get("roles", []))
    ]


class SitePlaybookRollsEdge(unittest.TestCase):
    def test_edge_plays_are_found(self) -> None:
        hosts = sorted(p["hosts"] for p in edge_plays())
        self.assertEqual(hosts, ["ferrum_cp", "ferrum_edge:ferrum_dp:!ferrum_cp"])

    def test_edge_plays_roll_one_host_at_a_time_by_default(self) -> None:
        for play in edge_plays():
            with self.subTest(play=play["name"]):
                self.assertEqual(play.get("serial"), "{{ bastion_deploy_serial | default(1) }}")
                self.assertEqual(play.get("max_fail_percentage"), 0)

    def test_role_waits_for_ready_after_restarting(self) -> None:
        # The per-host health gate of a batch: handlers flush, then the role waits for /health ready.
        tasks = yaml.safe_load(ROLE_TASKS.read_text(encoding="utf-8"))
        names = [t.get("name", "") for t in tasks]
        flush = next(i for i, t in enumerate(tasks) if t.get("ansible.builtin.meta") == "flush_handlers")
        ready = names.index("Wait until Ferrum Edge reports ready")
        self.assertLess(flush, ready)


if __name__ == "__main__":
    unittest.main()
