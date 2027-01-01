# Anvil acceptance integration: recorded results

## Suite 2027.01.0, 2027-01-01

- Started 2027-01-01T01:47:03Z at Bastion commit `3234346`. Host: macOS (Darwin 27.2) arm64, Docker 29.5.2.
- Anvil: `anvil 1.7.0` from release `anvil-v1.7.0`, asset `anvil-cli-1.7.0-aarch64-apple-darwin.tar.gz`, checked
  against the catalog's checksum.
- Edge: `docker.io/ferrumedge/ferrum-edge@sha256:e64576587891c0a674c8c998f2ad932443ecb86c7e76eb40bafa4fdc15c2da69` (1.7.0), file mode.
- Command: `ANVIL_BIN=<anvil 1.7.0> tests/integration/anvil/run.sh`.

Result: **exit 0, 20 of 20 cases as expected**, 17 s. The cases, flags and exit codes are those of the table in
section 2.

## Suite 2026.12.3, 2026-12-30

- Started 2026-12-30T13:40:27Z at Bastion commit `4ef97bf`. Host: macOS (Darwin 27.2) arm64, Docker 29.5.2.
- Anvil: `anvil 1.6.0` from release `anvil-v1.6.0`, asset `anvil-cli-1.6.0-aarch64-apple-darwin.tar.gz`, checked
  against the catalog's checksum.
- Edge: `docker.io/ferrumedge/ferrum-edge@sha256:ee8f41fba300e079d6955a0a88442904db18722513c74c68d3636b6e3099e076` (1.6.0), file mode.
- Command: `ANVIL_BIN=<anvil 1.6.0> tests/integration/anvil/run.sh`.

Result: **exit 0, 20 of 20 cases as expected**, 15 s. The cases, flags and exit codes are those of the table in
section 2.

## Suite 2026.12.2, 2026-12-29

- Started 2026-12-29T14:32:43Z at Bastion commit `cac0e48`. Host: macOS (Darwin 27.2) arm64, Docker 29.5.2.
- Anvil: `anvil 1.5.0` from release `anvil-v1.5.0`, asset `anvil-cli-1.5.0-aarch64-apple-darwin.tar.gz`, checked
  against the release's `SHA256SUMS`.
- Edge: `docker.io/ferrumedge/ferrum-edge@sha256:12751507a8188894a3362439aa1eb3333bc90abddc6d4d5337608fe0fe34aa12` (1.5.0), file mode.
- Command: `ANVIL_BIN=<anvil 1.5.0> tests/integration/anvil/run.sh`.

Result: **exit 0, 20 of 20 cases as expected**, 16 s. The cases, flags and exit codes are those of the table in
section 2.

## Suite 2026.12.1, 2026-12-26

- Started 2026-12-26T03:48:40Z at Bastion commit `0a7ff9e`. Host: macOS (Darwin 27.2) arm64, Docker 29.5.2.
- Anvil: `anvil 1.4.0` from release `anvil-v1.4.0`, asset `anvil-cli-1.4.0-aarch64-apple-darwin.tar.gz`, checked
  against the release's `SHA256SUMS`.
- Edge: `docker.io/ferrumedge/ferrum-edge@sha256:94967df3c530313b8b5407debb1c3aafd16c72c265611a59d3aaad7854301973` (1.4.0), file mode.
- Command: `ANVIL_BIN=<anvil 1.4.0> tests/integration/anvil/run.sh`.

Result: **exit 0, 20 of 20 cases as expected**, 15 s. The cases, flags and exit codes are those of the table in
section 2.

## Suite 2026.12.0, 2026-12-06

The rest of this page records this older run.

- Date: 2026-12-06. Host: macOS (Darwin 27.2) arm64, Docker Desktop.
- Anvil: `anvil 1.0.0` from release `anvil-v1.0.0` asset `anvil-cli-1.0.0-aarch64-apple-darwin.tar.gz`.
- Edge: `docker.io/ferrumedge/ferrum-edge@sha256:c86003cf66cf4906e9c9753f6570525c9b5a477b32eeebdf313a1821e9bce631`
  (`ferrum-edge version`: `ferrum-edge 1.0.1 (aarch64-unknown-linux-gnu)`), file mode.
