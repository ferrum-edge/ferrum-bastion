# Kubernetes e2e results (kind)

Recorded runs of `tests/e2e/kubernetes/run.sh`. Numbers are copied from the run's own
`.work/evidence/summary.md` and `timings.tsv` (whole seconds, wall clock); nothing is estimated.
CI uploads the same evidence directory (`e2e-kind-evidence` artifact).

## Environment (runs 1 to 15, suite 2026.12.0)

| Item | Value |
|---|---|
| Host | macOS, Darwin arm64 (Docker Desktop VM kernel 6.8.0-147-generic, arm64) |
| kind | v0.32.0 go1.26.3 darwin/arm64 |
| Node image | `kindest/node:v1.36.1@sha256:3489c7674813ba5d8b1a9977baea8a6e553784dab7b84759d1014dbd78f7ebd5` (Kubernetes v1.36.1, containerd 2.3.1, single control-plane node, kindnet CNI) |
| kubectl / helm | v1.37.3 / v4.2.0+g0646808 |
| Docker | 29.5.2 (containerd image store) |
| OpenSSL | 3.6.4 |
| Edge | `docker.io/ferrumedge/ferrum-edge@sha256:c86003cf66cf4906e9c9753f6570525c9b5a477b32eeebdf313a1821e9bce631` (v1.0.1), vendored chart ferrum-gateway 0.1.0 @ a2974b9 |
| Foundry | `docker.io/ferrumedge/ferrum-foundry@sha256:71f805ea4a8f4dcefaafc22ec34fedcd76ffbb629cb10447a366a07e3d5df09b` (v1.0.0) |
| Nexus | `docker.io/ferrum-bastion/nexus@sha256:d13f41e698ea555b6c48e4f92862d04977e8a14aebddb2f6dd58c7b59407ee36` (local build of ferrum-nexus 40e21d0 by `scripts/build-nexus-image.sh`) |
| PostgreSQL | `docker.io/library/postgres@sha256:f2f98726820d0342055351c6e9d36e705f5bfffb3dd53ff556325114b08afb6d` (16.16-alpine) |

Images were loaded from the local Docker store into the node and run by digest (pod `imageID`s in
`evidence/pod-images-installed.txt` match the digests above). Values: the `api-management` profile
plus `tests/e2e/kubernetes/values/*.yaml` (ClusterIP Service, oauth2-proxy and Ingress off, test
NetworkPolicy peers, Edge `FERRUM_BACKEND_ALLOW_IPS=both` + `FERRUM_DB_POLL_INTERVAL=5`, Nexus
`allowPrivateUpstreams=true`). From run 5 a second Edge release, `ferrum-edge-h3`, runs the
`gateway-http3` profile plus `values/http3/ferrum-edge.yaml`: 1 replica, ClusterIP, one file-mode
test proxy to the e2e backend, frontend TLS from the e2e CA.

## Runs

