# Migration onboarding integration test: results

Real run of [`run.sh`](run.sh) against [`integrations/migration/onboard.sh`](../../../integrations/migration/onboard.sh).
Everything below is copied from `.work/run/results.txt` and the per-case outputs of that run. Nothing is
estimated.

## Suite 2027.01.0, 2027-01-01

| | |
|---|---|
| Bastion | commit `3234346`, `BASTION_BIN` = its release build |
| Host | macOS on Apple silicon; Docker 29.5.2, linux/arm64 |
| ferrum-migrate | `ferrum-migration 1.7.0 (Ferrum Edge reference 4b510626b22c)` from PyPI, fixtures from the v1.7.0 checkout (commit `900a7b1cebe7e187d0dae33f0ada2cc815c3489d`) |
| Edge image | `docker.io/ferrumedge/ferrum-edge@sha256:e64576587891c0a674c8c998f2ad932443ecb86c7e76eb40bafa4fdc15c2da69` (1.7.0) |
| GitForgeOps image | `docker.io/ferrumedge/ferrum-edge-git-forge-ops@sha256:cefa22add2cf10b8cb77ca8245c3ec8de2f648872ab1dd4ebe2cd6f216a56584` (1.7.0) |
| Anvil | 1.7.0, published macOS arm64 program |

| Started (UTC) | Anvil | Result |
|---|---|---|
| 2027-01-01T01:47:20Z | `ANVIL_BIN` set: all cases A to Q | exit 1: 93 PASS, 3 FAIL, all in case N. Port 18190 was in use by another test stack on the machine, so its evaluation container did not start |
| 2027-01-01T01:53:41Z | the same, with that stack gone | exit 0, 96 PASS, `failures: 0`, 98 s |

## Suite 2026.12.3, 2026-12-30

| | |
|---|---|
| Bastion | commit `4ef97bf`, `BASTION_BIN` = its release build |
| Host | macOS on Apple silicon; Docker 29.5.2, linux/arm64 |
| ferrum-migrate | `ferrum-migration 1.6.0 (Ferrum Edge reference 2c97e5870c91)` from PyPI, fixtures from the v1.6.0 checkout (commit `c8e055029f2039feb5ded97f72843b392574e732`) |
| Edge image | `docker.io/ferrumedge/ferrum-edge@sha256:ee8f41fba300e079d6955a0a88442904db18722513c74c68d3636b6e3099e076` (1.6.0) |
| GitForgeOps image | `docker.io/ferrumedge/ferrum-edge-git-forge-ops@sha256:c51a91d27a6a1198c2300fd178c6e88ec80871d0661cee61de28492699e24f83` (1.6.0) |
| Anvil | 1.6.0, published macOS arm64 program |

| Started (UTC) | Anvil | Result |
|---|---|---|
| 2026-12-30T13:46:38Z | `ANVIL_BIN` set: all cases A to Q | exit 0, 96 PASS, `failures: 0`, 94 s |

## Suite 2026.12.2, 2026-12-29

| | |
|---|---|
| Bastion | commits as below, `BASTION_BIN` = the release build of each. At `da42ad4` the suite's Anvil entry was a stand-in, which that run did not use |
| Host | macOS on Apple silicon; Docker 29.5.2, linux/arm64 |
| ferrum-migrate | `ferrum-migration 1.5.0 (Ferrum Edge reference bb0ac8d7ef7b)` from PyPI, fixtures from the v1.5.0 checkout (commit `8f8cd20631742f27e1c3cccc36e0fcd380d073f6`) |
| Edge image | `docker.io/ferrumedge/ferrum-edge@sha256:12751507a8188894a3362439aa1eb3333bc90abddc6d4d5337608fe0fe34aa12` (1.5.0) |
| GitForgeOps image | `docker.io/ferrumedge/ferrum-edge-git-forge-ops@sha256:213546cc1280539a9132c2318e1f20e1a390cb0ad3743fed12f4cf9d371e9428` (1.5.0) |
| Anvil | 1.5.0, published macOS arm64 program (second run); not published yet at the first |

| Started (UTC) | Commit | Anvil | Result |
|---|---|---|---|
| 2026-12-29T12:03:21Z | `da42ad4` | not given: cases G, N, O and P skipped | exit 0, 80 PASS, `failures: 0`, 72 s |
| 2026-12-29T14:32:59Z | `cac0e48` | `ANVIL_BIN` set: all cases A to Q | exit 0, 96 PASS, `failures: 0`, 93 s |

