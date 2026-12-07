"""Identity of a vendored upstream chart directory (ADR-0007, ADR-0012).

`tree_sha` computes the git tree object id of a directory from its bytes, the same id GitHub's
contents API and `git rev-parse <tag>:<path>` report for the upstream directory. A vendored
copy whose id equals the upstream tree at a tag is byte-for-byte that tree: same file set,
same contents, same executable bits. `UPSTREAM.md`, which Bastion adds, is left out.

`upstream_record` reads the provenance fields `scripts/vendor-upstream-charts.sh` writes into
`UPSTREAM.md`.
"""

from __future__ import annotations

import hashlib
import os
import re
import stat
from pathlib import Path

PROVENANCE = "UPSTREAM.md"
_FIELD = re.compile(r"^\| (Repository|Path|Tag|Commit) \| `?([^`|]+?)`? \|$", re.MULTILINE)


def _blob(data: bytes) -> bytes:
    return hashlib.sha1(b"blob %d\0" % len(data) + data, usedforsecurity=False).digest()


def tree_sha(path: Path, skip: frozenset[str] = frozenset({PROVENANCE})) -> str | None:
    """Git tree id of `path` without the top-level names in `skip`; None if it holds no file."""
    entries: list[tuple[bytes, bytes]] = []
    for child in path.iterdir():
        if child.name in skip:
            continue
        st = child.lstat()
        name = os.fsencode(child.name)
        if stat.S_ISLNK(st.st_mode):
            mode, sha = b"120000", _blob(os.fsencode(os.readlink(child)))
        elif stat.S_ISDIR(st.st_mode):
            sub = tree_sha(child, frozenset())
            if sub is None:  # git does not record empty directories
                continue
            mode, sha = b"40000", bytes.fromhex(sub)
        elif stat.S_ISREG(st.st_mode):
            mode = b"100755" if st.st_mode & stat.S_IXUSR else b"100644"
            sha = _blob(child.read_bytes())
        else:
            raise ValueError(f"{child}: not a file, directory or symbolic link")
        # git orders a tree's entries by name, a directory's name compared as if it ended in "/"
        entries.append((name + (b"/" if mode == b"40000" else b""), mode + b" " + name + b"\0" + sha))
    if not entries:
        return None
    body = b"".join(entry for _, entry in sorted(entries))
    return hashlib.sha1(b"tree %d\0" % len(body) + body, usedforsecurity=False).hexdigest()


def upstream_record(path: Path) -> dict[str, str]:
    """Repository, Path, Tag and Commit from `<path>/UPSTREAM.md` ({} when it is missing)."""
    try:
        text = (path / PROVENANCE).read_text(encoding="utf-8")
    except OSError:
        return {}
    return {key.lower(): value.strip() for key, value in _FIELD.findall(text)}
