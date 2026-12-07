# Compose end-to-end results

Written by `tests/e2e/compose/run.sh` on every run (real measurements; never edited by hand).
Timings are wall clock for the whole scenario, including container start, health waits and assertions.

| Field | Value |
|---|---|
| Date (UTC) | 2026-12-07T09:02:50Z |
| Overall | PASS |
| Host | Darwin 27.2.0 arm64; Docker server linux/arm64, 12 CPUs, 39.1 GiB |
| Docker | 29.5.2 |
| Compose | 5.5.1 (`docker-compose`) |
| Edge image | `docker.io/ferrumedge/ferrum-edge@sha256:c86003cf66cf4906e9c9753f6570525c9b5a477b32eeebdf313a1821e9bce631` (present before run: yes) |
| Foundry image | `docker.io/ferrumedge/ferrum-foundry@sha256:71f805ea4a8f4dcefaafc22ec34fedcd76ffbb629cb10447a366a07e3d5df09b` (present before run: yes) |
| Nexus image | `ferrum-bastion/nexus:1.0.0-40e21d0` id `sha256:d13f41e698ea555b6c48e4f92862d04977e8a14aebddb2f6dd58c7b59407ee36` (present before run: yes) |
| PostgreSQL image | `docker.io/library/postgres:16.16-alpine@sha256:f2f98726820d0342055351c6e9d36e705f5bfffb3dd53ff556325114b08afb6d` (present before run: yes) |
| Test backend image | `docker.io/library/nginx:1.31.10-alpine@sha256:7fc0fb4af7bf006aeb31aea88069976060f8f0a0a86b667126742cc17f4e31ae` (present before run: yes) |

| # | Scenario | Result | Wall clock (s) | Checks |
|---|---|---|---|---|
| 1 | edge file mode + resources.yaml -> backend container | PASS | 5.0 | up --wait; admin /health 200 ready; GET /e2e/hello via Edge 200 from backend; in-container health; labels + read-only rootfs; down -v clean |
| 2 | edge database mode + postgres | PASS | 6.8 | up --wait; /health 200; admin JWT POST /proxies; proxied 200 via DB-sourced route; _ferrum_migrations rows=1; labels; down -v clean |
| 3 | full local suite: edge (database) + postgres + foundry (static, evaluation) + nexus (postgres) | PASS | 9.1 | up --wait; Foundry /api/health/ready 200; Nexus /api/health 200; Nexus /api/health/edge status ok; Foundry static login HTTP 200; nexus DB created by postgres-init; labels + read-only rootfs on all 4 |
| 4 | idempotency: second `up -d --wait` on scenario 3 | PASS | 2.2 | identical container IDs (running and one-shot); no Created/Recreated events; Foundry still ready |
| 5 | teardown: `down -v --remove-orphans` of scenario 3 | PASS | 0.7 | no containers, networks or volumes left with the project label |
| 6 | HTTP/3 overlay via COMPOSE_FILE on non-default port 18443 (inline-PEM frontend TLS in edge.env) | PASS | 17.6 | 18443/tcp and 18443/udp published N:N; QUIC listener started; HTTPS GET /h3/hello 200 from backend with Alt-Svc: h3=":18443"; ma=86400; down -v clean |
