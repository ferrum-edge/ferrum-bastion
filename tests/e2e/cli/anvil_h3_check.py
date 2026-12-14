#!/usr/bin/env python3
"""Decide whether an Anvil `send --json` execution record shows a completed HTTP/3 200.

Used by tests/e2e/cli/compose.sh (scenario 6) and tested offline against reduced records in
tests/unit/fixtures/anvil-h3/ (tests/unit/test_anvil_h3_check.py), so the check is exercised even
on hosts where the live UDP request is skipped.

Fields read (ExecutionRecord, ferrum-anvil anvil-v1.0.0 contracts/schemas/ExecutionRecord.schema.json):
- `outcome.transport`: `completed` when the exchange completed at the transport level;
- `response.http_version` / `response.status`: the final response (`"HTTP/3"`, `200`);
- `attempts[].connection.protocol` / `attempts[].response_status`: the negotiated protocol
  (`h3`) and the status of each attempt.
`outcome.protocol_status.protocol` names the protocol family (`http`, `grpc`, ...), not the HTTP
version, so it is not used.

Usage: anvil_h3_check.py RECORD.json   (exit 0: HTTP/3 200; 1: not; 2: unreadable record)
"""

from __future__ import annotations

import json
import sys
from typing import Any


def _dict(value: Any) -> dict:
    return value if isinstance(value, dict) else {}


def evaluate(record: Any) -> tuple[bool, str]:
    """Return (passed, one-line summary) for an Anvil execution record."""
    rec = _dict(record)
    transport = _dict(rec.get("outcome")).get("transport")
    response = _dict(rec.get("response"))
    version = response.get("http_version")
    status = response.get("status")
    attempts = rec.get("attempts") if isinstance(rec.get("attempts"), list) else []
    h3_200 = any(
        _dict(_dict(a).get("connection")).get("protocol") == "h3" and _dict(a).get("response_status") == 200
        for a in attempts
    )
    summary = (
        f"transport: {transport} | response: {version} {status} | "
        f"attempts: {[(_dict(_dict(a).get('connection')).get('protocol'), _dict(a).get('response_status')) for a in attempts]}"
    )
    passed = (
        transport == "completed"
        and version == "HTTP/3"
        and type(status) is int
        and status == 200
        and h3_200
    )
    return passed, summary


def main(argv: list[str]) -> int:
    if len(argv) != 2:
        print("usage: anvil_h3_check.py RECORD.json", file=sys.stderr)
        return 2
    try:
        with open(argv[1], encoding="utf-8") as f:
            record = json.load(f)
    except (OSError, ValueError) as exc:
        print(f"cannot read Anvil record {argv[1]}: {exc}", file=sys.stderr)
        return 2
    passed, summary = evaluate(record)
    print(summary)
    return 0 if passed else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv))
