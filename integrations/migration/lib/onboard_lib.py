"""Helpers for integrations/migration/onboard.sh (Ferrum Bastion migration-assisted onboarding).

Run with an interpreter that has PyYAML (the one ferrum-migration is installed in has it) and with
`-I` (isolated mode). Reads ferrum-migration 1.0.1 output; never contacts any network service and
never writes anywhere except the paths given on the command line.

Upstream facts used here (ferrum-migration v1.0.1 / Ferrum Edge v1.0.1, cited):
- `ferrum.conf` syntax: Ferrum Edge docs/configuration.md "Configuration File (`ferrum.conf`)":
  `KEY = value`, `#` comments, unquoted values end at ` #`, single or double quotes stripped, no escapes.
- Environment variables win over `ferrum.conf`; the official image sets FERRUM_MODE=database,
  FERRUM_LOG_LEVEL=warn and the proxy/admin port variables (Edge Dockerfile.release ENV block).
  ferrum-migration main (unreleased) therefore adds `ferrum.env`; for v1.0.1 output this module
  renders the same thing (ferrum-migration main src/ferrum_migration/envprofile.py `render_env`,
  `ENV_UNSAFE`).
- Listener defaults: proxy HTTP 8000 / HTTPS 8443, the HTTPS listener needs a frontend cert and key;
  port 0 disables a listener (Edge src/config/env_config.rs:4937-4938, 6530-6610).
- Routing: `=` prefix = exact path, `~` prefix = regex, otherwise prefix; proxies with `hosts` and no
  `listen_path` are host-only (Edge docs/routing.md:55-66, 212-223, 229-234).
- Refused routes are placeholders labelled `ferrum-migration/status: refused` answering 503
  (ferrum-migration README.md "Safety model").
- Report schema version "1" keys (ferrum-migration docs/compatibility.md:63-101).
"""

from __future__ import annotations

import hashlib
import json
import os
import re
import sys

try:
    import yaml
except ImportError:  # pragma: no cover - reported to the operator by onboard.sh
    sys.stderr.write("onboard_lib: PyYAML is required (use the interpreter ferrum-migration runs on)\n")
    sys.exit(8)

# Same character class ferrum-migration main refuses in ferrum.env (envprofile.py ENV_UNSAFE):
# Docker --env-file, Compose env_file and Kubernetes --from-env-file only agree on values without these.
ENV_UNSAFE = re.compile(r"[\s\"'`$\\#]")
KEY_RE = re.compile(r"^FERRUM_[A-Z0-9_]+$")
SEP = "\x1f"

# Environment the official Edge v1.0.1 image sets (Dockerfile.release:26-32).
IMAGE_ENV = {
    "FERRUM_MODE": "database",
    "FERRUM_LOG_LEVEL": "warn",
    "FERRUM_PROXY_HTTP_PORT": "8000",
    "FERRUM_PROXY_HTTPS_PORT": "8443",
    "FERRUM_ADMIN_HTTP_PORT": "9000",
    "FERRUM_ADMIN_HTTPS_PORT": "9443",
}

# Names the ferrum-bastion CLI refuses in `products.edge.env` (cli/src/validate.rs RESERVED_EDGE_ENV,
# plus the secret-name rules of `edge_env_violation`). Settings outside this set can be carried into
# the generated ferrum-stack.yaml; the listener settings below cannot be expressed there.
STACK_EXPRESSIBLE = {
    # key: value the Bastion compose target produces by itself
    "FERRUM_MODE": "file",
    "FERRUM_ADMIN_BIND_ADDRESS": "127.0.0.1",  # admin stays on loopback (published to 127.0.0.1 only)
}
STACK_FIELD_KEYS = {"FERRUM_LOG_LEVEL"}  # mapped to products.edge.logLevel
# Listener and frontend TLS settings that write_stack maps onto stack fields: the evaluation's host
# ports become compose.ports (Bastion publishes them N:N, so the container listens on the evaluation
# port instead of the source's), and the evaluation certificate becomes frontendTls existing.
LISTENER_KEYS = {"FERRUM_PROXY_HTTP_PORT", "FERRUM_PROXY_HTTPS_PORT", "FERRUM_FRONTEND_TLS_CERT_PATH",
                 "FERRUM_FRONTEND_TLS_KEY_PATH"}
