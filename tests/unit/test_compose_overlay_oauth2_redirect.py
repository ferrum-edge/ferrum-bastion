"""The Compose production overlay's nginx must not hand oauth2-proxy its own endpoint as the target.

oauth2-proxy (--reverse-proxy=true, compose.production.yaml) picks the post-action redirect from the
`rd` parameter, then from `X-Auth-Request-Redirect`. Foundry's Sign out and Continue with SSO open
`/oauth2/sign_out` and `/oauth2/start` without `rd` (FERRUM_AUTH_LOGOUT_URL / FERRUM_AUTH_LOGIN_URL),
so a header carrying `$request_uri` made each endpoint redirect to itself forever (issue #65). nginx
must clear the header on every location that proxies oauth2-proxy, so neither it nor a client can
set the target; `@signin` passes the original URI explicitly as `rd`.
"""

from __future__ import annotations

import re
import unittest
from pathlib import Path

import yaml

REPO = Path(__file__).resolve().parents[2]
BUNDLE = REPO / "containers" / "compose"
NGINX = BUNDLE / "config" / "nginx" / "bastion.conf"
OVERLAY = BUNDLE / "compose.production.yaml"


class ComposeLoader(yaml.SafeLoader):
    """Compose's merge tags (!reset, !override) load as their plain value."""


ComposeLoader.add_multi_constructor(
    "!",
    lambda loader, _tag, node: loader.construct_sequence(node)
    if isinstance(node, yaml.SequenceNode)
    else loader.construct_mapping(node)
    if isinstance(node, yaml.MappingNode)
    else loader.construct_scalar(node),
)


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


class Oauth2ProxyRedirectTarget(unittest.TestCase):
    def setUp(self) -> None:
        self.conf = strip_comments(NGINX.read_text(encoding="utf-8"))

    def oauth2_locations(self) -> dict[str, str]:
        found = {}
        for header in ("location /oauth2/", "location = /oauth2/auth"):
            bodies = blocks(self.conf, header)
            self.assertEqual(len(bodies), 1, f"expected one `{header}` block in {NGINX}")
            found[header] = bodies[0]
        return found

    def test_every_oauth2_location_clears_the_redirect_header(self) -> None:
        for header, body in self.oauth2_locations().items():
            values = [
                args[1:]
                for args in directives(body, "proxy_set_header")
                if args and args[0].lower() == "x-auth-request-redirect"
            ]
            self.assertEqual(values, [['""']], f"`{header}` must set X-Auth-Request-Redirect to \"\" exactly once")

    def test_request_uri_is_never_sent_as_the_redirect_target(self) -> None:
        for m in re.finditer(r"(?i)proxy_set_header\s+X-Auth-Request-Redirect\s+([^;]+);", self.conf):
            self.assertNotIn("$request_uri", m.group(1), "a self-referencing redirect target loops (#65)")

    def test_signin_passes_the_original_uri_as_rd(self) -> None:
        (signin,) = blocks(self.conf, "location @signin")
        self.assertIn("return 302 /oauth2/start?rd=$request_uri", signin)

    def test_foundry_points_at_the_endpoints_this_covers(self) -> None:
        env = yaml.load(OVERLAY.read_text(encoding="utf-8"), Loader=ComposeLoader)["services"]["foundry"]["environment"]
        # If these ever carry their own rd, the header no longer matters for them; until then it does.
        self.assertTrue(env["FERRUM_AUTH_LOGIN_URL"].startswith("/oauth2/"))
        self.assertTrue(env["FERRUM_AUTH_LOGOUT_URL"].startswith("/oauth2/"))


if __name__ == "__main__":
    unittest.main()