- Test backend: `docker.io/library/busybox@sha256:a46257e06c82ad85242d0d38077d0a52d9896389ca60a1a59d3463db586e5fa4` (httpd).
- Script under test: `integrations/anvil/run-acceptance.sh`; harness: `tests/integration/anvil/run.sh`.

## 1. Download and verification (scratch directory only)

```
$ gh release download anvil-v1.0.0 -R ferrum-edge/ferrum-anvil \
    -p anvil-cli-1.0.0-aarch64-apple-darwin.tar.gz -p SHA256SUMS -D <scratch>/anvil/dl
$ grep -F '  anvil-cli-1.0.0-aarch64-apple-darwin.tar.gz' SHA256SUMS | shasum -a 256 -c -
anvil-cli-1.0.0-aarch64-apple-darwin.tar.gz: OK
$ shasum -a 256 anvil-cli-1.0.0-aarch64-apple-darwin.tar.gz
a8242306c8c4b1fdebd977471c35549ce613508520ad95f4f435c2f5d22a044b   # equals catalog/products/anvil.yaml
$ tar -tzvf …   # anvil-cli-1.0.0-aarch64-apple-darwin/{anvil,LICENSE,LICENSE-COMMERCIAL.md,THIRD_PARTY_LICENSES.md}
$ codesign -dv …/anvil   # Signature=adhoc (linker-signed); not notarized
$ …/anvil --version
anvil 1.0.0
```

The archive was extracted into its own directory under the session scratchpad; nothing was installed
system-wide.

## 2. Integration run

```
ANVIL_BIN=<scratch>/anvil/x/anvil-cli-1.0.0-aarch64-apple-darwin/anvil tests/integration/anvil/run.sh
```

Run twice, with identical verdicts: (a) Homebrew bash 5.3 + OpenSSL 3, run `run-20261206T235409Z`;
(b) `/bin/bash` 3.2.57 + LibreSSL 3.3.6 first on `PATH` (macOS defaults), run `run-20261206T235430Z`.
Both: harness exit 0, 20/20 cases as expected. All containers and the network were removed by the trap
(`docker ps -a --filter name=bastion-anvil-it` and `docker network ls --filter name=bastion-anvil-it`
empty afterwards), and no `bastion-anvil.*` data directory was left in `$TMPDIR`.

Gateway sanity (curl, same run): `GET /acceptance/` → 200, unrouted path → 404, HTTPS with the
throwaway CA → 200.

| Case | Environment / flags | Expected | Actual | Reports written |
|---|---|---|---|---|
| no-anvil | `PATH=/usr/bin:/bin ANVIL_BIN=` | 6 | 6 | none |
| missing-base-url | no `--base-url` | 3 | 3 | none |
| bad-base-url | `http://user:pw@…` | 3 | 3 | none |
| load-without-authorization | `--load` without `--i-am-authorized` | 3 | 3 | none |
| load-vus-over-cap | `--vus 501` | 3 | 3 | none |
| load-duration-over-cap | `--duration 3601` | 3 | 3 | none |
| load-rps-over-cap | `--max-rps 10001` | 3 | 3 | none |
| load-with-bundled-suite | `--load …` without `BASTION_ANVIL_OPENAPI` | 3 | 3 | none |
| bundled-http | `--base-url http://127.0.0.1:28061` | 0 | 0 | proxy-acceptance.{html,json,junit.xml}, run-acceptance.log, summary.json |
| bundled-http-admin-health | + `BASTION_ANVIL_ADMIN_URL=http://127.0.0.1:28063` | 0 | 0 | + admin-health.{html,json,junit.xml} |
| admin-health-unreachable | admin URL on a closed port | 1 | 1 | proxy + admin reports |
| bundled-https-untrusted | `https://127.0.0.1:28062`, no CA | 1 | 1 | proxy reports |
| bundled-https-ca-file | + `BASTION_ANVIL_CA_FILE=<throwaway CA>` | 0 | 0 | proxy reports |
| custom-routes-http | `BASTION_ANVIL_OPENAPI=fixtures/sample-routes.openapi.yaml` | 0 | 0 | proxy reports |
| custom-routes-https | same + CA file, https base URL | 0 | 0 | proxy reports |
| custom-unrouted | `BASTION_ANVIL_OPENAPI=fixtures/unrouted.openapi.yaml` | 1 | 1 | proxy reports |
| custom-unrouted-fail-on-transport | + `BASTION_ANVIL_FAIL_ON=transport` | 0 | 0 | proxy reports |
| proxy-unreachable | base URL on a closed port | 1 | 1 | proxy reports |
| load-after-failed-acceptance | unrouted suite + `--load --i-am-authorized --vus 2 --duration 5 --max-rps 20` | 1 | 1 | proxy reports (load skipped) |
| load-bounded | sample suite + `--load --i-am-authorized --vus 2 --duration 5 --max-rps 20` | 0 | 0 | proxy reports + load.{csv,html,json} |