RESERVED_EDGE_ENV = {
    "FERRUM_MODE", "FERRUM_NAMESPACE", "FERRUM_DB_TYPE", "FERRUM_DB_URL", "FERRUM_ADMIN_JWT_SECRET",
    "FERRUM_CP_DP_GRPC_JWT_SECRET", "FERRUM_CP_DP_GRPC_ALLOW_PLAINTEXT", "FERRUM_DP_CP_GRPC_URLS",
    "FERRUM_DP_CP_FAILOVER_PRIMARY_RETRY_SECS", "FERRUM_DP_CONFIG_MAX_STALE_SECONDS",
    "FERRUM_DP_CONFIG_STALE_ACTION", "FERRUM_CP_GRPC_LISTEN_ADDR", "FERRUM_CP_NAMESPACES",
    "FERRUM_CP_REQUIRE_NAMESPACE_CLAIM", "FERRUM_CP_DP_GRPC_TRUST_BUNDLE_PATH",
    "FERRUM_CP_DP_GRPC_JWT_KEY_ID", "FERRUM_FILE_CONFIG_PATH", "FERRUM_PROXY_HTTP_PORT",
    "FERRUM_PROXY_HTTPS_PORT", "FERRUM_ADMIN_HTTP_PORT", "FERRUM_ADMIN_HTTPS_PORT",
    "FERRUM_ADMIN_BIND_ADDRESS", "FERRUM_ADMIN_ALLOWED_CIDRS", "FERRUM_ALLOW_INSECURE_ADMIN_HTTP",
    "FERRUM_METRICS_BEARER_TOKEN", "FERRUM_METRICS_ALLOWED_CIDRS", "FERRUM_SHUTDOWN_DRAIN_SECONDS",
    "FERRUM_SHUTDOWN_PREDRAIN_SECONDS", "FERRUM_FRONTEND_TLS_CERT_PATH", "FERRUM_FRONTEND_TLS_KEY_PATH",
    "FERRUM_FRONTEND_TLS_CLIENT_CA_BUNDLE_PATH", "FERRUM_ADMIN_TLS_CERT_PATH", "FERRUM_ADMIN_TLS_KEY_PATH",
    "FERRUM_ADMIN_TLS_CLIENT_CA_BUNDLE_PATH", "FERRUM_BACKEND_TLS_CLIENT_CERT_PATH",
    "FERRUM_BACKEND_TLS_CLIENT_KEY_PATH", "FERRUM_CP_GRPC_TLS_CERT_PATH", "FERRUM_CP_GRPC_TLS_KEY_PATH",
    "FERRUM_CP_GRPC_TLS_CLIENT_CA_PATH", "FERRUM_DP_GRPC_TLS_CA_CERT_PATH",
    "FERRUM_DP_GRPC_TLS_CLIENT_CERT_PATH", "FERRUM_DP_GRPC_TLS_CLIENT_KEY_PATH",
    "FERRUM_K8S_CONTROLLER_ENABLED", "FERRUM_K8S_POD_DISCOVERY_ENABLED",
    "FERRUM_ADMIN_REQUIRE_NAMESPACE_CLAIM", "FERRUM_LOG_LEVEL", "FERRUM_BACKEND_ALLOW_IPS",
    "FERRUM_ENABLE_HTTP3", "FERRUM_BASIC_AUTH_HMAC_SECRET", "FERRUM_ADMIN_JWT_AUDIENCE",
    "FERRUM_ADMIN_READ_ONLY",
}
SECRET_SUFFIXES = ("_FILE", "_VAULT", "_AWS", "_AZURE", "_GCP", "_SECRET")
SECRETISH_SEGMENTS = {"SECRET", "SECRETS", "PASSWORD", "PASSWD", "TOKEN", "TOKENS", "KEY", "APIKEY",
                      "CREDENTIAL", "CREDENTIALS"}


