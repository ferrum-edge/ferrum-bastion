"""Test doubles for tests/integration/foundry-oidc/run.sh (standard library only).

  stub.py issuer <issuer url> <port> <tls cert> <tls key> <signing key, PKCS#1 DER> <claims json>
      Minimal OIDC provider: discovery, JWKS, an authorization endpoint that approves at once,
      a token endpoint issuing RS256 ID tokens (PKCE checked) and refresh tokens, and userinfo.
      POST /it/disable disables the user (refresh grants are refused from then on, as an identity
      provider does for a disabled user); GET /it/stats counts refresh grants. Test only.
  stub.py upstream <port> [bind address]
      Stands in for Foundry: answers every request with the request headers as JSON.
  stub.py signin <proxy port> <issuer port> <ca file> <expect json> [options json]
      Drives the browser sign-in through oauth2-proxy, then checks the identity headers that
      reached the upstream. Exit 0 when they match. Options: "host" signs in over HTTPS to that
      server name on the proxy port (the Compose overlay's nginx); "refreshWait" (seconds, longer
      than the cookie refresh period) then checks that the session is refreshed and its new cookie
      reaches the browser, disables the user at the issuer, and checks that the session ends at
      the next refresh with status "deniedStatus" (default 401) and its cookie cleared; "split"
      requires the session cookie to be split into several cookies.
"""

import base64
import hashlib
import http.client
import http.server
import json
import os
import ssl
import sys
import time
import urllib.parse

CLIENT_ID = "foundry-it"


def b64u(data):
    return base64.urlsafe_b64encode(data).rstrip(b"=").decode()


def der_ints(der):
    """Top-level INTEGERs of a DER SEQUENCE (enough for a PKCS#1 RSAPrivateKey)."""

    def read(buf, i):
        tag = buf[i]
        n = buf[i + 1]
        i += 2
        if n & 0x80:
            k = n & 0x7F
            n = int.from_bytes(buf[i : i + k], "big")
            i += k
        return tag, buf[i : i + n], i + n

    tag, body, _ = read(der, 0)
    assert tag == 0x30
    out, i = [], 0
    while i < len(body):
        tag, value, i = read(body, i)
        assert tag == 0x02
        out.append(int.from_bytes(value, "big"))
    return out


