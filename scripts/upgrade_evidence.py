"""Recorded evidence for an in-place suite upgrade (ADR-0012).

A suite may list an older suite in `upgradeFrom` only with an `upgradeEvidence` entry that names a
dated record under docs/qualification/. The record must hold a section for exactly that move, with
the outcome of both halves of the rehearsal: the upgrade, and the recovery from the backup taken
before it. scripts/suite-release.py (allow-upgrade, promote) and scripts/verify-catalog.py use the
same check, so neither the tool nor a hand edit can advertise an upgrade nobody ran.

The section, anywhere in the record, exactly once (HTML comments and fenced blocks do not count):

    ## Suite upgrade 2026.12.0 to 2027.01.0

    - Commit: `<40 hex digits: the Bastion commit that ran it>`
    - Target: kubernetes (kind v1.36.1, one node)
    - Lock before: `sha256:<64 hex digits>`
    - Lock after: `sha256:<64 hex digits>`
    - Upgrade: pass
    - Recovery: pass
"""

from __future__ import annotations

import re
from pathlib import Path

RECORD = re.compile(r"^docs/qualification/\d{4}-\d{2}-\d{2}-[a-z0-9][a-z0-9.-]*\.md$")
# HTML comments and fenced code blocks: not part of what the record states.
INACTIVE = re.compile(r"(?ms)<!--.*?(?:-->|\Z)|^ {0,3}(`{3,}|~{3,})[^\n]*(?:\n.*?)??(?:\n {0,3}\1[`~]*[ \t]*$|\Z)")
FACTS = {
    "Commit": re.compile(r"^`?[0-9a-f]{40}`?$"),
    "Target": re.compile(r"^(compose|kubernetes|vm)\b"),
    "Lock before": re.compile(r"^`?sha256:[0-9a-f]{64}`?$"),
    "Lock after": re.compile(r"^`?sha256:[0-9a-f]{64}`?$"),
    "Upgrade": re.compile(r"^pass$"),
    "Recovery": re.compile(r"^pass$"),
}


def problem(root: Path, record: str, from_id: str, to_id: str) -> str | None:
    """Why `record` does not prove an upgrade of `from_id` to `to_id`, or None when it does."""
    if not RECORD.match(str(record)):
        return f"{record} is not a dated record (docs/qualification/YYYY-MM-DD-<name>.md)"
    path = root / record
    if path.is_symlink() or not path.is_file():
        return f"{record} does not exist"
    heading = f"## Suite upgrade {from_id} to {to_id}"
    text = INACTIVE.sub("", path.read_text(encoding="utf-8"))
    move = rf"(?m)^ {{0,3}}#+[ \t]+Suite upgrade {re.escape(from_id)} to {re.escape(to_id)}(?!\d).*$"
    headings = [m.rstrip() for m in re.findall(move, text)]
    if heading not in headings:
        return f"{record} has no section '{heading}'"
    if len(headings) != 1:
        return f"{record} has {len(headings)} headings for {from_id} to {to_id}: keep one section with the final outcome"
    section = next(s for s in re.split(r"(?m)^(?=## )", text) if s.splitlines()[:1] and s.splitlines()[0].rstrip() == heading)
    facts: dict[str, list[str]] = {}
    for name, value in re.findall(r"(?m)^- ([A-Z][a-z]+(?: [a-z]+)?): +(.*?) *$", section):
        facts.setdefault(name, []).append(value)
    for name, pattern in FACTS.items():
        values = facts.get(name) or []
        if len(values) != 1 or not pattern.match(values[0]):
            return f"{record}, '{heading}': '- {name}: ...' must appear once and match {pattern.pattern}"
    if facts["Lock before"][0].strip("`") == facts["Lock after"][0].strip("`"):
        return f"{record}, '{heading}': the lock did not change"
    return None


def suite_problems(root: Path, suite: dict) -> list[str]:
    """Every upgradeFrom entry of a parsed suite document that lacks valid recorded evidence."""
    to_id = str((suite.get("metadata") or {}).get("id"))
    spec = suite.get("spec") or {}
    listed = [str(s) for s in spec.get("upgradeFrom") or []]
    evidence = spec.get("upgradeEvidence") or {}
    if not isinstance(evidence, dict):
        return ["upgradeEvidence must map each upgradeFrom suite to its record"]
    out = []
    for from_id in listed:
        record = evidence.get(from_id)
        why = problem(root, record, from_id, to_id) if record else "upgradeEvidence names no record for it"
        if why:
            out.append(f"upgradeFrom {from_id}: {why}")
    out += [f"upgradeEvidence {k}: not in upgradeFrom" for k in evidence if str(k) not in listed]
    return out