class Refused(Exception):
    """Input the onboarding refuses (fail closed)."""


def die(msg: str, code: int = 3) -> None:
    sys.stderr.write(f"onboard_lib: {msg}\n")
    sys.exit(code)


# --------------------------------------------------------------------------- ferrum.conf

def parse_conf(text: str) -> list[tuple[str, str]]:
    """Active settings of a ferrum.conf, following Edge's documented parser rules."""
    out: list[tuple[str, str]] = []
    for lineno, raw in enumerate(text.splitlines(), 1):
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        if "=" not in line:
            raise Refused(f"ferrum.conf line {lineno}: not KEY=value")
        key, _, rest = line.partition("=")
        key = key.strip()
        rest = rest.strip()
        if not KEY_RE.match(key):
            raise Refused(f"ferrum.conf line {lineno}: unexpected key")
        if rest[:1] in ("'", '"'):
            quote = rest[0]
            end = rest.find(quote, 1)
            if end < 0:
                raise Refused(f"ferrum.conf line {lineno} ({key}): unclosed quote")
            value = rest[1:end]
            tail = rest[end + 1:].strip()
            if tail and not tail.startswith("#"):
                raise Refused(f"ferrum.conf line {lineno} ({key}): text after closing quote")
        else:
            value = re.split(r"\s#", rest, maxsplit=1)[0].strip()
        out.append((key, value))
    keys = [k for k, _ in out]
    dupes = sorted({k for k in keys if keys.count(k) > 1})
    if dupes:
        raise Refused(f"ferrum.conf sets {', '.join(dupes)} more than once")
    return out


def read_conf(path: str) -> dict[str, str]:
    with open(path, encoding="utf-8") as fh:
        return dict(parse_conf(fh.read()))


def listeners(conf: dict[str, str]) -> dict:
    """Effective proxy listeners once every ferrum.conf setting is applied as environment."""
    def port(key: str, default: int) -> int:
        raw = conf.get(key, str(default))
        if not raw.isdigit() or int(raw) > 65535:
            raise Refused(f"{key}={raw!r} is not a port number")
        return int(raw)

    http_port = port("FERRUM_PROXY_HTTP_PORT", 8000)
    https_port = port("FERRUM_PROXY_HTTPS_PORT", 8443)
    cert = conf.get("FERRUM_FRONTEND_TLS_CERT_PATH", "")
    key = conf.get("FERRUM_FRONTEND_TLS_KEY_PATH", "")
    https_enabled = bool(cert and key and https_port != 0)
    # Every other *_PATH / *_SOURCE setting names a file the evaluation container must be given.
    other_paths = sorted(k for k in conf if (k.endswith("_PATH") or k.endswith("_SOURCE"))
                         and k not in ("FERRUM_FRONTEND_TLS_CERT_PATH", "FERRUM_FRONTEND_TLS_KEY_PATH",
                                       "FERRUM_FILE_CONFIG_PATH"))
    return {
        "mode": conf.get("FERRUM_MODE", ""),
        "http_enabled": http_port != 0,
        "http_port": http_port,
        "https_enabled": https_enabled,
        "https_port": https_port,
        "cert_path": cert,
        "key_path": key,
        "admin_bind": conf.get("FERRUM_ADMIN_BIND_ADDRESS", "127.0.0.1"),
        "other_path_settings": other_paths,
    }


# Where the evaluation mounts its certificate when ferrum.conf names none (HTTPS-only source routes).
EVAL_CERT_PATH = "/cfg/eval.crt"
EVAL_KEY_PATH = "/cfg/eval.key"


