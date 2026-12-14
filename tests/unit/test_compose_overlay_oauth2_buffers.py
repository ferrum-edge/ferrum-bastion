"""The Compose production overlay's nginx must buffer oauth2-proxy's session cookies.

oauth2-proxy (compose.production.yaml) keeps the whole session, ID, access and refresh token, in its
cookie and splits it into `_oauth2_proxy_0`, `_oauth2_proxy_1`, ... past 4 KB, so the response
headers of `/oauth2/callback` (and of `/oauth2/auth` when it refreshes a session) grow with the
tokens. With nginx's default `proxy_buffer_size` (one memory page, 4 KB) a slightly larger token,
for example a user in a handful of groups, ends in `upstream sent too big header` and a 502 right
after a successful login (issue #64). Every location that proxies oauth2-proxy sets a larger buffer,
and the Foundry server accepts the cookies back on the following requests: over HTTP/1.1 they arrive
as one `Cookie` line, which nginx's default 8 KB `large_client_header_buffers` refuse with 400.
"""

from __future__ import annotations

import re
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
NGINX = REPO / "containers" / "compose" / "config" / "nginx" / "bastion.conf"

# Enough for three 4 KB session cookies plus the CSRF cookie and the rest of the response headers.
MIN_HEADER_BUFFER = 16 * 1024


def strip_comments(text: str) -> str:
    return "\n".join(line.split("#", 1)[0] for line in text.splitlines())


def blocks(text: str, header: str) -> list[str]:
    """Bodies of every `<header> {...}` block (brace-matched; the overlay config quotes no braces)."""
    out = []
    for m in re.finditer(r"(?m)^\s*" + re.escape(header) + r"\s*\{", text):
        depth, i = 1, m.end()
        while depth:
            depth += {"{": 1, "}": -1}.get(text[i], 0)
            i += 1
        out.append(text[m.end() : i - 1])
    return out


def directives(body: str, name: str) -> list[list[str]]:
    return [d.split()[1:] for d in (s.strip() for s in body.split(";")) if d.split()[:1] == [name]]


def size(value: str) -> int:
    m = re.fullmatch(r"(\d+)([kKmM]?)", value)
    if not m:
        raise ValueError(f"not an nginx size: {value!r}")
    return int(m.group(1)) * {"": 1, "k": 1024, "m": 1024 * 1024}[m.group(2).lower()]


class Oauth2ProxyHeaderBuffers(unittest.TestCase):
    def setUp(self) -> None:
        self.conf = strip_comments(NGINX.read_text(encoding="utf-8"))

    def test_every_location_that_proxies_oauth2_proxy_has_a_large_header_buffer(self) -> None:
        locations = [
            body
            for m in re.finditer(r"(?m)^\s*(location\s+[^{]+?)\s*\{", self.conf)
            for body in blocks(self.conf, m.group(1))
            if "$oauth2_proxy_upstream" in body
        ]
        self.assertGreaterEqual(len(locations), 2, "expected `location /oauth2/` and `location = /oauth2/auth`")
        for body in locations:
            (buffer_size,) = directives(body, "proxy_buffer_size") or [None]
            self.assertIsNotNone(buffer_size, f"no proxy_buffer_size in a location proxying oauth2-proxy:\n{body}")
            self.assertGreaterEqual(size(buffer_size[0]), MIN_HEADER_BUFFER)
            # nginx refuses to start unless proxy_busy_buffers_size (default: twice the larger of
            # proxy_buffer_size and one proxy_buffers buffer) is below all buffers minus one.
            (buffers,) = directives(body, "proxy_buffers") or [None]
            self.assertIsNotNone(buffers, f"no proxy_buffers next to proxy_buffer_size:\n{body}")
            count, each = int(buffers[0]), size(buffers[1])
            self.assertLess(2 * max(size(buffer_size[0]), each), (count - 1) * each)

    def test_the_foundry_server_accepts_the_session_cookies_back(self) -> None:
        # Over HTTP/1.1 the cookies arrive as one Cookie line, which must fit one large header buffer.
        (foundry,) = [b for b in blocks(self.conf, "server") if re.search(r"server_name\s+foundry\.", b)]
        (buffers,) = directives(foundry, "large_client_header_buffers") or [None]
        self.assertIsNotNone(buffers, "no large_client_header_buffers in the Foundry server")
        self.assertGreaterEqual(int(buffers[0]), 2)
        self.assertGreaterEqual(size(buffers[1]), MIN_HEADER_BUFFER)

    def test_both_oauth2_locations_are_covered(self) -> None:
        for header in ("location /oauth2/", "location = /oauth2/auth"):
            (body,) = blocks(self.conf, header)
            self.assertIn("$oauth2_proxy_upstream", body, header)


if __name__ == "__main__":
    unittest.main()