| Run | Started (UTC) | Command | Result | Assertions | Total |
|---|---|---|---|---|---|
| 1 | 2026-12-07T00:19:14Z | `tests/e2e/kubernetes/run.sh` | PASS | 29 passed, 0 failed | 130 s |
| 2 | 2026-12-07T00:22:00Z | `make e2e-kind` | PASS | 29 passed, 0 failed | 130 s |
| 3 | 2026-12-07T00:25:02Z | `make e2e-kind` (final script) | PASS | 29 passed, 0 failed | 129 s |
| 4 | 2026-12-07T00:28:08Z | `tests/e2e/kubernetes/run.sh` (independent rerun by the integrating reviewer) | PASS | 29 passed, 0 failed | 129 s |
| 5 | 2026-12-07T00:43:16Z | `make e2e-kind` (with the HTTP/3 release and assertions) | PASS | 34 passed, 0 failed | 142 s |
| 6 | 2026-12-07T00:46:53Z | `tests/e2e/kubernetes/run.sh` (independent rerun by the integrating reviewer, includes the HTTP/3 release) | PASS | 34 passed, 0 failed | 137 s |
| 7 | 2026-12-07T01:42:12Z | `tests/e2e/kubernetes/run.sh` (image loading moved to the shared `lib-images.sh`) | PASS | 34 passed, 0 failed | 136 s |
| 8 | 2026-12-07T03:19:07Z | `tests/e2e/kubernetes/run.sh` at commit `0b5f466` (the `bastion-postgres` claim template carries `commonLabels`) | PASS | 34 passed, 0 failed | 136 s |
| 9 | 2026-12-07T04:58:46Z | `tests/e2e/kubernetes/run.sh` at commit `a5aae83` (review round 1 fixes: optional Nexus bootstrap token reference, gateway chart path written once; [record 2](../../../docs/qualification/2026-12-07-local-2.md)) | PASS | 34 passed, 0 failed | 142 s |
| 10 | 2026-12-07T06:03:22Z | `tests/e2e/kubernetes/run.sh` at commit `6bfc463` (review round 2 fixes; [record 3](../../../docs/qualification/2026-12-07-local-3.md)) | PASS | 34 passed, 0 failed | 136 s |
| 11 | 2026-12-07T06:56:17Z | `tests/e2e/kubernetes/run.sh` at commit `a0652bd` (review round 3 fixes; [record 4](../../../docs/qualification/2026-12-07-local-4.md)) | PASS | 34 passed, 0 failed | 135 s |
| 12 | 2026-12-07T08:00:33Z | `tests/e2e/kubernetes/run.sh` at commit `0b9c50f` (review round 4 fixes; [record 5](../../../docs/qualification/2026-12-07-local-5.md)) | PASS | 34 passed, 0 failed | 138 s |
| 13 | 2026-12-07T08:53:52Z | `tests/e2e/kubernetes/run.sh` at commit `38cbfe1` (review round 5 fixes; [record 6](../../../docs/qualification/2026-12-07-local-6.md)) | PASS | 34 passed, 0 failed | 143 s |
| 14 | 2026-12-07T17:12:51Z | `tests/e2e/kubernetes/run.sh` at commit `d3c64fc` (review round 19 fixes: `bastion-postgres` `lifecycle.postStart` database reconciliation; [record 20](../../../docs/qualification/2026-12-07-local-20.md)) | PASS | 34 passed, 0 failed | 137 s |
| 15 | 2026-12-07T17:38:46Z | `tests/e2e/kubernetes/run.sh` at commit `7f3c2b8` (review round 20 fixes: `bastion-postgres` integrated `startupProbe` + live `postgres-add-database` on existing PVC; [record 21](../../../docs/qualification/2026-12-07-local-21.md)) | PASS | 36 passed, 0 failed | 141 s |
| 16 | 2026-12-26T03:44:41Z | `make e2e-kind` at commit `0a7ff9e` (suite 2026.12.1; [record](../../../docs/qualification/2026-12-26-local.md)) | PASS | 39 passed, 0 failed | 175 s |
| 17 | 2026-12-29T12:03:44Z | `make e2e-kind` at commit `da42ad4` (provisional suite 2026.12.2; [record](../../../docs/qualification/2026-12-29-local.md)) | PASS | 39 passed, 0 failed | 167 s |
| 18 | 2026-12-29T14:36:41Z | `make e2e-kind` at commit `cac0e48` (suite 2026.12.2 as released; [record](../../../docs/qualification/2026-12-29-local.md)) | PASS | 39 passed, 0 failed | 167 s |
| 19 | 2026-12-30T13:39:40Z | `make e2e-kind` at commit `4ef97bf` (suite 2026.12.3; [record](../../../docs/qualification/2026-12-30-local.md)) | FAIL | none: PostgreSQL never became ready, because the machine had no room for a second kind cluster | 342 s |
| 20 | 2026-12-30T14:09:59Z | the same, with the other cluster stopped | PASS | 39 passed, 0 failed | 162 s |
| 21 | 2027-01-01T01:56:00Z | `make e2e-kind` at commit `3234346` (suite 2027.01.0; [record](../../../docs/qualification/2027-01-01-local.md)) | PASS | 39 passed, 0 failed | 167 s |

