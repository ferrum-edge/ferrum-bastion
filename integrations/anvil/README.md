# Ferrum Anvil acceptance integration

Bastion runs the [Ferrum Anvil](https://github.com/ferrum-edge/ferrum-anvil) CLI (`anvil`, release
`anvil-v1.6.0`, catalog `catalog/products/anvil.yaml`) after a deployment to check that a Ferrum Edge
gateway answers, and optionally to run a bounded load test. Anvil is a workstation and CI tool: it is
never deployed as a server workload (see [INSTALL.md](INSTALL.md)).

| File | Purpose |
|---|---|
| `run-acceptance.sh` | The entry point the `ferrum-bastion` CLI calls (contract below). |
| `suites/edge-proxy-listener.openapi.yaml` | Default suite: the proxy listener answers. |
| `suites/edge-admin-health.openapi.yaml` | Optional suite: Edge `/live` and `/health` on the admin listener. |
| `INSTALL.md` | Installing the CLI (checksums per OS), enterprise desktop distribution. |

Tested for real against Ferrum Edge 1.6.0 with Anvil 1.6.0 on macOS arm64:
`tests/integration/anvil/run.sh`, results in `tests/integration/anvil/RESULTS.md`.

## Contract

```
integrations/anvil/run-acceptance.sh --base-url <url> --report-dir <dir>
    [--load --i-am-authorized --vus N --duration S --max-rps R]
```

| Exit | Meaning |
|---|---|
| 0 | every check passed |
| 1 | transport or application failure reported by `anvil` (also: an `anvil` exit code outside 0-3, e.g. 101 after a panic) |
| 2 | assertion failure reported by `anvil` (not produced by the bundled suites, which carry no assertions) |
| 3 | usage error, cap exceeded, or a run that could not start (anvil's own 3, or this script's) |
| 6 | `anvil` is not installed (`ANVIL_BIN` unset and no `anvil` on `PATH`, or `ANVIL_BIN` not executable) |

When several anvil runs happen (proxy suite, admin suite, load), the most severe code wins: 3 > 2 > 1 > 0.
Anvil's own codes are documented in `docs/runner.md:342-349` (runs) and `docs/load.md:613-627` (load).

Reports written to `--report-dir`:

| File | When |
|---|---|
| `proxy-acceptance.junit.xml`, `.json`, `.html` | always (`anvil run --junit/--json/--html`) |
| `admin-health.junit.xml`, `.json`, `.html` | `BASTION_ANVIL_ADMIN_URL` set |
| `load.json`, `load.html`, `load.csv` | `--load` and acceptance passed (`anvil load run --json/--html/--csv`) |
| `run-acceptance.log` | always: anvil command lines and their output (contains no passphrase or recovery key) |
| `summary.json` | always (after setup): exit code per phase, load parameters, suite used |

Isolation: each invocation creates a fresh `ANVIL_DATA_DIR` (mktemp, mode 0700, removed on exit) and a
throwaway profile whose random passphrase is piped on stdin (`--passphrase-stdin`; anvil
`crates/anvil-cli/src/main.rs:64-66,584-591`). `ANVIL_PASSPHRASE`, `ANVIL_PROFILE` and
`ANVIL_EXPORT_PASSPHRASE` are unset for the child. The one-time recovery key that `anvil profile create`
prints is discarded.

## What is checked, and what is not

