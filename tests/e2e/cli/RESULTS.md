# CLI end-to-end results (Compose)

Written by `tests/e2e/cli/compose.sh` on every run (real measurements; never edited by hand).
Every step runs the `ferrum-bastion` binary; nothing is applied with docker compose directly.

| Field | Value |
|---|---|
| Date (UTC) | 2027-01-01T01:48:31Z |
| Overall | PASS |
| Host | Darwin 27.2.0 arm64; Docker server linux/arm64 |
| Docker | 29.5.2 |
| ferrum-bastion | ferrum-bastion 1.7.0 |
| Bastion commit | 323434687a84 |
| Stack A suite / lock digest | 2027.01.0 / `sha256:542a74b4a0f372916a0531f645e98e8cc2d6b484eed9985820fce00bb382f710` |
| Anvil | not used |

| # | Scenario | Result | Wall clock (s) | Checks |
|---|---|---|---|---|
| 1 | stack A deploy through the CLI (Edge database + PostgreSQL + Foundry) | PASS | 9.7 | validate; lock; lock --check; plan -o json; deploy exit 0; verify exit 0; status; Foundry ready 200; Edge admin /health 200 on 127.0.0.1 only; com.ferrumedge.bastion.target=local and composeDaemonId verified |
| 2 | idempotency: second `deploy` | PASS | 2.7 | identical container IDs (running and one-shot) |
| 3 | drift: stopped service | PASS | 5.3 | --fail-on-drift: clean after deploy (exit 0); stopped foundry marked drifted (exit 1); deploy repairs; clean again |
| 4 | secret leak scan | PASS | 0.1 | store 0700, files 0600; no generated secret value in CLI stdout/stderr, ferrum-stack.lock, rendered bundles, run records or history |
| 5 | destroy | PASS | 0.9 | without --confirm: exit 5, nothing removed; --confirm dev --delete-data: no containers, volumes or networks left; history readable |
| 6 | stack B: file mode + HTTP/3 + generated frontend TLS on 18443 | PASS (host HTTP/3 request SKIPPED) | 16.7 | 18443 tcp+udp N:N; QUIC listener started; HTTPS 200 (CA-verified) with Alt-Svc: h3=":18443"; ma=86400; QUIC Version Negotiation from edge:18443 inside the project network lists v1 (0x0a1a2a3a,0x00000001,0xff00001d,0xff00001e,0xff00001f,0xff000020,0xff000021,0xff000022); Anvil HTTP/3 request SKIPPED: the host gets no QUIC answer on 127.0.0.1:18443/udp (the Docker VM port forwarder does not forward UDP; colima portForwarder: ssh); destroy clean |
| 7 | stack C: resume after a released port collision on 18700 | PASS | 14.7 | first deploy exit 1 (port allocated; Edge networks after it: 0); resume exit 0; detached Edge replaced (new container ID); Edge on 1 network; PostgreSQL container and volume unchanged; Foundry ready 200; Edge admin /health 200; second deploy same container IDs; destroy clean |