Run 16 used the same host, tools and node image as the table above, with the images of suite 2026.12.1:

| Image | Digest |
|---|---|
| Edge 1.4.0, vendored chart `ferrum-gateway-v1.4.0` | `sha256:94967df3c530313b8b5407debb1c3aafd16c72c265611a59d3aaad7854301973` |
| Foundry 1.4.0 | `sha256:5d07d1a0facb942d0ed51781f0e815356f8e72f5aa36ff703085745de8815fe1` |
| Nexus 1.4.0, local build of `0cbc43c` | `sha256:bdde20455c3793b48b31964b6013a971c7f620cc26bf916236589005f0489d4c` |
| PostgreSQL 16.16-alpine | `sha256:e7642ac3e515e24afb33f63eb6a21f3326e4c0ae6110129f5ef206ee48502c93` |

It ran beside the other suites of its record, so its phase times are not comparable with the ones below. Its 39
assertions are the 36 of run 15 and three for a redeployment of hand-scaled workloads
(`redeploy-after-hand-scale-succeeds`, `redeploy-restores-hand-scaled-replicas`,
`redeploy-release-is-server-side-applied`).

Runs 17 and 18 used the same host, tools and node image, and have the same 39 assertions. Their images are those of suite
2026.12.2. In run 17 the suite's Anvil entry was provisional; this test does not use Anvil.

| Image | Digest |
|---|---|
| Edge 1.5.0, vendored chart `ferrum-gateway-v1.5.0` | `sha256:12751507a8188894a3362439aa1eb3333bc90abddc6d4d5337608fe0fe34aa12` |
| Foundry 1.5.0 | `sha256:8cb67683cf25e9f00e2332bcc50cc6b47b63c70b24bc674cbd95527a178e4167` |
| Nexus 1.5.0, local build of `8dc73e8` | `sha256:e6f64dcc4205905a78309254421295a30bfa03fe5c4b9be31629b5158b4b1d96` |
| PostgreSQL 16.16-alpine | `sha256:e7642ac3e515e24afb33f63eb6a21f3326e4c0ae6110129f5ef206ee48502c93` |

Runs 19 and 20 used the same host, tools and node image too. Run 20 has the same 39 assertions. Their images are those of
suite 2026.12.3:

| Image | Digest |
|---|---|
| Edge 1.6.0, vendored chart `ferrum-gateway-v1.6.0` | `sha256:ee8f41fba300e079d6955a0a88442904db18722513c74c68d3636b6e3099e076` |
| Foundry 1.6.0 | `sha256:956b4758726fec5ba00a5ea947b5ce7343683bfffe2f877b17cdbbb113522d24` |
| Nexus 1.6.0, local build of `b055ae5` | `sha256:09ea943331a1214136ddd1668efc79103a12c4f5fdf47c55e23370af602e6db2` |
| PostgreSQL 16.16-alpine | `sha256:e7642ac3e515e24afb33f63eb6a21f3326e4c0ae6110129f5ef206ee48502c93` |

Run 21 used the same host, tools and node image, and has the same 39 assertions. Its images are those of suite 2027.01.0:

| Image | Digest |
|---|---|
| Edge 1.7.0, vendored chart `ferrum-gateway-v1.7.0` | `sha256:e64576587891c0a674c8c998f2ad932443ecb86c7e76eb40bafa4fdc15c2da69` |
| Foundry 1.7.0 | `sha256:331cf91b705cbb074ecb06a919648afa69eae714abc57286afa641e17461ba04` |
| Nexus 1.7.0, local build of `820015a` | `sha256:2ccacaef507005170f7bf0cc0d8b7c6e6547e5fc2eb6593fcf92ebbe9206eeee` |
| PostgreSQL 16.16-alpine | `sha256:e7642ac3e515e24afb33f63eb6a21f3326e4c0ae6110129f5ef206ee48502c93` |