**Why OpenAPI and not a `.anvil` bundle.** `.anvil` bundles are ZIP files with `manifest.json`,
`workspace/objects.json` and `checksums.json` (anvil `docs/adr/0005-portable-bundles.md`), but there is
no published schema for the manifest or the objects file, and the bundle `format_version` already
changed (the ADR's format 1; Anvil 1.0.0 exports `format_version: 2`, observed). Hand-authoring a bundle
would depend on undocumented internals, so Bastion does not ship one. Bastion ships OpenAPI documents and
imports them with `anvil import-spec --new-workspace --file …` (`crates/anvil-cli/src/specs_load.rs:36-61`).
Anvil turns each OpenAPI server into an environment holding `baseUrl` and writes every request URL as
`{{baseUrl}}<path>` (`docs/import.md:815-817`; `crates/anvil-import/src/openapi/mod.rs:362-436,1193-1203`);
the script then runs `anvil env set <workspace> baseUrl <--base-url>` (`crates/anvil-cli/src/env.rs:57-88`).

**Limitation: no assertions.** OpenAPI import generates no assertions (only the MCP importer does), and
the CLI has no command that adds one. Pass/fail therefore comes from Anvil's failure dimensions
(`docs/runner.md:112-125`): *transport* (no complete response), *application* (HTTP ≥ 400) and
*assertions*. Status codes are still recorded per step in the JSON report
(`.iterations[].steps[].http_status`).

| Suite | Requests | `--fail-on` | Passes when |
|---|---|---|---|
| bundled proxy (`--base-url`) | `GET /ferrum-bastion-acceptance-probe` | `transport` | the proxy listener accepted the connection (and, for https, a TLS handshake the client trusts) and returned a complete HTTP response of any status |
| admin health (`BASTION_ANVIL_ADMIN_URL`) | `GET /live`, `GET /health` | default (all three) | both answer < 400; `/health` answers 503 while Edge is starting, draining or (data plane) stale |
| custom (`BASTION_ANVIL_OPENAPI`) | every operation of the document | default (all three), or `BASTION_ANVIL_FAIL_ON` | every request completes with HTTP < 400; since Anvil 1.2.0 a redirect it did not follow (refused, or past the limit) also fails |

The bundled proxy suite cannot prove that any customer route works: Bastion never creates gateway
routes (ADR-0005), so it knows none. Ferrum Edge answers an unrouted path with 404 (no `via` header), which
is why that suite counts only the transport dimension. It also cannot prove the responder is Ferrum Edge.
Edge's probes live on the admin listener, which binds `127.0.0.1` by default, so the admin suite only runs
where that address is reachable and only when `BASTION_ANVIL_ADMIN_URL` is set.

## Optional environment

For your own calls of the script. `ferrum-bastion` hands on only `BASTION_ANVIL_OPENAPI`, and only for a load
test (`products.anvil.load.enabled` with `--allow-load-test`).

| Variable | Effect |
|---|---|
| `ANVIL_BIN` | path of the `anvil` binary (default: `anvil` on `PATH`) |
| `BASTION_ANVIL_OPENAPI` | OpenAPI/Swagger document that replaces the bundled proxy suite, e.g. one listing migrated routes. Use document-level `servers` only (or none): path- and operation-level servers override `baseUrl` (`docs/import.md:836-837`), so `ferrum-bastion` refuses a document that has them, and one with a path that does not start with `/`. Give every parameter an example. Header parameters are sent as request headers, `Host` included (verified over HTTP/1.1 and HTTPS). Required for `--load`. |
| `BASTION_ANVIL_FAIL_ON` | `transport`, `application`, `assertions` (comma list) for the proxy or custom suite. Example: `transport` when 401/403/404 answers are expected and you inspect `http_status` in the JSON report yourself. |
| `BASTION_ANVIL_ADMIN_URL` | Edge admin listener base URL; enables the admin health suite. |
| `BASTION_ANVIL_CA_FILE` | PEM CA bundle trusted **instead of** the system store, for evaluation gateways with a private or self-signed CA. Exported to anvil as `SSL_CERT_FILE` (and `SSL_CERT_DIR` unset). This relies on rustls-native-certs 0.8.5 (`Cargo.lock`), which Anvil loads in `crates/anvil-transport/src/tls.rs:84-90` and which reads only `SSL_CERT_FILE`/`SSL_CERT_DIR` when they are set; Anvil's own docs do not describe it. Anvil has no CLI command that creates a workspace TLS profile. Verification is never disabled. |

## Load testing

Only with `--load --i-am-authorized --vus N --duration S --max-rps R`, only with `BASTION_ANVIL_OPENAPI`
(the bundled probe path answers 404, which Anvil counts as a failed unit), and only after acceptance
passed. Bastion's caps are stricter than Anvil's (5,000 VUs, 100,000/s, 24 h; `docs/load.md:662-668`):

| Flag | Cap | Anvil mapping (`crates/anvil-cli/src/specs_load.rs:222-256,262-275`) |
|---|---|---|
| `--vus N` | 1-500 | `anvil load create --max-in-flight N`: at most N iterations in flight; arrivals beyond it are dropped and counted (`docs/load.md:184-185`) |
| `--duration S` | 1-3600 | `--duration S` (held, no ramp) |
| `--max-rps R` | 1-10000 | open workload `--rate floor(R / K)`, K = requests in the suite (each iteration chains every request once, at most 64), so requests per second ≤ R |
| `--i-am-authorized` | required | `anvil load run … --i-am-authorized` (without it anvil exits 3, `specs_load.rs:426-431`) |

Anvil's closed workload (`--vus`) has no rate limit, so it is not used: a cap on requests per second can
only be enforced with the open arrival-rate workload. The plan also sets `--abort-failure-pct 25` (abort
when more than 25 % of units fail over 10 s).

**Redirects are followed, also to other hosts.** For an imported request Anvil follows up to 10 redirects
(`crates/anvil-domain/src/settings.rs:77-81`), in the acceptance run and in the load test, and its CLI has no
switch that turns this off (`--no-follow-redirects` exists for `anvil add` only). A route that answers with a
redirect to another host can send the load there, and `--max-rps` does not count followed redirects. Leave such a
route out of the document, unless you may load-test that host too.