The 96th check is new: in case G the cutover plan names the version of the Anvil that ran.

## Suite 2026.12.1, 2026-12-26

| | |
|---|---|
| Bastion | commit `0a7ff9e`, `BASTION_BIN` = its release build |
| Host | macOS on Apple silicon; Docker 29.5.2, linux/arm64 |
| ferrum-migrate | `ferrum-migration 1.4.0 (Ferrum Edge reference 51db83be5d13)` from PyPI, fixtures from the v1.4.0 checkout (commit `095d90f008ca62b10c0732fecd26a97ce6744e1e`) |
| Edge image | `docker.io/ferrumedge/ferrum-edge@sha256:94967df3c530313b8b5407debb1c3aafd16c72c265611a59d3aaad7854301973` (1.4.0) |
| GitForgeOps image | `docker.io/ferrumedge/ferrum-edge-git-forge-ops@sha256:a40290dce4a78b0cc2134f33aaff72ff18acf0932e03a256102d2411cfac5b13` (1.4.0) |
| Anvil | 1.4.0, published macOS arm64 program |

| Started (UTC) | Anvil | Result |
|---|---|---|
| 2026-12-26T03:44:47Z | not given: cases G, N, O and P skipped | exit 0, 80 PASS, `failures: 0`, 75 s |
| 2026-12-26T03:46:02Z | `ANVIL_BIN` set: all cases A to Q | exit 0, 95 PASS, `failures: 0`, 94 s |

What differs from the older runs below:

- Case I: `gitforgeops validate` accepts the imported trees of all examples (NGINX, both Traefik files, Envoy,
  Istio and Kong). GitForgeOps 1.0.1 refused every proxy with a `retry` policy.
- Case D: without `ferrum.env`, validation fails with `FERRUM_ADMIN_JWT_SECRET is required in database/cp mode`.

The sections below record the runs with suite 2026.12.0.

## Environment

| | |
|---|---|
| Date | 2026-12-06 (local), run started 2026-12-07T00:13Z |
| Host | macOS on Apple silicon; Docker 29.5.2, linux/arm64 |
| ferrum-migrate | `ferrum-migration 1.0.1 (Ferrum Edge reference a2974b9f1594)`, fixtures from the v1.0.1 checkout (commit `77d5f430e4c46913db709c200ed7e820552c95e2`) |
| Edge image | `docker.io/ferrumedge/ferrum-edge@sha256:c86003cf66cf4906e9c9753f6570525c9b5a477b32eeebdf313a1821e9bce631` (catalog, Edge 1.0.1) |
| GitForgeOps image | `docker.io/ferrumedge/ferrum-edge-git-forge-ops@sha256:3342387dbd1357fc6cd0d033814b403b5622be1053c523c536e8401abc6d5dd6` (catalog, 1.0.1) |
| Anvil | 1.0.0 `anvil-cli-1.0.0-aarch64-apple-darwin`, SHA256 checked against the release `SHA256SUMS` (see tests/integration/anvil/RESULTS.md) |
| Stub backends | `python:3.13-alpine@sha256:7984cf56ceaddebe4fefeb75d64000b9f45d8b77b11a09b24524da6cdc3af0c8` on network `bastion-mig-it-backends` (10.0.0.0/24), standing in for the backends the fixtures name |

## Command

```bash
S=<scratch dir with the tool environments>
PATH="$S/venv-migration/bin:$PATH" \
PYTHON_YAML="$S/venv-migration/bin/python" PYTHON_JSONSCHEMA="$S/venv-tools/bin/python" \
ANVIL_BIN="$S/anvil/x/anvil-cli-1.0.0-aarch64-apple-darwin/anvil" \
BASTION_BIN="$PWD/target/release/ferrum-bastion" \
  tests/integration/migration/run.sh --migration-checkout "$S/rel/ferrum-migration"
```