def evaluation_conf(conf_text: str, frontend_protocols: str) -> tuple[str, bool]:
    """The ferrum.conf the evaluation validates and runs, and whether evaluation TLS paths were added.

    ferrum-migrate leaves FERRUM_FRONTEND_TLS_CERT_PATH/KEY_PATH commented out ("REQUIRED for HTTPS")
    when the source names no certificate. For HTTPS-only routes (frontend_protocols=https, which also
    sets FERRUM_PROXY_HTTP_PORT=0) the evaluation would then have no listener at all, so it gets two
    private container paths for its generated or --tls-cert certificate. Paths the source names are
    kept as they are, one path without the other is refused, and a disabled HTTPS port stays disabled.
    """
    conf = dict(parse_conf(conf_text))
    cert = conf.get("FERRUM_FRONTEND_TLS_CERT_PATH", "")
    key = conf.get("FERRUM_FRONTEND_TLS_KEY_PATH", "")
    if bool(cert) != bool(key):
        raise Refused("ferrum.conf sets only one of FERRUM_FRONTEND_TLS_CERT_PATH and FERRUM_FRONTEND_TLS_KEY_PATH; "
                      "set both or neither")
    if cert or frontend_protocols != "https" or listeners(conf)["https_port"] == 0:
        return conf_text, False
    text = conf_text if conf_text.endswith("\n") or not conf_text else conf_text + "\n"
    text += ("\n# Added by Ferrum Bastion onboard.sh for the evaluation only: the source routes are HTTPS-only and\n"
             "# name no certificate, so the evaluation certificate is mounted here. Cutover needs the real one.\n"
             f"FERRUM_FRONTEND_TLS_CERT_PATH={EVAL_CERT_PATH}\n"
             f"FERRUM_FRONTEND_TLS_KEY_PATH={EVAL_KEY_PATH}\n")
    return text, True


def write_evaluation_conf(conf_path: str, report_path: str, out_path: str) -> None:
    with open(report_path, encoding="utf-8") as fh:
        protocols = str(((json.load(fh).get("summary") or {}).get("frontend_protocols")) or "")
    with open(conf_path, encoding="utf-8") as fh:
        text, added = evaluation_conf(fh.read(), protocols)
    with open(out_path, "w", encoding="utf-8") as fh:
        fh.write(text)
    os.chmod(out_path, 0o644)
    print(f"evaluation_tls_paths={'added' if added else 'source'}")


def container_path(path: str) -> str:
    """Where Edge looks for a ferrum.conf path inside the image (WORKDIR /app, Dockerfile.release:20)."""
    return path if path.startswith("/") else "/app/" + path


def render_env(conf_path: str, out_path: str) -> None:
    conf = read_conf(conf_path)
    if conf.get("FERRUM_MODE", "").lower() != "file":
        raise Refused("ferrum.conf must target FERRUM_MODE=file for an evaluation environment "
                      "(convert with --run-mode file, the default)")
    lines = [
        "# Generated by Ferrum Bastion integrations/migration/onboard.sh from ferrum.conf (ferrum-migration 1.0.1).",
        "# Ferrum Edge reads ferrum.conf only for settings the environment does not set, and the official",
        "# image sets FERRUM_MODE=database, FERRUM_LOG_LEVEL=warn and the proxy/admin port variables",
        "# (Dockerfile.release). Without this file a disabled plaintext listener (FERRUM_PROXY_HTTP_PORT=0)",
        "# would reopen on 8000. Same approach as ferrum-migration main's ferrum.env (unreleased).",
        "# Contains no secrets. Apply with `docker run --env-file`; nothing else may set these variables.",
        "",
    ]
    for key, value in conf.items():
        if not value or ENV_UNSAFE.search(value):
            raise Refused(f"the ferrum.conf value of {key} cannot be written safely as an env-file line "
                          "(whitespace, quotes, $, \\, # or backticks); fix the source or set it by hand")
        lines.append(f"{key}={value}")
    with open(out_path, "w", encoding="utf-8") as fh:
        fh.write("\n".join(lines) + "\n")
    os.chmod(out_path, 0o644)


