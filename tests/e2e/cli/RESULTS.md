# CLI end-to-end results (Compose)

Written by `tests/e2e/cli/compose.sh` on every run (real measurements; never edited by hand).
Every step runs the `ferrum-bastion` binary; nothing is applied with docker compose directly.

| Field | Value |
|---|---|
| Date (UTC) | 2026-12-08T03:31:20Z |
| Overall | PASS |
| Host | Darwin 27.2.0 arm64; Docker server linux/arm64 |
| Docker | 29.5.2 |
| ferrum-bastion | ferrum-bastion 0.1.0 |
| Bastion commit | e9f13907377d |
| Stack A suite / lock digest | 2026.12.0 / `sha256:9ddb4260cd221473e0d3de3247d0efe1cff2ce03cbbb32944fd895095f02a18a` |
| Anvil | not used |

| # | Scenario | Result | Wall clock (s) | Checks |
|---|---|---|---|---|
| 1 | stack A deploy through the CLI (Edge database + PostgreSQL + Foundry) | PASS | 9.7 | validate; lock; lock --check; plan -o json; deploy exit 0; verify exit 0; status; Foundry ready 200; Edge admin /health 200 on 127.0.0.1 only; com.ferrumedge.bastion.target=local and composeDaemonId verified |
| 2 | idempotency: second `deploy` | PASS | 2.7 | identical container IDs (running and one-shot) |
| 3 | drift: stopped service | PASS | 5.0 | --fail-on-drift: clean after deploy (exit 0); stopped foundry marked drifted (exit 1); deploy repairs; clean again |
| 4 | secret leak scan | PASS | 0.0 | store 0700, files 0600; no generated secret value in CLI stdout/stderr, ferrum-stack.lock, rendered bundles, run records or history |
| 5 | destroy | PASS | 0.8 | without --confirm: exit 5, nothing removed; --confirm dev --delete-data: no containers, volumes or networks left; history readable |
| 6 | stack B: file mode + HTTP/3 + generated frontend TLS on 18443 | PASS (host HTTP/3 request SKIPPED) | 16.3 | 18443 tcp+udp N:N; QUIC listener started; HTTPS 200 (CA-verified) with Alt-Svc: h3=":18443"; ma=86400; QUIC Version Negotiation from edge:18443 inside the project network lists v1 (0x0a1a2a3a,0x00000001,0xff00001d,0xff00001e,0xff00001f,0xff000020,0xff000021,0xff000022); Anvil HTTP/3 request SKIPPED: the host gets no QUIC answer on 127.0.0.1:18443/udp (the Docker VM port forwarder does not forward UDP; colima portForwarder: ssh); destroy clean |