Result: **exit 0, 33 PASS, `failures: 0`**, about 26 s (cases A-I). Re-run 2026-12-07T01:27Z with case J added
(`BASTION_BIN` = the ferrum-bastion 0.1.0 release build of this branch): **exit 0, 41 PASS, `failures: 0`**, 31.5 s. The trap removed every container and network it
created (checked with `docker ps -a` and `docker network ls` afterwards). The suite was re-run at
2026-12-07T00:29Z, after the cutover-plan wording about the GitForgeOps hand-off changed, with identical
results. Final re-run 2026-12-07T03:18Z with `BASTION_BIN` = the release build of Bastion commit
`0b5f466`: **exit 0, 41 PASS, `failures: 0`**, 31 s; afterwards `docker ps -a` and `docker network ls`
showed no container or network of the run. Re-run 2026-12-07T04:58Z with `BASTION_BIN` = the release build of
commit `a5aae83` (Compose ownership checks before `up` and `down`): **exit 0, 41 PASS, `failures: 0`**, 32 s.
Re-run 2026-12-07T06:02Z with the release build of commit `6bfc463` (deployment records; Compose
networks and volumes matched by name): **exit 0, 41 PASS, `failures: 0`**, 32 s. Re-run
2026-12-07T06:55Z with the release build of commit `a0652bd` (Compose configured only from
`bastion.env`; records kept for kept data): **exit 0, 41 PASS, `failures: 0`**, 32 s. Re-run
2026-12-07T07:58Z with the release build of commit `0b9c50f` (deployment records written before
the first step; run start journaled): **exit 0, 41 PASS, `failures: 0`**, 32 s. Re-run
2026-12-07T08:53Z with the release build of commit `38cbfe1` (under-lock identity and evidence
checks, scoped renders, resume render digest): **exit 0, 41 PASS, `failures: 0`**, 32 s. Re-run
2026-12-07T09:26Z with the release build of commit `5a525a3` (legacy app render preservation on
provision, infra render preservation on deploy, `serde_json` 1.0.157): **exit 0, 41 PASS,
`failures: 0`**, 33 s. Re-run 2026-12-07T10:07Z with the release build of commit `6aaf581` (round-7
destroy, legacy upgrade, Ansible zero-host guard, OpenTofu/Helm env and CI promotion history
fixes): **exit 0, 41 PASS, `failures: 0`**, 33 s. Re-run 2026-12-07T10:48Z with the release build
of commit `b3bb06b` (round-8 BST-5210 refinement, VM host coverage, K8s generated secret reuse,
durable legacy record upgrade, post-destroy retry and CI release serialization): **exit 0, 41 PASS,
`failures: 0`**, 32 s. Re-run 2026-12-07T11:30Z with the release build of commit `3f94852` (round-9
VM host retirement, pre-deploy external-inventory recording, Ansible role coverage, K8s generated-key
additions, immediate identity-bound `infra-destroy-apply`, pipeline freshness checks and Terraform
hardening): **exit 0, 41 PASS, `failures: 0`**, 32 s. Re-run 2026-12-07T12:10Z with the release
build of commit `5468053` (round-10 VM `--limit` pinning, `host_id` machine-identity binding,
last-host retirement, K8s managed-key tracking, backend-bound `infra-destroy-apply`, plan state-dir
normalization, GitLab Deployments API freshness and Terraform plan fixes): **exit 0, 41 PASS,
`failures: 0`**, 32 s. Re-run 2026-12-07T12:46Z with the release build of commit `e0c0697`
(round-11 `--accept-vm-host-id` adoption, pre-mutation `identify.yml` and `bastion_allowed_hosts`
guards, inline VM teardown/retire hardening, absent-Secret `BST-6113`, `backend.tf`-hashed
`infra-destroy-apply`, Compose `renderDigest` state-dir normalization, and GitLab executed-status
filtering): **exit 0, 41 PASS, `failures: 0`**, 28 s. Re-run 2026-12-07T13:27Z with the release
build of commit `11f3b72` (round-12 safe `--accept-vm-host-id` persistence, guarded `remove.yml`
refresh and strict external-inventory destroy pinning, fresh-runner Nexus prior-use `BST-6113` and
data-keeping `ferrum-nexus-credentials` retention, effective `backend.tf` local-state check,
space-safe plan normalization, and GitLab `started_at` filtering): **exit 0, 41 PASS,
`failures: 0`**, 28 s. Re-run 2026-12-07T13:57Z with the release build of commit `1142c82`
(round-13 real `--state-dir` Nexus build-record lookup in `plan`, data-keeping
`ferrum-postgres-credentials` and `ferrum-nexus-key-marker` retention, authoritative last-host
retirement, `site.yml` full-host coverage, legacy Ansible `roles/` refresh, interpolated local
backend paths, and stack-dir-resolved `kubernetes.kubeconfig`): **exit 0, 41 PASS,
`failures: 0`**, 27 s. Re-run 2026-12-07T14:37Z with the release build of commit `f77cc8f`
(round-14 `vmHostsRetired` persistence across follow-up destroys, legacy `ferrum-nexus-key-marker`
backfill and missing-key cluster probes, `--delete-data` preservation on PVC delete failure or
referenced external Nexus DB, managed-DB URL fallback preservation, rendered Kubernetes `README.md`
`--kubeconfig`, and portable parent-relative `kubeconfig` in `plan`): **exit 0, 41 PASS,
`failures: 0`**, 32 s. Re-run 2026-12-07T15:20Z with the release build of commit `4983594`
(round-15 `nexusStorage` persistence across dropped Nexus, non-blocking referenced-DB keep on
managed database blueprints, target-bound local key recovery via marker SHA-256 fingerprint and
per-target `DeploymentRecord`, post-delete unowned PVC verification, primary Postgres Secret
non-empty password check, `vmHostsRetired` preserved across `provision`, standalone Kubernetes
`uninstall.sh`, portable parent-relative VM inventory paths, and GitLab token header file): **exit
0, 41 PASS, `failures: 0`**, 32 s. Re-run 2026-12-07T15:48Z with the release build of commit
`90f4f8c` (round-16 surviving PostgreSQL PVC protecting managed-PG Nexus credentials/marker, sticky
legacy unknown Nexus storage backfill, shared literal `CONTEXT` preamble in `uninstall.sh`,
cryptographic `secretFingerprints` target binding, historical Nexus marker backfill independent of
stack key declaration, omitted `.data`/empty value recovery, and label-independent PVC prior-use
probes on deploy): **exit 0, 41 PASS, `failures: 0`**, 33 s. Re-run 2026-12-07T16:19Z with the
release build of commit `f47c2b9` (round-17 monotonic `nexusStorages` history, render-less legacy
kept-data Nexus backfill, authoritative live marker/fingerprint key protection, per-target
Kubernetes Secret/Certificate scoping, managed-PG Nexus prior-use detection on restored Postgres
PVCs, and retained `DeploymentRecord` while cluster data survives `--delete-data`): **exit 0, 41
PASS, `failures: 0`**, 32 s. Re-run 2026-12-07T16:42Z with the release build of commit `ebb714f`
(round-18 first-time Nexus enablement on existing managed-PostgreSQL deployments, in-cluster
`ferrum-nexus-key-marker` `data.storage`, deployed `nexus-key-source` and `managed-db-url` Secret
annotations, checked `bastion-deploy.sh` plan normalization, and Flux `GitRepository` path
inclusions): **exit 0, 41 PASS, `failures: 0`**, 32 s. Re-run 2026-12-07T17:12Z with the release
build of commit `d3c64fc` (round-19 pre-storage marker upgrade and synthesized-render isolation,
PVC-UID and `BASTION_DATABASES` verification for first-time Nexus enablement, `bastion-postgres`
`lifecycle.postStart` database reconciliation, release-checked pre-marker external-key opt-out,
fail-closed fallback ownership probe, safe referenced-to-managed PostgreSQL URL transition, and
apostrophe-preserving Compose dotenv quoting): **exit 0, 41 PASS, `failures: 0`**, 32 s. Re-run
2026-12-07T17:45Z with the release build of commit `7f3c2b8` (round-20 destroy-only staging
isolation, creation-only `postgres_pvc_uid` and live `pg_database` catalog check, foreign
replacement Nexus credentials Secret protection, `db-ownership` pod rollout annotation, and
single-budget `bastion-postgres` `startupProbe` reconciliation): **exit 0, 41 PASS,
`failures: 0`**, 32 s. Re-run 2026-12-07T18:07Z with the release build of commit `f647199`
(round-21 destroy-marker provenance across deploy/retry, fresh-runner `unknown-legacy` marker
preservation, relative local-backend destroy working directory, and transient PVC UID read-error
tolerance): **exit 0, 41 PASS, `failures: 0`**, 32 s. Re-run 2026-12-07T18:27Z with the release
build of commit `9c6fdd2` (round-22 established vs pending Nexus history, pre-marker live key
`unknown-legacy` initialization, confirmed-ownership marker retention before namespace deletion,
target-bound fingerprint verification on live Nexus Secrets, and honest cloud-qualification
time-budget/billing guidance): **exit 0, 41 PASS, `failures: 0`**, 32 s. Re-run 2026-12-07T18:46Z
with the release build of commit `f24eee2` (round-23 typed marker retention on fresh runners,
pre-marker live Nexus check before destroy retention, unanimous local fingerprint agreement, AWS
VPC CIDR capacity validation, and complete curl exit-status check in cloud qualification probe):
**exit 0, 41 PASS, `failures: 0`**, 32 s.