def stack_expressible(conf: dict[str, str]) -> tuple[bool, list[str], dict[str, str]]:
    """Whether the ferrum-bastion compose target can reproduce these settings exactly."""
    reasons: list[str] = []
    passthrough: dict[str, str] = {}
    for key, value in conf.items():
        if key in STACK_EXPRESSIBLE:
            if value.lower() != STACK_EXPRESSIBLE[key].lower():
                reasons.append(f"{key}={value} differs from what the Bastion compose target sets")
            continue
        if key in STACK_FIELD_KEYS:
            continue
        if key in LISTENER_KEYS:
            if key == "FERRUM_PROXY_HTTP_PORT" and value.strip() == "0":
                reasons.append("FERRUM_PROXY_HTTP_PORT=0 disables the plaintext listener; the Bastion compose "
                               "target always runs it (compose.ports.proxyHttp is 1-65535)")
            continue
        if key in RESERVED_EDGE_ENV:
            reasons.append(f"{key} is set by Bastion from a dedicated stack field and cannot be passed through")
            continue
        if key.endswith(SECRET_SUFFIXES) or any(s in SECRETISH_SEGMENTS for s in key.split("_")):
            reasons.append(f"{key} looks like secret material; it belongs in spec.secrets")
            continue
        passthrough[key] = value
    return (not reasons, reasons, passthrough)


# --------------------------------------------------------------------------- resources

def load_resources(path: str) -> dict:
    with open(path, encoding="utf-8") as fh:
        doc = yaml.safe_load(fh)
    if not isinstance(doc, dict) or str(doc.get("version")) != "1":
        raise Refused("resources.yaml is not a Ferrum Edge file-mode document (version '1')")
    return doc


def probe_host(hosts: list) -> str:
    for h in hosts or []:
        if isinstance(h, str) and h and not h.startswith("*"):
            return h
    for h in hosts or []:
        if isinstance(h, str) and h.startswith("*."):
            return "ferrum-eval" + h[1:]
    return ""


def routes(resources_path: str) -> list[dict]:
    doc = load_resources(resources_path)
    out = []
    for p in doc.get("proxies") or []:
        labels = p.get("labels") or {}
        status = str(labels.get("ferrum-migration/status", "unlabelled"))
        lp = p.get("listen_path")
        hosts = p.get("hosts") or []
        entry = {
            "id": str(p.get("id", "")),
            "name": str(p.get("name", "")),
            "status": status,
            "listen_path": lp if lp is not None else "",
            "hosts": hosts,
            "host": probe_host(hosts),
            "ref": str(labels.get("ferrum-migration/ref", "")),
        }
        if p.get("listen_port") is not None:
            entry.update(kind="stream", probe_path="", skip="stream proxy (listen_port); not probed over HTTP")
        elif lp is None:
            if hosts:
                entry.update(kind="host-only", probe_path="/", skip="")
            else:
                entry.update(kind="none", probe_path="", skip="no listen_path and no hosts")
        elif lp.startswith("~"):
            entry.update(kind="regex", probe_path="", skip="regex listen_path: no request path can be derived")
        elif lp.startswith("="):
            entry.update(kind="exact", probe_path=lp[1:] or "/", skip="")
        else:
            path = lp if (lp == "/" or lp.endswith("/")) else lp + "/"
            entry.update(kind="prefix", probe_path=path, skip="")
        if hosts and not entry["host"]:
            entry.update(skip="hosts list has no usable host name")
        entry["expect"] = "503" if status == "refused" else "non-5xx"
        out.append(entry)
    return out


def routes_tsv(resources_path: str) -> None:
    for r in routes(resources_path):
        fields = [r["id"], r["status"], r["kind"], r["probe_path"], r["host"], r["expect"], r["skip"]]
        if any(SEP in f or "\n" in f or "\t" in f for f in fields):
            die(f"route {r['id']!r} contains a control character; refusing")
        # Unit separator, not tab: bash `read` collapses runs of IFS whitespace, losing empty fields.
        print(SEP.join(fields))


