# Compose end-to-end results

Written by `tests/e2e/compose/run.sh` on every run (real measurements; never edited by hand).
Timings are wall clock for the whole scenario, including container start, health waits and assertions.

| Field | Value |
|---|---|
| Date (UTC) | 2027-01-01T01:47:40Z |
| Overall | PASS |
| Host | Darwin 27.2.0 arm64; Docker server linux/arm64, 12 CPUs, 39.1 GiB |
| Docker | 29.5.2 |
| Compose | 5.5.1 (`docker compose`) |
| Edge image | `docker.io/ferrumedge/ferrum-edge@sha256:e64576587891c0a674c8c998f2ad932443ecb86c7e76eb40bafa4fdc15c2da69` (present before run: yes) |
| Foundry image | `docker.io/ferrumedge/ferrum-foundry@sha256:331cf91b705cbb074ecb06a919648afa69eae714abc57286afa641e17461ba04` (present before run: yes) |
| Nexus image | `ferrum-bastion/nexus:1.7.0-820015a` id `sha256:2ccacaef507005170f7bf0cc0d8b7c6e6547e5fc2eb6593fcf92ebbe9206eeee` (present before run: yes) |
| PostgreSQL image | `docker.io/library/postgres:16.16-alpine@sha256:e7642ac3e515e24afb33f63eb6a21f3326e4c0ae6110129f5ef206ee48502c93` (present before run: yes) |
| Test backend image | `docker.io/library/nginx:1.31.11-alpine@sha256:25a0ee122bb000ec1286aa01f6dd34c8e01fb1a2c730e723398c513093cdc2c8` (present before run: yes) |

| # | Scenario | Result | Wall clock (s) | Checks |
|---|---|---|---|---|
| 1 | edge file mode + resources.yaml -> backend container | PASS | 5.4 | up --wait; admin /health 200 ready; GET /e2e/hello via Edge 200 from backend; in-container health; labels + read-only rootfs; down -v clean |
| 2 | edge database mode + postgres | PASS | 11.6 | up --wait; /health 200; admin JWT POST /proxies; proxied 200 via DB-sourced route; _ferrum_migrations rows=2; read-only + audience from edge.env: POST without aud 401, with aud 403, GET 200; labels; down -v clean |
| 3 | full local suite: edge (database) + postgres + foundry (static, evaluation) + nexus (postgres) | PASS | 9.1 | up --wait; Foundry /api/health/ready 200; Nexus /api/health 200; Nexus /api/health/edge status ok; Foundry static login HTTP 200; nexus DB created by postgres-init; labels + read-only rootfs on all 4 |
| 4 | idempotency: second `up -d --wait` on scenario 3 | PASS | 2.2 | identical container IDs (running and one-shot); no Created/Recreated events; Foundry still ready |
| 5 | teardown: `down -v --remove-orphans` of scenario 3 | PASS | 0.8 | no containers, networks or volumes left with the project label |
| 6 | HTTP/3 overlay via COMPOSE_FILE on non-default port 18443 (inline-PEM frontend TLS in edge.env) | PASS | 6.3 | 18443/tcp and 18443/udp published N:N; QUIC listener started; HTTPS GET /h3/hello 200 from backend with Alt-Svc: h3=":18443"; ma=86400; down -v clean |