### Phase timings (seconds)

| Phase | Run 1 | Run 2 | Run 3 | Run 5 | Run 8 |
|---|---|---|---|---|---|
| preflight (tools, digest drift, vendored-chart verification) | 0 | 0 | 0 | 1 | 1 |
| create-cluster | 24 | 24 | 25 | 24 | 24 |
| load-images (4 images) | 10 | 10 | 10 | 10 | 10 |
| namespace-and-secrets (Secrets + admin CA/cert; runs 5 and 8 also the frontend cert) | 1 | 0 | 1 | 0 | 0 |
| install-postgres (`--wait`) | 8 | 9 | 7 | 8 | 9 |
| install-edge (2 replicas, `--wait`) | 6 | 6 | 6 | 6 | 6 |
| install-foundry-nexus (parallel, `--wait`) | 6 | 6 | 6 | 7 | 6 |
| test-fixtures (backend + client pod) | 1 | 1 | 1 | 1 | 1 |
| install-edge-http3 (1 replica, `--wait`) | - | - | - | 6 | 6 |
| assert-ready | 1 | 1 | 1 | 1 | 1 |
| assert-edge | 8 | 8 | 8 | 12 | 6 |
| assert-http3 | - | - | - | 0 | 0 |
| assert-foundry | 0 | 0 | 0 | 1 | 1 |
| assert-nexus | 2 | 2 | 2 | 2 | 2 |
| noop-upgrade (4 releases, runs 5 and 8: 5 releases; + 15 s settle) | 16 | 16 | 16 | 16 | 16 |
| uninstall (fixtures, 4 releases, runs 5 and 8: 5 releases; leftovers check) | 46 | 46 | 45 | 46 | 46 |
| delete-cluster | 1 | 1 | 1 | 1 | 1 |

### Assertions

Runs 1-4 recorded the 29 assertions below without the `http3-*` rows. Run 5 recorded all 34: the 4
`http3-*` rows and a fifth `upgrade-revision-bumped` for `ferrum-edge-h3`.