def hosts_for_san(resources_path: str) -> None:
    seen = []
    for r in routes(resources_path):
        for h in r["hosts"]:
            if isinstance(h, str) and re.match(r"^(\*\.)?[A-Za-z0-9.-]+$", h) and h not in seen:
                seen.append(h)
    print("\n".join(seen[:100]))


def anvil_suite_routes(rs: list[dict]) -> list[dict]:
    """Routes the generated Anvil suite can carry, one request each, unambiguously.

    Only probe-able routes that must answer non-5xx, and only when no other such route shares the
    probe path: OpenAPI has one GET per path, so a path served on several hosts cannot hold one request
    per host. Every other probe-able route (refused placeholders that must answer exactly 503, routes
    on a shared path) is probed per route with curl by onboard.sh step 6.
    """
    eligible = [r for r in rs if not r["skip"] and r["expect"] == "non-5xx"]
    per_path: dict[str, int] = {}
    for r in eligible:
        per_path[r["probe_path"]] = per_path.get(r["probe_path"], 0) + 1
    return [r for r in eligible if per_path[r["probe_path"]] == 1]


def openapi(resources_path: str, out_path: str, ids_path: str) -> None:
    """OpenAPI 3.0 document with one GET per route of `anvil_suite_routes` (for Anvil import-spec).

    Document-level servers only, every parameter with an example; `Host` header parameters carry the
    route host (integrations/anvil/README.md, verified with Anvil 1.0.0). The summary starts with the
    route id (Anvil names the step after it); `ids_path` receives the route ids, one per line, so
    onboard.sh can require a result for each of them.
    """
    paths: dict = {}
    suite = anvil_suite_routes(routes(resources_path))
    for n, r in enumerate(suite, 1):
        op = {
            "operationId": f"route{n:03d}",
            "summary": r["id"] + f" ({r['status']}, {r['kind']} {r['listen_path']})"[:200],
            "tags": ["migrated-routes"],
            "responses": {"default": {"description": "any non-5xx answer passes"}},
        }
        if r["host"]:
            op["parameters"] = [{"name": "Host", "in": "header", "required": True,
                                 "schema": {"type": "string"}, "example": r["host"]}]
        paths[r["probe_path"]] = {"get": op}
    doc = {
        "openapi": "3.0.3",
        "info": {"title": "Ferrum migration evaluation: migrated routes", "version": "1"},
        "servers": [{"url": "http://127.0.0.1"}],
        "paths": paths,
    }
    with open(out_path, "w", encoding="utf-8") as fh:
        yaml.safe_dump(doc, fh, sort_keys=False)
    with open(ids_path, "w", encoding="utf-8") as fh:
        fh.write("".join(r["id"] + "\n" for r in suite))


# --------------------------------------------------------------------------- report

def report_summary(report_path: str) -> None:
    with open(report_path, encoding="utf-8") as fh:
        rep = json.load(fh)
    if str(rep.get("schema_version")) != "1":
        die("migration-report.json schema_version is not \"1\"; this onboarding understands version 1 only")
    s = rep.get("summary") or {}
    c = rep.get("counts") or {}
    errs = [cv for cv in rep.get("caveats") or [] if cv.get("severity") == "error"]
    warns = [cv for cv in rep.get("caveats") or [] if cv.get("severity") == "warning"]
    print(f"platform={rep.get('platform')} tool_version={rep.get('tool_version')}")
    for key in ("source_routes", "migrated_routes", "refused_routes", "fail_closed_placeholders",
                "skipped_source_routes", "synthetic_404_routes", "prefix_guards", "proxies", "upstreams",
                "consumers", "plugin_configs", "credentials_emitted"):
        print(f"{key}={s.get(key, 'n/a')}")
    print(f"tls_only={s.get('tls_only')} frontend_protocols={s.get('frontend_protocols')} run_mode={s.get('run_mode')}")
    print(f"caveats_error={c.get('error', 0)} caveats_warning={c.get('warning', 0)} caveats_info={c.get('info', 0)}")
    for cv in errs:
        print(f"ERROR  {cv.get('code')}: {cv.get('source')}")
    for cv in warns:
        print(f"WARN   {cv.get('code')}: {cv.get('source')}")


