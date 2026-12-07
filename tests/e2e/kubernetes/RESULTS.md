# Kubernetes e2e results (kind)

Recorded runs of `tests/e2e/kubernetes/run.sh`. Numbers are copied from the run's own
`.work/evidence/summary.md` and `timings.tsv` (whole seconds, wall clock); nothing is estimated.
CI uploads the same evidence directory (`e2e-kind-evidence` artifact).

## Environment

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
`allowPrivateUpstreams=true`).

## Runs

| Run | Started (UTC) | Command | Result | Assertions | Total |
|---|---|---|---|---|---|
| 1 | 2026-12-07T00:19:14Z | `tests/e2e/kubernetes/run.sh` | PASS | 29 passed, 0 failed | 130 s |
| 2 | 2026-12-07T00:22:00Z | `make e2e-kind` | PASS | 29 passed, 0 failed | 130 s |
| 3 | 2026-12-07T00:25:02Z | `make e2e-kind` (final script) | PASS | 29 passed, 0 failed | 129 s |
| 4 | 2026-12-07T00:28:08Z | `tests/e2e/kubernetes/run.sh` (independent rerun by the integrating reviewer) | PASS | 29 passed, 0 failed | 129 s |

### Phase timings (seconds)

| Phase | Run 1 | Run 2 | Run 3 |
|---|---|---|---|
| preflight (tools, digest drift, vendored-chart verification) | 0 | 0 | 0 |
| create-cluster | 24 | 24 | 25 |
| load-images (4 images) | 10 | 10 | 10 |
| namespace-and-secrets (Secrets + admin CA/cert) | 1 | 0 | 1 |
| install-postgres (`--wait`) | 8 | 9 | 7 |
| install-edge (2 replicas, `--wait`) | 6 | 6 | 6 |
| install-foundry-nexus (parallel, `--wait`) | 6 | 6 | 6 |
| test-fixtures (backend + client pod) | 1 | 1 | 1 |
| assert-ready | 1 | 1 | 1 |
| assert-edge | 8 | 8 | 8 |
| assert-foundry | 0 | 0 | 0 |
| assert-nexus | 2 | 2 | 2 |
| noop-upgrade (4 releases + 15 s settle) | 16 | 16 | 16 |
| uninstall (fixtures, 4 releases, leftovers check) | 46 | 46 | 45 |
| delete-cluster | 1 | 1 | 1 |

### Assertions (identical in all three runs)

| Assertion | Observed (run 2; runs 1 and 3 identical apart from pod names) |
|---|---|
| all-pods-ready | 7/7 pods Ready (2 Edge, 2 Foundry, 1 Nexus, 1 PostgreSQL, 1 test client) |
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
| foundry-ready | `/api/health/ready` through the Service: 200 `{"status":"ready","ready":true}` |
| foundry-session-without-proof-401 | `/api/auth/session` without the proxy proof: 401 |
| foundry-trusted-proxy-session | with `X-Ferrum-Auth-Secret` + identity headers: 200, principal `e2e-user@example.test`, role viewer, authMode trusted-proxy |
| nexus-health-ok | `/api/health`: HTTP 200, top-level `status=ok`, database ok, edge ok |
| nexus-edge-reachable | `/api/health/edge`: HTTP 200, `status=ok`, `ready=true` |
| upgrade-revision-bumped (x4) | every release at revision 2 after an identical `helm upgrade` |
| upgrade-no-pod-restarts | 6 release pods: same UIDs and restart counts before/after |
| helm-releases-gone | `helm list` empty after uninstall |
| uninstall-removes-all-but-pvcs | only `persistentvolumeclaim/data-ferrum-postgres-0` carries a release label |
| pvcs-retained | `data-ferrum-postgres-0` kept |
| evidence-free-of-secret-values | no generated secret or JWT found in the 35 evidence files |

### Recorded findings (not assertions)

- `ferrum-edge health` with no flags inside an Edge pod: exit 1, "Failed to send TLS request; check
  endpoint and certificate trust" (admin HTTP disabled, private-CA admin certificate).
- `ferrum-edge health --tls --host 127.0.0.1` (verifying): same error. Only `--tls-no-verify` works
  with a private CA, which is exactly what the chart's computed probes use.

## Not covered

oauth2-proxy with a real IdP; the `local`, `gateway`, `enterprise`, `distributed` and `ai-gateway`
profiles; Nexus SQLite + PVC; multi-node scheduling (PDB, topology spread); ServiceMonitor scraping;
ExternalSecrets; Argo CD / Flux; managed Kubernetes services; amd64 nodes (CI runs the same script
on ubuntu amd64, where images not present locally are pulled by digest and Nexus is built with
`scripts/build-nexus-image.sh`; no CI result is recorded here yet).
