"""Test doubles for tests/integration/foundry-oidc/run.sh (standard library only).

  stub.py issuer <issuer url> <port> <tls cert> <tls key> <signing key, PKCS#1 DER> <claims json>
      Minimal OIDC provider: discovery, JWKS, an authorization endpoint that approves at once,
      a token endpoint issuing RS256 ID tokens (PKCE checked) and userinfo. Test only.
  stub.py upstream <port>
      Stands in for Foundry: answers every request with the request headers as JSON.
  stub.py signin <proxy port> <issuer port> <ca file> <expect json>
      Drives the browser sign-in through oauth2-proxy, then checks the identity headers that
      reached the upstream. Exit 0 when they match.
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
            else:
                self.reply({"error": "not_found"}, 404)

        def do_POST(self):
            length = int(self.headers.get("Content-Length", "0"))
            form = dict(urllib.parse.parse_qsl(self.rfile.read(length).decode()))
            q = codes.pop(form.get("code", ""), None)
            if self.path != "/token" or q is None:
                return self.reply({"error": "invalid_grant"}, 400)
            challenge = q.get("code_challenge")
            if not challenge or challenge != b64u(
                    hashlib.sha256(form.get("code_verifier", "").encode()).digest()):
                return self.reply({"error": "invalid_grant", "error_description": "PKCE"}, 400)
            now = int(time.time())
            claims = dict(identity(), iss=url, aud=CLIENT_ID, iat=now, exp=now + 600)
            if q.get("nonce"):
                claims["nonce"] = q["nonce"]
            self.reply({"access_token": b64u(os.urandom(24)), "token_type": "Bearer",
                        "expires_in": 600, "id_token": sign(claims)})

    server = http.server.ThreadingHTTPServer(("0.0.0.0", int(port)), Handler)
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    ctx.load_cert_chain(cert, key)
    server.socket = ctx.wrap_socket(server.socket, server_side=True)
    server.serve_forever()


def upstream(port):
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

    http.server.ThreadingHTTPServer(("127.0.0.1", int(port)), Handler).serve_forever()


def signin(proxy_port, issuer_port, ca_file, expect_json):
    expect = json.loads(expect_json)
    jar = {}

    def get(path, port, tls=False, headers=None):
        if tls:
            # The published issuer port; its certificate also names 127.0.0.1.
            ctx = ssl.create_default_context(cafile=ca_file)
            conn = http.client.HTTPSConnection("127.0.0.1", port, timeout=10, context=ctx)
        else:
            conn = http.client.HTTPConnection("127.0.0.1", port, timeout=10)
        h = dict(headers or {})
        if jar and not tls:
            h["Cookie"] = "; ".join(f"{k}={v}" for k, v in jar.items())
        conn.request("GET", path, headers=h)
        r = conn.getresponse()
        body = r.read()
        if not tls:
            for k, v in r.getheaders():
                if k.lower() == "set-cookie":
                    name, _, rest = v.partition("=")
                    jar[name] = rest.split(";", 1)[0]
        return r.status, r.getheader("Location"), body

    def path_of(location):
        u = urllib.parse.urlparse(location)
        return u.path + ("?" + u.query if u.query else "")

    status, loc, _ = get("/oauth2/start?rd=%2F", proxy_port)
    if status != 302 or not loc:
        sys.exit(f"FAIL /oauth2/start returned {status}")
    status, cb, _ = get(path_of(loc), issuer_port, tls=True)
    if status != 302 or not cb:
        sys.exit(f"FAIL issuer /authorize returned {status}")
    status, _, body = get(path_of(cb), proxy_port)
    if status != 302:
        sys.exit(f"FAIL /oauth2/callback returned {status}: {body[:200]!r}")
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
    print(json.dumps({"got": got, "want": want}))
    sys.exit(0 if got == want else 1)


if __name__ == "__main__":
    mode, args = sys.argv[1], sys.argv[2:]
    {"issuer": issuer, "upstream": upstream, "signin": signin}[mode](*args)