def retry_proxies(resources_path: str) -> list[str]:
    """Ids of proxies that carry a `retry` policy.

    GitForgeOps 1.0.1 writes `retry.backoff` as a map on import, which its own `validate` (Edge 1.0.1's
    YAML loader) rejects: "proxies[N].retry.backoff: invalid type: map, expected a Value::Tagged enum"
    (GitForgeOps issue #800, fixed after v1.0.1). The cutover plan names these proxies.
    """
    doc = load_resources(resources_path)
    return [str(p.get("id", "")) for p in doc.get("proxies") or [] if isinstance(p, dict) and p.get("retry") is not None]


# --------------------------------------------------------------------------- catalog / stack

def catalog_image(edge_yaml: str, version: str) -> None:
    with open(edge_yaml, encoding="utf-8") as fh:
        doc = yaml.safe_load(fh)
    for v in doc["spec"]["versions"]:
        if v["version"] == version:
            for img in v["images"]:
                if img["variant"] == "default":
                    repo = img["repositories"][0]
                    print(f"{repo}@{img['digest']}")
                    return
    die(f"catalog has no default Edge image for {version}", 8)


def write_stack(args: list[str]) -> None:
    (out_path, name, org, conf_path, platform, http_port, https_port, tls_mode) = args
    conf = read_conf(conf_path)
    ok, _reasons, passthrough = stack_expressible(conf)
    edge: dict = {
        "enabled": True,
        "mode": "file",
        "replicas": 1,
        "size": "small",
        "configFile": "migration/resources.yaml",
    }
    level = conf.get("FERRUM_LOG_LEVEL")
    if level in ("error", "warn", "info", "debug", "trace"):
        edge["logLevel"] = level
    if passthrough:
        edge["env"] = dict(sorted(passthrough.items()))
    if tls_mode == "https":
        edge["frontendTls"] = {"mode": "existing", "certFile": "tls/eval.crt", "keyFile": {"file": "tls/eval.key"},
                               "caFile": "tls/eval-ca.crt"}
    ports: dict = {}
    if int(http_port):
        ports["proxyHttp"] = int(http_port)
    if int(https_port):
        ports["proxyHttps"] = int(https_port)
    stack = {
        "apiVersion": "bastion.ferrumedge.com/v1alpha1",
        "kind": "FerrumStack",
        "metadata": {
            "name": name,
            "organization": org,
            "labels": {"purpose": "migration-evaluation", "source-platform": platform},
        },
        "spec": {
            "suite": "2026.12.0",
            "profile": "migration-evaluation",
            # Acceptance is onboarding step 6 (anvil or curl, --acceptance); Bastion's own verify
            # must not run it a second time or require Anvil when the operator chose curl.
            "products": {"edge": edge, "anvil": {"acceptance": False}},
            "secrets": {"edgeAdminJwt": {"generate": {}}, "edgeMetricsBearer": {"generate": {}}},
            "environments": [{
                "name": "evaluation",
                "protected": False,
                "targets": [{
                    "name": "local",
                    "type": "compose",
                    "compose": {"projectName": name, "bindAddress": "127.0.0.1", "ports": ports},
                }],
            }],
        },
    }
    header = (
        "# Generated by Ferrum Bastion integrations/migration/onboard.sh (step 5).\n"
        "# Isolated migration-evaluation environment: compose target, own project name, loopback only.\n"
        "# Never protected, never production. migration/resources.yaml is customer content produced by\n"
        "# ferrum-migration; Bastion only mounts it (ADR-0005).\n"
    )
    if not ok:
        header += ("# NOTE: this ferrum.conf sets listener or other settings the stack cannot express exactly\n"
                   "# (see 05-evaluation/deploy-path.txt); onboard.sh therefore ran the evaluation container\n"
                   "# directly with ferrum.env instead of `ferrum-bastion deploy`.\n")
    with open(out_path, "w", encoding="utf-8") as fh:
        fh.write(header)
        yaml.safe_dump(stack, fh, sort_keys=False)