def issuer(url, port, cert, key, signing_key, claims_json):
    _, n, e, d = der_ints(open(signing_key, "rb").read())[:4]
    size = (n.bit_length() + 7) // 8
    jwk = {"kty": "RSA", "alg": "RS256", "use": "sig", "kid": "it",
           "n": b64u(n.to_bytes(size, "big")), "e": b64u(e.to_bytes(3, "big"))}
    extra = json.loads(claims_json)
    codes = {}
    refresh_tokens = set()
    state = {"disabled": False, "refresh_ok": 0, "refresh_refused": 0}

    def sign(claims):
        signing_input = (b64u(json.dumps({"alg": "RS256", "typ": "JWT", "kid": "it"}).encode())
                         + "." + b64u(json.dumps(claims).encode()))
        # RSASSA-PKCS1-v1_5 with SHA-256 (RFC 8017 9.2).
        digest_info = bytes.fromhex("3031300d060960864801650304020105000420")
        t = digest_info + hashlib.sha256(signing_input.encode()).digest()
        em = b"\x00\x01" + b"\xff" * (size - len(t) - 3) + b"\x00" + t
        sig = pow(int.from_bytes(em, "big"), d, n).to_bytes(size, "big")
        return signing_input + "." + b64u(sig)

    def identity():
        return dict({"sub": "it-user-1", "email": "alice@example.com", "email_verified": True,
                     "preferred_username": "alice", "groups": ["ferrum-operators"]}, **extra)

    class Handler(http.server.BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def reply(self, obj, code=200):
            body = json.dumps(obj).encode()
            self.send_response(code)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def do_GET(self):
            u = urllib.parse.urlparse(self.path)
            q = dict(urllib.parse.parse_qsl(u.query))
            if u.path == "/.well-known/openid-configuration":
                self.reply({"issuer": url, "authorization_endpoint": url + "/authorize",
                            "token_endpoint": url + "/token", "userinfo_endpoint": url + "/userinfo",
                            "jwks_uri": url + "/jwks", "response_types_supported": ["code"],
                            "subject_types_supported": ["public"],
                            "id_token_signing_alg_values_supported": ["RS256"],
                            "code_challenge_methods_supported": ["S256"]})
            elif u.path == "/jwks":
                self.reply({"keys": [jwk]})
            elif u.path == "/authorize" and q.get("client_id") == CLIENT_ID:
                code = b64u(os.urandom(16))
                codes[code] = q
                loc = q["redirect_uri"] + "?" + urllib.parse.urlencode(
                    {"code": code, "state": q.get("state", "")})
                self.send_response(302)
                self.send_header("Location", loc)
                self.send_header("Content-Length", "0")
                self.end_headers()
            elif u.path == "/userinfo":
                self.reply(identity())
            elif u.path == "/it/stats":
                self.reply(state)
            else:
                self.reply({"error": "not_found"}, 404)

        def do_POST(self):
            length = int(self.headers.get("Content-Length", "0"))
            form = dict(urllib.parse.parse_qsl(self.rfile.read(length).decode()))
            if self.path == "/it/disable":
                state["disabled"] = True
                return self.reply(state)
            if self.path != "/token":
                return self.reply({"error": "not_found"}, 404)
            nonce = None
            if form.get("grant_type") == "refresh_token":
                if form.get("refresh_token") not in refresh_tokens:
                    return self.reply({"error": "invalid_grant"}, 400)
                if state["disabled"]:
                    state["refresh_refused"] += 1
                    return self.reply({"error": "invalid_grant", "error_description": "User disabled"}, 400)
                state["refresh_ok"] += 1
            else:
                q = codes.pop(form.get("code", ""), None)
                if q is None:
                    return self.reply({"error": "invalid_grant"}, 400)
                challenge = q.get("code_challenge")
                if not challenge or challenge != b64u(
                        hashlib.sha256(form.get("code_verifier", "").encode()).digest()):
                    return self.reply({"error": "invalid_grant", "error_description": "PKCE"}, 400)
                nonce = q.get("nonce")
            now = int(time.time())
            # The ID token outlives every test wait: only a refresh can end the session early.
            claims = dict(identity(), iss=url, aud=CLIENT_ID, iat=now, exp=now + 600)
            if nonce:
                claims["nonce"] = nonce
            refresh_token = b64u(os.urandom(24))
            refresh_tokens.add(refresh_token)
            self.reply({"access_token": b64u(os.urandom(24)), "token_type": "Bearer",
                        "expires_in": 600, "id_token": sign(claims), "refresh_token": refresh_token})

    server = http.server.ThreadingHTTPServer(("0.0.0.0", int(port)), Handler)
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    ctx.load_cert_chain(cert, key)
    server.socket = ctx.wrap_socket(server.socket, server_side=True)
    server.serve_forever()


def upstream(port, bind="127.0.0.1"):
    class Handler(http.server.BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_GET(self):
            body = json.dumps({k.lower(): v for k, v in self.headers.items()}).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

    http.server.ThreadingHTTPServer((bind, int(port)), Handler).serve_forever()


def signin(proxy_port, issuer_port, ca_file, expect_json, options_json="{}"):
    expect = json.loads(expect_json)
    options = json.loads(options_json)
    host = options.get("host")
    jar = {}

    class SNIConnection(http.client.HTTPSConnection):
        """HTTPS to 127.0.0.1 with the server name `host` (SNI and certificate check)."""

        def connect(self):
            http.client.HTTPConnection.connect(self)
            self.sock = self._context.wrap_socket(self.sock, server_hostname=host)

    def request(method, path, port, tls=False, headers=None):
        """One request; returns (status, Location, body, names of the cookies it set)."""
        ctx = ssl.create_default_context(cafile=ca_file)
        if tls:
            # The published issuer port; its certificate also names 127.0.0.1.
            conn = http.client.HTTPSConnection("127.0.0.1", port, timeout=10, context=ctx)
        elif host:
            conn = SNIConnection("127.0.0.1", port, timeout=10, context=ctx)
        else:
            conn = http.client.HTTPConnection("127.0.0.1", port, timeout=10)
        h = dict(headers or {})
        if host and not tls:
            h["Host"] = host
        if jar and not tls:
            h["Cookie"] = "; ".join(f"{k}={v}" for k, v in jar.items())
        conn.request(method, path, headers=h)
        r = conn.getresponse()
        body = r.read()
        names = []
        if not tls:
            for k, v in r.getheaders():
                if k.lower() == "set-cookie":
                    name, _, rest = v.partition("=")
                    value = rest.split(";", 1)[0]
                    names.append(name)
                    if value and "expires=thu, 01 jan 1970" not in v.lower() and "max-age=0" not in v.lower():
                        jar[name] = value
                    else:
                        jar.pop(name, None)
        conn.close()
        return r.status, r.getheader("Location"), body, names

    def get(path, port, tls=False, headers=None):
        return request("GET", path, port, tls, headers)[:3]

    def path_of(location):
        u = urllib.parse.urlparse(location)
        return u.path + ("?" + u.query if u.query else "")

    status, loc = None, None
    for _ in range(30):  # nginx refuses connections, then answers 502, until both are up
        try:
            status, loc, _ = get("/oauth2/start?rd=%2F", proxy_port)
        except OSError:
            status = None
        if status not in (None, 502):
            break
        time.sleep(1)
    if status != 302 or not loc:
        sys.exit(f"FAIL /oauth2/start returned {status}")
    status, cb, _ = get(path_of(loc), issuer_port, tls=True)
    if status != 302 or not cb:
        sys.exit(f"FAIL issuer /authorize returned {status}")
    status, _, body = get(path_of(cb), proxy_port)
    if status != 302:
        sys.exit(f"FAIL /oauth2/callback returned {status}: {body[:200]!r}")
    session_cookies = sorted(k for k in jar if k.startswith("_oauth2_proxy") and k != "_oauth2_proxy_csrf")
    # Client-supplied identity headers must be replaced, never forwarded.
    spoof = {"X-Ferrum-Role": "admin", "X-Forwarded-User": "mallory@example.com"}
    if expect.get("namespaces") is not None:
        spoof["X-Ferrum-Namespaces"] = "*"
    seen = None
    for _ in range(30):
        status, _, body = get("/api/auth/session", proxy_port, headers=spoof)
        if status == 200:
            seen = json.loads(body)
            break
        time.sleep(1)
    if seen is None:
        sys.exit(f"FAIL upstream request returned {status}")
    got = {"user": seen.get("x-forwarded-user"), "role": seen.get("x-ferrum-role"),
           "namespaces": seen.get("x-ferrum-namespaces"),
           "trustedProxySecret": seen.get("x-ferrum-auth-secret") == os.environ["IT_TRUSTED_PROXY_SECRET"]}
    want = {"user": expect["user"], "role": expect["role"], "namespaces": expect.get("namespaces"),
            "trustedProxySecret": True}
    if options.get("split"):
        got["splitSessionCookie"] = len(session_cookies) > 1
        want["splitSessionCookie"] = True
    want_identity = dict(want)
    want_identity.pop("splitSessionCookie", None)
    if got != want or not options.get("refreshWait"):
        print(json.dumps({"got": got, "want": want}))
        sys.exit(0 if got == want else 1)

    def stats():
        return json.loads(get("/it/stats", issuer_port, tls=True)[2])

    def identity_of(body):
        seen = json.loads(body)
        return {"user": seen.get("x-forwarded-user"), "role": seen.get("x-ferrum-role"),
                "namespaces": seen.get("x-ferrum-namespaces"),
                "trustedProxySecret": seen.get("x-ferrum-auth-secret") == os.environ["IT_TRUSTED_PROXY_SECRET"]}

    def session_request(check_identity=False):
        status, _, body, names = request("GET", "/api/auth/session", proxy_port, headers=spoof)
        cookies = sorted(n for n in names if n.startswith("_oauth2_proxy") and n != "_oauth2_proxy_csrf")
        if check_identity:
            # The refreshed session must still carry the identity Foundry received at sign-in.
            return status, cookies, identity_of(body) if status == 200 else None
        return status, cookies

    wait = float(options["refreshWait"])
    # 1. Past the refresh period the session is refreshed and the new cookie reaches the browser.
    time.sleep(wait)
    before = stats()["refresh_ok"]
    status, renewed, identity = session_request(check_identity=True)
    refreshed = stats()["refresh_ok"] - before
    got["refreshed"] = {"status": status, "refreshGrants": refreshed, "newCookie": bool(renewed),
                        "identity": identity}
    want["refreshed"] = {"status": 200, "refreshGrants": 1, "newCookie": True, "identity": want_identity}
    # 2. The browser now holds the refreshed cookie, so the next request needs no refresh.
    before = stats()["refresh_ok"]
    status, _, identity = session_request(check_identity=True)
    got["nextRequest"] = {"status": status, "refreshGrants": stats()["refresh_ok"] - before,
                          "identity": identity}
    want["nextRequest"] = {"status": 200, "refreshGrants": 0, "identity": want_identity}
    # 3. The identity provider disables the user: the session ends at the next refresh, with the
    # sign-in answer (not an error), and the browser's session cookie is cleared, so the next
    # request is anonymous instead of retrying the refused refresh.
    request("POST", "/it/disable", issuer_port, tls=True)
    time.sleep(wait)
    status, _ = session_request()
    refused = stats()["refresh_refused"]
    left = sorted(k for k in jar if k.startswith("_oauth2_proxy") and k != "_oauth2_proxy_csrf")
    again, _ = session_request()
    got["afterDisable"] = {"status": status, "refreshRefused": refused > 0, "sessionCookiesLeft": left,
                           "nextRequest": {"status": again, "refreshRetried": stats()["refresh_refused"] > refused}}
    denied = options.get("deniedStatus", 401)
    want["afterDisable"] = {"status": denied, "refreshRefused": True, "sessionCookiesLeft": [],
                            "nextRequest": {"status": denied, "refreshRetried": False}}
    print(json.dumps({"got": got, "want": want}))
    sys.exit(0 if got == want else 1)


if __name__ == "__main__":
    mode, args = sys.argv[1], sys.argv[2:]
    {"issuer": issuer, "upstream": upstream, "signin": signin}[mode](*args)