Evidence from the reports (run a):

- Bundled suite step: `{"url":"http://127.0.0.1:28061/ferrum-bastion-acceptance-probe","http_status":404,"status":"passed","failed_dimensions":["application"]}`:
  the 404 is recorded as an application failure but does not fail the step under `--fail-on transport`.
- Admin suite: `/live` 200 passed, `/health` 200 passed.
- HTTPS without the CA: `transport: failed`, "The server certificate is not trusted" (exit 1). With
  `BASTION_ANVIL_CA_FILE` (exported as `SSL_CERT_FILE`): passed.
- Custom suite over HTTPS: `/acceptance/` 200 and `/hosted/` 200. `/hosted/` is a proxy restricted to
  `hosts: [example.com]`; it only matches because the OpenAPI header parameter `Host: example.com` was
  imported and sent (a request without it gets 404).
- Unrouted custom suite: `http_status: 404`, `status: failed`, `failed_dimensions: ["application"]` → exit 1.
- Load: `anvil load create … --request <id1> --request <id2> --rate 10 --max-in-flight 2 --duration 5 --abort-failure-pct 25`
  (2 requests per iteration, so 10 iterations/s = 20 requests/s = `--max-rps`). `load.json`:
  `completion: completed`, `partial: false`, `achieved_rate_per_sec: 9.99` iterations/s, 50 iterations,
  100 sends started/completed, 0 dropped, 0 failures.
- After a failed acceptance the load phase was not started: `summary.json` `exitCodes`:
  `{"proxyAcceptance":1,"adminHealth":"not-run","load":"skipped-acceptance-failed"}`.
- JUnit: bundled suite 1 testcase / 0 failures; custom suite 2 testcases / 0 failures.
- `anvil lint-spec <file> --fail-on error` on both bundled suites and both fixtures: 0 errors (warnings
  for missing descriptions/license only). `yamllint`: clean.

## 3. Problems found while building the test (fixed, kept for the record)

- Running Edge v1.0.1 without `FERRUM_MODE=file` uses the image's `FERRUM_MODE=database`; the harness sets
  it explicitly.
- A resources document without `consumers`, `upstreams` and `plugin_configs` keys is refused by Edge
  v1.0.1 at startup ("missing field `plugin_configs`"); the fixture lists all four collections.
- macOS LibreSSL 3.3.6 writes EC keys with explicit curve parameters (Edge: "failed to parse private key")
  and signs with SHA-1 by default (Anvil/rustls: `client.tls.bad_certificate`). The harness uses
  `genpkey … -pkeyopt ec_param_enc:named_curve` and `x509 -req -sha256`.
- Host ports 28000/28443 collided with another concurrently running Bastion e2e stack; the harness now
  uses 28061-28063 and 28069 (overridable with `ANVIL_IT_*_PORT`).

## 4. What this does not show

- The Linux x86_64 and Windows CLI builds were not run (only the macOS arm64 archive was downloaded).
- No `.anvil` bundle was authored: the format has no published schema (see `integrations/anvil/README.md`).
- The bundled suite proves only that the proxy listener answers; it asserts no status code, no route
  and not that the responder is Ferrum Edge (Edge's 404 for an unrouted path carries no `via` header).
- `BASTION_ANVIL_CA_FILE` relies on the rustls-native-certs dependency honouring `SSL_CERT_FILE`, which
  Anvil does not document; it was verified here for Anvil 1.0.0 on macOS only.