## Cases

| Case | What | Result |
|---|---|---|
| A | NGINX example, steps 1-8, container deploy, curl acceptance against stub backends (`--eval-network`) | exit 0; every step output written; cutover plan has the approval gates; only `443/tcp -> 127.0.0.1:18543` published |
| B | Same input, no backends reachable | exit 7, as expected; 2 FAIL rows with `X-Gateway-Error: connection_failure` |
| C | Kong example without `--accept-review-required` | exit 4, as expected; nothing validated or deployed |
| D | Edge image environment-precedence issue | without `ferrum.env`, validate exit 1: `Settings validation failed: FERRUM_ADMIN_JWT_SECRET is required in database/cp/dp mode`; with it, Edge logs `FERRUM_PROXY_HTTP_PORT=0 — plaintext HTTP proxy listener disabled` |
| E | Generated `ferrum-stack.yaml` against `schemas/ferrum-stack.v1alpha1.schema.json` | valid |
| F | Source files unchanged (sha256 before = after) | NGINX `0c583df0…faa8`, Kong `d2845ac9…5f6f`: unchanged |
| G | NGINX example with Anvil acceptance (`run-acceptance.sh`, generated OpenAPI suite) | exit 0; `summary.json` `exitCode: 0`, suite `custom`, `proxyFailOn: transport`; 9/9 routes non-5xx |
| H | Kong example with `--accept-review-required` (plaintext listener, Host routing, refused route) | exit 0; refused placeholder `kong-legacy-admin-refused` answered 503; stack schema-valid; settings expressible by `ferrum-stack.yaml` |
| I | Hand-off: `gitforgeops import --from-file` of case A's `resources.yaml`, then `gitforgeops validate` | `Imported: 9 proxies, 0 consumers, 1 upstreams, 13 plugin_configs`; validate exit 0, `Validation passed.` |
| I (Traefik, Envoy, Istio, Kong; added 2026-12-14 for #39) | Same hand-off for the other bundled examples that `ferrum-migrate convert` (exit 4) produces | import exit 0 for each (Istio and Kong with `--allow-plaintext-plugin-config request_transformer`); Traefik `dynamic.toml` (1 proxy) and `dynamic.yaml` (6 proxies) validate (exit 0); `gitforgeops validate` exit 1 for Envoy, Istio and Kong: `proxies[N].retry.backoff: invalid type: map, expected a Value::Tagged enum` (Envoy `proxies[5]`, Istio `proxies[1]`, Kong `proxies[4]`; GitForgeOps #800, fixed after v1.0.1) |
| J | Kong example through `--deploy-via bastion`: `ferrum-bastion lock` + `deploy --env evaluation`, curl acceptance, `--teardown-after` runs `ferrum-bastion destroy` | exit 7, as expected: `kong-orders-api` 401, refused placeholder 503 and the exact guard 404 PASS; the two routes whose stub backends are not on the Bastion project network answer 502 `connection_failure`; no container of `it-j-mig-eval` left |
| N | Kong example with `--accept-review-required` and `--acceptance anvil` (added for #41) | exit 0; Anvil carried 4 routes, the refused placeholder `kong-legacy-admin-refused` was probed with curl and answered 503; one results row per route |
| O | Two Kong services on the same path `/orders/` by host (second backend port closed) plus `/pay/`, `--acceptance anvil` (added for #40) | exit 7, as expected: `kong-green-orders` 502 `connection_failure` FAIL, `kong-blue-orders` 200 and both guards 404 PASS (curl, shared path); `kong-pay` 200 and its guard 404 PASS through Anvil; one results row per route. Control with the second backend healthy: exit 0, `kong-green-orders` 200 |
| P | Traefik `dynamic.toml` example (only a refused placeholder), `--acceptance anvil` (added for #41) | exit 0; generated suite empty, Anvil not run; `traefik-api-refused` answered 503 |

Cases G, N, O and P were run on 2026-12-14 for #40/#41 (Anvil 1.1.0 CLI built from source, ferrum-migration
1.0.1, Edge 1.0.1 catalog image; only these cases, with the network and host ports renamed to avoid other
runs on the same Docker host, `http_proxy` pointing at a closed port and a `.curlrc` with `fail` to show the
curl probes ignore both): 18 PASS, `failures: 0`. Case G still sent all 9 routes through Anvil.

### Case A: route probes (`06-acceptance/results.tsv`)

| Route | Status | Probe | Expect | Result | HTTP |
|---|---|---|---|---|---|
| nginx-example-com-api | migrated | `/api/` | non-5xx | PASS | 200 |
| nginx-example-com-internal | migrated | `/internal/` | non-5xx | PASS | 200 |
| nginx-example-com-healthz | terminated | `/healthz` | non-5xx | PASS | 200 |
| nginx-example-com-uploads | migrated | `/uploads/` | non-5xx | PASS | 200 |
| nginx-example-com-private | terminated | `/private/` | non-5xx | PASS | 403 |
| nginx-example-com-{api,internal,uploads,private}-bare | exact guards | `/api` … | non-5xx | PASS | 404 |

`/internal/` answers 200 here because the probe enters from the evaluation network (10.0.0.0/24), which the
source's `allow 10.0.0.0/8; deny all;` admits. In case B, where the probe enters from Docker's default network, it answers 403.

### Case B: unreachable backends

| Route | Result | HTTP | X-Gateway-Error |
|---|---|---|---|
| nginx-example-com-api | FAIL | 504 | `connection_failure` |
| nginx-example-com-uploads | FAIL | 502 | `connection_failure` |
| other 7 routes (no backend call, or access-denied) | PASS | 200/403/404 | - |

### Case H: Kong with review accepted

| Route | Status | Probe | Expect | Result | HTTP |
|---|---|---|---|---|---|
| kong-orders-api | migrated | `/orders/` | non-5xx | PASS | 401 (key-auth; credentials withheld by design) |
| kong-catalog-public | migrated | `shop.example.com/catalog/` | non-5xx | PASS | 200 |
| kong-legacy-admin-refused | refused | `/admin/` | 503 | PASS | 503 |
| kong-legacy-root | migrated | `/` | non-5xx | PASS | 200 |
| kong-catalog-public-bare | exact guard | `shop.example.com/catalog` | non-5xx | PASS | 404 |

The conversion summary for H recorded 3 error caveats (`kong-basicauth-credentials`,
`prefix-string-siblings`, `route-refused`). The onboarding summary records that review-required output was
accepted for evaluation only.

### Case I notes

- Import needed `--allow-plaintext-plugin-config response_transformer`. The three values it lists are
  `rules[].key` header names (`strict-transport-security`), reviewed as not credentials.
- `gitforgeops validate` printed `Validation passed.`, then said it had withheld the validator's diagnostic
  stream (its redaction guard). The exit code was 0.
- Upstream documents `import --from-file` for gateway backup files, not for ferrum-migration output. This
  case shows that it works on the NGINX example. It is not a supported-pairing claim.
- The Traefik, Envoy, Istio and Kong rows were run by hand on 2026-12-14 (ferrum-migration 1.0.1, the catalog
  GitForgeOps 1.0.1 image, `--network none`). Each fails on the one proxy that carries a `retry` policy
  (`envoy-users`, `istio-cart-canary`, `kong-orders-api`): GitForgeOps 1.0.1 writes `retry.backoff` as a
  map on import, which its validator rejects. Removing the retry policy would make validation pass but
  changes runtime behaviour, so the guide forbids it.

## Not tested

- **`--deploy-via bastion` with every backend reachable.** Case J proves the Bastion path (lock, deploy,
  acceptance through Edge, destroy), but the stub backends cannot join the compose project network Bastion
  creates, so two routes answer 502 by design. The NGINX example is refused for the Bastion path: its source
  disables the plaintext listener (`FERRUM_PROXY_HTTP_PORT=0`), which the stack's compose ports cannot express.
- Traefik, Envoy and Istio inputs were checked with `ferrum-migrate check` only (table in
  docs/migration/README.md), not through steps 4-8.
- Real (non-synthetic) source configurations, and backends other than the stubs.