def expressible(conf_path: str) -> None:
    ok, reasons, _ = stack_expressible(read_conf(conf_path))
    print("yes" if ok else "no")
    for r in reasons:
        print(r)


# --------------------------------------------------------------------------- anvil report

def anvil_steps(report_path: str) -> list[tuple[str, str]]:
    """`(step name, http status)` for every step of an `anvil run --json` RunReport ("000": none)."""
    with open(report_path, encoding="utf-8") as fh:
        rep = json.load(fh)
    out = []
    for it in rep.get("iterations") or []:
        for st in it.get("steps") or []:
            name = str(st.get("name") or st.get("request_name") or st.get("request_id") or "?")
            status = st.get("http_status")
            code = str(status) if isinstance(status, int) and 100 <= status <= 999 else "000"
            out.append((name, code))
    return out


def anvil_results(report_path: str, ids_path: str) -> None:
    """Print `<route id>\t<http status>` for every route of the generated suite.

    A step belongs to a route when its name is the route id or starts with "<id> (" (the operation
    summary written by `openapi`). A route without any step gets "-" so that onboard.sh fails it;
    of several steps the first 5xx or missing status wins.
    """
    with open(ids_path, encoding="utf-8") as fh:
        ids = [line.rstrip("\n") for line in fh if line.strip()]
    steps = anvil_steps(report_path)
    for rid in ids:
        codes = [code for name, code in steps if name == rid or name.startswith(rid + " (")]
        bad = [c for c in codes if not 100 <= int(c) < 500]
        print(f"{rid}\t{(bad or codes or ['-'])[0]}")


# --------------------------------------------------------------------------- misc

def sha256(path: str) -> None:
    h = hashlib.sha256()
    with open(path, "rb") as fh:
        for chunk in iter(lambda: fh.read(65536), b""):
            h.update(chunk)
    print(h.hexdigest())


def main(argv: list[str]) -> None:
    if len(argv) < 2:
        die("usage: onboard_lib.py <command> [args]", 2)
    cmd, args = argv[1], argv[2:]
    try:
        if cmd == "env-file":
            render_env(args[0], args[1])
        elif cmd == "eval-conf":
            write_evaluation_conf(args[0], args[1], args[2])
        elif cmd == "listeners":
            info = listeners(read_conf(args[0]))
            info["cert_container_path"] = container_path(info["cert_path"]) if info["cert_path"] else ""
            info["key_container_path"] = container_path(info["key_path"]) if info["key_path"] else ""
            for k, v in info.items():
                print(f"{k}={' '.join(v) if isinstance(v, list) else str(v).lower() if isinstance(v, bool) else v}")
        elif cmd == "routes":
            routes_tsv(args[0])
        elif cmd == "routes-json":
            json.dump(routes(args[0]), sys.stdout, indent=1)
            sys.stdout.write("\n")
        elif cmd == "san-hosts":
            hosts_for_san(args[0])
        elif cmd == "openapi":
            openapi(args[0], args[1], args[2])
        elif cmd == "report-summary":
            report_summary(args[0])
        elif cmd == "catalog-image":
            catalog_image(args[0], args[1])
        elif cmd == "stack":
            write_stack(args)
        elif cmd == "expressible":
            expressible(args[0])
        elif cmd == "anvil-results":
            anvil_results(args[0], args[1])
        elif cmd == "sha256":
            sha256(args[0])
        elif cmd == "retry-proxies":
            print("\n".join(retry_proxies(args[0])))
        else:
            die(f"unknown command {cmd}", 2)
    except Refused as exc:
        die(str(exc), 3)
    except (OSError, yaml.YAMLError, json.JSONDecodeError, KeyError, IndexError, ValueError) as exc:
        die(f"{cmd}: {type(exc).__name__}", 3)


if __name__ == "__main__":
    main(sys.argv)