| Assertion | Observed (run 2, and run 5 where marked; other runs identical apart from pod names) |
|---|---|
| all-pods-ready | 7/7 pods Ready (2 Edge, 2 Foundry, 1 Nexus, 1 PostgreSQL, 1 test client); run 5: 8/8 with the HTTP/3 Edge pod |
| edge-two-replicas-ready | `readyReplicas=2` |
| image-pinned-by-digest (x4) | every pod image is `repo@sha256:<catalog digest>` |
| edge-cli-health | `ferrum-edge health --tls --tls-no-verify --host 127.0.0.1` exit 0 inside an Edge pod |
| admin-tls-verified-health | `GET https://localhost:<pf>/health` with `--cacert ca.crt` (port-forward to `ferrum-edge-ferrum-gateway-admin:9443`): `{"status":"ok","ready":true}` |
| admin-create-test-proxy | `POST /proxies` with an HS256 admin JWT minted by the script: HTTP 201 (test scaffolding only) |
| admin-rejects-missing-jwt | `GET /proxies` without a token: HTTP 401 |
| proxied-request-service | via Service `ferrum-edge-ferrum-gateway:80`: 200 `bastion-e2e-ok` |
| proxied-request-replica (x2) | each Edge pod IP `:8000` directly: 200 `bastion-e2e-ok` (proxy propagated to the 2nd replica through the database) |
| admin-networkpolicy-blocks-unlisted-pod | unlisted client pod -> admin 9443: `blocked:timeout` |
| proxy-port-open-to-client | client pod -> proxy Service port 80: open |
| http3-service-udp-port-equals-proxy-https-port (run 5) | Service `ferrum-edge-h3-ferrum-gateway`: `http=TCP/80 https=TCP/443 https-quic=UDP/443`; Deployment `FERRUM_PROXY_HTTPS_PORT=443` |
| http3-nonroot-container-binds-443 (run 5) | pod Ready, 0 restarts, `runAsNonRoot=true`, `runAsUser=65532`, sysctl `net.ipv4.ip_unprivileged_port_start=443`; the pod log shows `Proxy listener started on 0.0.0.0:443` and `HTTP/3 (QUIC) listener started on 0.0.0.0:443` |
| http3-alt-svc-port-equals-service-port (run 5) | client pod -> `https://ferrum-edge-h3-ferrum-gateway.ferrum.svc:443/bastion-e2e/h3`, certificate verified against the e2e CA: 200 `bastion-e2e-ok /h3`, TLSv1.3, `Alt-Svc: h3=":443"; ma=86400`; port 443 == Service UDP port 443 |
| http3-quic-answers-on-service-udp-port (run 5) | a 1200-byte QUIC long-header datagram with reserved version 0x1a2a3a4a sent to the Service (ClusterIP) UDP 443 got a Version Negotiation reply after 1 datagram, connection IDs echoed, versions `0a1a2a3a` (grease), `00000001` (QUIC v1), `ff00001d`-`ff000022` (drafts) |
| foundry-ready | `/api/health/ready` through the Service: 200 `{"status":"ready","ready":true}` |
| foundry-session-without-proof-401 | `/api/auth/session` without the proxy proof: 401 |
| foundry-trusted-proxy-session | with `X-Ferrum-Auth-Secret` + identity headers: 200, principal `e2e-user@example.test`, role viewer, authMode trusted-proxy |
| nexus-health-ok | `/api/health`: HTTP 200, top-level `status=ok`, database ok, edge ok |
| nexus-edge-reachable | `/api/health/edge`: HTTP 200, `status=ok`, `ready=true` |
| upgrade-revision-bumped (x4; run 5 x5) | every release at revision 2 after an identical `helm upgrade` |
| upgrade-no-pod-restarts | 6 release pods (run 5: 7): same UIDs and restart counts before/after |
| helm-releases-gone | `helm list` empty after uninstall |
| uninstall-removes-all-but-pvcs | only `persistentvolumeclaim/data-ferrum-postgres-0` carries a release label |
| pvcs-retained | `data-ferrum-postgres-0` kept |
| evidence-free-of-secret-values | no generated secret or JWT found in the 35 evidence files (run 5: 39) |

### Recorded findings (not assertions)

- `ferrum-edge health` with no flags inside an Edge pod: exit 1, "Failed to send TLS request; check
  endpoint and certificate trust" (admin HTTP disabled, private-CA admin certificate).
- `ferrum-edge health --tls --host 127.0.0.1` (verifying): same error. Only `--tls-no-verify` works
  with a private CA, which is exactly what the chart's computed probes use.

## Not covered

oauth2-proxy with a real IdP; the `local`, `gateway`, `enterprise`, `distributed` and `ai-gateway`
profiles; a full QUIC handshake and HTTP/3 request (there is no pinned HTTP/3 client in the e2e; the
Version Negotiation reply proves only that a QUIC endpoint answers on the Service UDP port); a
`LoadBalancer` Service with mixed TCP/UDP; Nexus SQLite + PVC; multi-node scheduling (PDB, topology spread); ServiceMonitor scraping;
ExternalSecrets; Argo CD / Flux; managed Kubernetes services; amd64 nodes (CI runs the same script
on ubuntu amd64, where images not present locally are pulled by digest and Nexus is built with
`scripts/build-nexus-image.sh`; no CI result is recorded here yet).
