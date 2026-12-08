# CLI end-to-end results (kind)

Written by `tests/e2e/cli/kind.sh` on every run (real measurements; never edited by hand).
Every change to the cluster is made by the `ferrum-bastion` binary; kubectl only observes.

| Field | Value |
|---|---|
| Date (UTC) | 2026-12-08T04:32:30Z |
| Overall | PASS |
| Host | Darwin 27.2.0 arm64 |
| kind | kind v0.32.0 go1.26.3 darwin/arm64 |
| Node image | `kindest/node:v1.36.1@sha256:3489c7674813ba5d8b1a9977baea8a6e553784dab7b84759d1014dbd78f7ebd5` |
| Helm | v4.2.0+g0646808 |
| ferrum-bastion | ferrum-bastion 0.1.0 |
| Bastion commit | 4121abdb8dea |
| Suite / lock digest | 2026.12.0 / `sha256:aafa1bfa01148bd525cd325e2f78b771b2ddb4ba89501980932ed5574f8e56cc` |
| Nexus image | `docker.io/ferrum-bastion/nexus@sha256:d13f41e698ea555b6c48e4f92862d04977e8a14aebddb2f6dd58c7b59407ee36` (built from the catalog-pinned commit) |

| # | Scenario | Result | Wall clock (s) | Checks |
|---|---|---|---|---|
| 1 | deploy through the CLI (Edge database + admin TLS + HTTP/3, Foundry, Nexus, PostgreSQL) | PASS | 27.7 | cluster + image import 36.2s (not included); validate; lock; lock --check; plan -o json; deploy exit 0; all pods Ready; releases: ferrum-edge ferrum-foundry ferrum-nexus ferrum-postgres ; verify ok: release ferrum-postgres=ok; ferrum-edge health (ferrum-edge health)=ok; ferrum-foundry /api/health/ready=ok; ferrum-nexus /api/health (status ok)=ok; anvil acceptance=skipped; status: ferrum-edge=deployed ferrum-foundry=deployed ferrum-nexus=deployed ferrum-postgres=deployed; record clusterUid = kube-system uid |
| 2 | in-cluster HTTP/3 and admin TLS | PASS | 4.1 | ferrum-edge-ferrum-gateway publishes 443/TCP+UDP; FERRUM_PROXY_HTTPS_PORT=443; QUIC Version Negotiation from ferrum-edge-ferrum-gateway:443/udp lists v1 (0a1a2a3a,00000001,ff00001d,ff00001e,ff00001f,ff000020,ff000021,ff000022); admin /health 200 from a Foundry pod over TLS verified with CA Secret ferrum-edge-admin-tls (keys: ca.crt,tls.crt,tls.key; CA private key discarded after issuance, no key files under .bastion) |
| 3 | idempotency: second `deploy` | PASS | 4.7 | same pod UIDs before and after (5 pods) |
| 4 | drift: Foundry scaled to 0 by hand | PASS | 9.1 | --fail-on-drift clean (exit 0); after scale: exit 1, drifted: deployment ferrum-foundry: replicas 0, rendered 1; deploy repairs; clean again |
| 5 | secret hygiene | PASS | 0.1 | 20 Secrets, none with last-applied-configuration; no generated value in CLI output, lockfile, rendered files, run records or history |
| 6 | managed PostgreSQL rotation guard and destroy | PASS | 107.4 | wrong external postgresPassword refused with BST-6113 (Secret unchanged) and post-ALTER USER rotation applied cleanly against live bastion-postgres; no --confirm: exit 5, releases kept; --confirm: no Helm releases, Secrets left: [ferrum-nexus-credentials ferrum-postgres-credentials], marker ConfigMap ferrum-nexus-key-marker ownership=managed + sha256 fingerprint and target binding ConfigMap ferrum-bastion-target (target=kind) verified after deploy and kept after data-keeping destroy, Lease removed, PVCs kept (1), record kept with dataKeptBy, render removed; --delete-data (createNamespace: false): namespace Active with marker, target binding, credentials Secrets, and PVCs explicitly deleted; --delete-data (createNamespace: true): PVCs 0, record removed, namespace gone |
