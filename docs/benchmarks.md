# Measured results

This page collects the timings that Bastion's end-to-end tests recorded. Each number is copied
from a results file in `tests/e2e/`. The Compose and CLI scripts rewrite their results file on
every run; the Kubernetes bundle results were copied by hand from the run's own evidence files.
Nothing here is estimated or rounded differently from the source. Every run on this page except
Kubernetes bundle runs 1 to 7 was made at Bastion commit `0b5f466` on 2026-12-07 between 03:14Z and
03:22Z; the dated record is [qualification/2026-12-07-local.md](qualification/2026-12-07-local.md).

Read these numbers for what they are:

- wall-clock times of test scenarios on one developer workstation, including health waits and the
  test's own assertions;
- with container images already present locally where the results file says so (the Compose
  bundle run and both kind tests), so no image pull time is included there;
- single runs or a handful of runs, not statistical benchmarks.

They are not performance measurements of Ferrum Edge, Foundry or Nexus, and they say nothing
about how long a deployment takes on your infrastructure. See [what was not measured](#not-measured).

## Docker Compose bundle

Source: [`tests/e2e/compose/RESULTS.md`](../tests/e2e/compose/RESULTS.md), written by
`tests/e2e/compose/run.sh` (`make e2e-compose`). This test applies the Compose bundle with
`docker compose` directly; the CLI is not involved.

| Field | Value |
|---|---|
| Date (UTC) | 2026-12-07T03:18:35Z |
| Overall | PASS |
| Host | Darwin 27.2.0 arm64; Docker server linux/arm64, 12 CPUs, 39.1 GiB |
| Docker | 29.5.2 |
| Compose | 5.5.1 (`docker-compose`) |
| Images | all present before the run |

| # | Scenario | Result | Wall clock (s) |
|---|---|---|---|
| 1 | Edge file mode with a resources file and a backend container | PASS | 5.1 |
| 2 | Edge database mode with PostgreSQL | PASS | 6.8 |
| 3 | Edge (database), PostgreSQL, Foundry (static, evaluation) and Nexus | PASS | 9.0 |
| 4 | Idempotency: a second `up -d --wait` on scenario 3 | PASS | 2.2 |
| 5 | Teardown: `down -v --remove-orphans` of scenario 3 | PASS | 0.7 |
| 6 | HTTP/3 overlay on port 18443 | PASS | 5.0 |

## CLI on Docker Compose

Source: [`tests/e2e/cli/RESULTS.md`](../tests/e2e/cli/RESULTS.md), written by
`tests/e2e/cli/compose.sh` (`make e2e-cli-compose`). Every step runs the `ferrum-bastion` binary.

| Field | Value |
|---|---|
| Date (UTC) | 2026-12-07T03:18:05Z |
| Overall | PASS |
| Host | Darwin 27.2.0 arm64; Docker server linux/arm64 |
| Docker | 29.5.2 |
| ferrum-bastion | 0.1.0, commit `0b5f4660790b` |
| Stack A suite / lock digest | 2026.12.0 / `sha256:f38f01775aa6332a4e778051a4a7f53abf98ed7f9de3ca6c9f9fc07c87d4252b` |
| Anvil | given (`BASTION_E2E_ANVIL`), not used: the host got no QUIC answer (scenario 6) |

| # | Scenario | Result | Wall clock (s) |
|---|---|---|---|
| 1 | Deploy through the CLI: Edge (database), PostgreSQL, Foundry. Includes validate, lock, plan, deploy, verify and status | PASS | 9.4 |
| 2 | Idempotency: a second `deploy` | PASS | 2.5 |
| 3 | Drift: a stopped service is detected, `deploy` repairs it | PASS | 4.9 |
| 4 | Secret leak scan of output, lockfile, rendered files, run records and history | PASS | 0.0 |
| 5 | `destroy`: refused without `--confirm`, then `--confirm dev --delete-data` | PASS | 0.7 |
| 6 | File mode, HTTP/3 and a generated frontend certificate on port 18443 | PASS (host HTTP/3 request skipped) | 18.3 |

In scenario 6, HTTPS returned 200 with `Alt-Svc: h3=":18443"`, and a QUIC probe from inside the
Compose network received a version negotiation reply listing QUIC v1. The HTTP/3 request from the
host was skipped: the Docker VM's port forwarder (colima, `portForwarder: ssh`) does not forward
UDP.

## Kubernetes bundle on kind

Source: [`tests/e2e/kubernetes/RESULTS.md`](../tests/e2e/kubernetes/RESULTS.md), written by
`tests/e2e/kubernetes/run.sh` (`make e2e-kind`). This test installs the Helm charts directly; the
CLI is not involved.

| Field | Value |
|---|---|
| Host | macOS, Darwin arm64 (Docker Desktop VM kernel 6.8.0-147-generic, arm64) |
| kind | v0.32.0 |
| Node | `kindest/node` v1.36.1 (Kubernetes v1.36.1, containerd 2.3.1, one control-plane node, kindnet CNI) |
| kubectl / Helm | v1.37.3 / v4.2.0 |
| Docker | 29.5.2 |
| Images | loaded from the local Docker store into the node, run by digest |
| Values | the `api-management` profile plus the test values in `tests/e2e/kubernetes/values/` |

| Run | Started (UTC) | Result | Assertions | Total |
|---|---|---|---|---|
| 1 | 2026-12-07T00:19:14Z | PASS | 29 passed, 0 failed | 130 s |
| 2 | 2026-12-07T00:22:00Z | PASS | 29 passed, 0 failed | 130 s |
| 3 | 2026-12-07T00:25:02Z | PASS | 29 passed, 0 failed | 129 s |
| 4 | 2026-12-07T00:28:08Z | PASS | 29 passed, 0 failed | 129 s |
| 5 | 2026-12-07T00:43:16Z | PASS | 34 passed, 0 failed | 142 s |
| 6 | 2026-12-07T00:46:53Z | PASS | 34 passed, 0 failed | 137 s |
| 7 | 2026-12-07T01:42:12Z | PASS | 34 passed, 0 failed | 136 s |
| 8 | 2026-12-07T03:19:07Z | PASS | 34 passed, 0 failed | 136 s |

From run 5 on, a second Edge release with HTTP/3 was installed and checked, which accounts for the
extra assertions and time. Run 7 followed a change to how the test script loads images; run 8 ran
at commit `0b5f466`, after the PostgreSQL chart's claim template gained the ownership labels. Phase
timings, in seconds, are recorded for runs 1, 2, 3, 5 and 8 only:

| Phase | Run 1 | Run 2 | Run 3 | Run 5 | Run 8 |
|---|---|---|---|---|---|
| preflight (tools, digest drift, vendored-chart verification) | 0 | 0 | 0 | 1 | 1 |
| create-cluster | 24 | 24 | 25 | 24 | 24 |
| load-images (4 images) | 10 | 10 | 10 | 10 | 10 |
| namespace-and-secrets | 1 | 0 | 1 | 0 | 0 |
| install-postgres (`--wait`) | 8 | 9 | 7 | 8 | 9 |
| install-edge (2 replicas, `--wait`) | 6 | 6 | 6 | 6 | 6 |
| install-foundry-nexus (parallel, `--wait`) | 6 | 6 | 6 | 7 | 6 |
| test-fixtures (backend and client pod) | 1 | 1 | 1 | 1 | 1 |
| install-edge-http3 (1 replica, `--wait`) | - | - | - | 6 | 6 |
| assert-ready | 1 | 1 | 1 | 1 | 1 |
| assert-edge | 8 | 8 | 8 | 12 | 6 |
| assert-http3 | - | - | - | 0 | 0 |
| assert-foundry | 0 | 0 | 0 | 1 | 1 |
| assert-nexus | 2 | 2 | 2 | 2 | 2 |
| noop-upgrade (identical `helm upgrade` of every release, plus 15 s settle) | 16 | 16 | 16 | 16 | 16 |
| uninstall (fixtures, releases, leftovers check) | 46 | 46 | 45 | 46 | 46 |
| delete-cluster | 1 | 1 | 1 | 1 | 1 |

The "noop-upgrade" phase re-applies the same release; it is not an upgrade between product
versions.

## CLI on kind

Source: [`tests/e2e/cli/RESULTS-kind.md`](../tests/e2e/cli/RESULTS-kind.md), written by
`tests/e2e/cli/kind.sh` (`make e2e-cli-kind`). Every change to the cluster is made by the
`ferrum-bastion` binary.

| Field | Value |
|---|---|
| Date (UTC) | 2026-12-07T03:17:29Z |
| Overall | PASS |
| Host | Darwin 27.2.0 arm64 |
| kind | v0.32.0 |
| Node image | `kindest/node` v1.36.1 |
| Helm | v4.2.0 |
| ferrum-bastion | 0.1.0, commit `0b5f4660790b` |
| Suite / lock digest | 2026.12.0 / `sha256:c1320c2e8e231edd09002de4e340674efc16ed5f7e4dfc5d90edcd9ba5a69256` |

| # | Scenario | Result | Wall clock (s) |
|---|---|---|---|
| 1 | Deploy through the CLI: Edge (database, admin TLS, HTTP/3), Foundry, Nexus, PostgreSQL. Includes validate, lock, `lock --check`, plan, deploy, verify and status | PASS | 33.5 |
| 2 | In-cluster HTTP/3 (QUIC Version Negotiation) and admin TLS checks | PASS | 3.9 |
| 3 | Idempotency: a second `deploy` (same pod UIDs) | PASS | 3.4 |
| 4 | Drift: Foundry scaled to 0 by hand is reported, `deploy` repairs it | PASS | 7.1 |
| 5 | Secret hygiene of Secrets, output, lockfile, rendered files, run records and history | PASS | 0.1 |
| 6 | `destroy`: refused without `--confirm`; with it releases, Secrets and the Lease go and the PVC stays; `--delete-data` then removes the PVC and the namespace | PASS | 69.4 |

Scenario 1 excludes the 33.5 s spent creating the cluster and importing images. Its verify step
reports Anvil acceptance as `skipped`: on Kubernetes this machine has no route to the in-cluster
proxy, so Bastion does not run Anvil there.

## Not measured

- **No cloud runs.** Nothing was provisioned on AWS, Azure or Google Cloud. The Terraform/OpenTofu
  modules and blueprints were validated offline only ([STATUS.md](STATUS.md)).
- **No real hosts.** The VM (Ansible) path through the CLI ran against a fake runner and, by hand,
  against two systemd containers ([record](qualification/2026-12-29-suite-upgrade.md)). The
  Ansible role was converge-tested in a systemd container, without timings recorded here.
- **No load or performance tests.** No throughput, latency or resource-usage figures exist for
  any product deployed by Bastion. The only load the project generated is a bounded Anvil run of
  5 seconds at 20 requests per second in `tests/integration/anvil`, which checks that Bastion's
  load-test limits work; it is not a performance measurement.
- **No image pulls.** The Compose bundle run and the kind tests used images already on the
  machine; the CLI Compose results file does not record whether images were present.
- **No managed Kubernetes, multi-node clusters, amd64 nodes or CI results.** All Kubernetes
  numbers come from a single-node kind cluster on an arm64 Mac. The CI workflow
  (`.github/workflows/ci.yml`) runs `make e2e-compose`, `make e2e-kind` and `make e2e-cli-kind`
  on amd64 Ubuntu runners, but no CI result is recorded in this repository.
- **No upgrades between suite releases.** The catalog holds five suite releases, with four recorded
  upgrades between them. The [first](qualification/2026-12-26-suite-upgrade.md) measured nothing. The
  [second](qualification/2026-12-29-suite-upgrade.md), the
  [third](qualification/2026-12-30-suite-upgrade.md) and the
  [fourth](qualification/2027-01-01-suite-upgrade.md) note how long some `deploy` runs took with
  small databases, but not how long migrations take on large ones, traffic during the upgrade or
  its downtime. There is no `upgrade` command.
- **No full HTTP/3 request from a client outside the container network or cluster.** The QUIC
  checks prove that a QUIC endpoint answers on the expected UDP port.

To produce your own numbers, run the `make` targets above on your hardware. The Compose and CLI
scripts rewrite their results files; the Kubernetes bundle script writes its summary and timings
to `tests/e2e/kubernetes/.work/evidence/`.
