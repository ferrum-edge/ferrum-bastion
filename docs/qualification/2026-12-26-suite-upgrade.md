# Rehearsal of the first suite upgrade and its recovery, 2026-12-26 (UTC)

The first rehearsal of the [upgrade guide](../guides/upgrading.md): stacks that ran suite 2026.12.0 with data
were upgraded to 2026.12.1, checked, and put back on 2026.12.0 from the backup taken before the upgrade. On
Compose and on kind the upgrade was also killed halfway and put back. The upgrade and the recovery passed. The guide as it
was then needed corrections, listed below.

## Suite upgrade 2026.12.0 to 2026.12.1

- Commit: `fa00283aa9da2e840e044af201a584a6bbfffbd1`
- Target: kubernetes (kind v0.32.0, Kubernetes v1.36.1, one node); two Docker Compose stacks are in the table below
- Lock before: `sha256:a42237961430832ff0a2df6c3725a80c6d0ea9a1711ab2af7d80fc1afd7c792a`
- Lock after: `sha256:3affc7e067eb35b27944039f04540441ba51b97b8fb41c868078dc53dc7739d2`
- Upgrade: pass
- Recovery: pass

`ferrum-bastion` 1.4.0 was built from that commit with one uncommitted change, as the guide for maintainers
says: `upgradeFrom: ["2026.12.0"]` in `catalog/releases/2026.12.1.yaml`. Without it `lock` refuses the move.

## Subject

| Item | 2026.12.0 | 2026.12.1 |
|---|---|---|
| Edge, database mode | 1.0.1 `sha256:c86003cf66cf4906e9c9753f6570525c9b5a477b32eeebdf313a1821e9bce631` | 1.4.0 `sha256:94967df3c530313b8b5407debb1c3aafd16c72c265611a59d3aaad7854301973` |
| Foundry, static login | 1.0.0 `sha256:71f805ea4a8f4dcefaafc22ec34fedcd76ffbb629cb10447a366a07e3d5df09b` | 1.4.0 `sha256:5d07d1a0facb942d0ed51781f0e815356f8e72f5aa36ff703085745de8815fe1` |
| Nexus, `build nexus` | 1.0.0, commit `40e21d0` | 1.4.0, commit `0cbc43c` |
| PostgreSQL | 16.16 | the same image |
| Lock, Compose A (Nexus on PostgreSQL) | `sha256:19c6c83dc4eb883799c934118ea9b725199af45444dac488c65999f94d448451` | `sha256:d02d371451d0fccf53b722a181ff8455f8aedc524f04c6a29b954353fe316735` |
| Lock, Compose B (Nexus on SQLite) | `sha256:77d250cb9b4ce4cf270104fb8be3a0fa666b7a3268d55ffa9701c7a518ea8090` | `sha256:a0462481ef06a0524679d3c32e20db09befcb08f84bb2f3d54ab51a312abc468` |

One arm64 workstation: macOS (Darwin 27.2.0), Docker 29.5.2 (colima), Docker Compose 5.5.1 as `docker-compose`, kind v0.32.0,
kubectl v1.37.3, Helm v4.2.0. On kind, Edge ran two replicas with TLS on the admin API, and Nexus came from a local
registry (`build nexus --push`).

## Data and checks

Made through the public APIs on 2026.12.0: a Nexus administrator, a published API with route enforcement, two clients
with a key each (one grant approved, one approved and then revoked), 15 audit entries; and through Edge's admin API a
proxy written by hand, and a proxy and a consumer in a second namespace.

The 18 checks: portal health `ok`, administrator sign-in, `GET /api/health/edge`; the approved key gets 200 from the backend,
the revoked key 403, no key 401; the hand-written proxy gets 200; every audit entry is there; and every
resource of both namespaces is there (`GET /backup`, ten lists). The script also compared the fields of each resource and
reported no difference. After the upgrade a third client was
added and the first client's grant revoked. Two more checks after going back: the third client's key gets 401
and its account is gone. The 200 of the first client proves that its revocation was undone.

## Runs

| Step | Compose A | Compose B | kind |
|---|---|---|---|
| `ferrum-edge validate` with the 1.4.0 image: settings, export of each namespace | pass | pass | pass; an export with a forbidden `backend_path` was refused |
| Stop Nexus, paired backup, `deploy` to 2026.12.1, second `deploy`, `verify` | pass | pass | pass, with the migrate Job in between |
| 18 checks after the upgrade | pass | pass | pass |
| Stop the writers, restore both databases, revert, `deploy`, `verify` | pass | pass | pass |
| 20 checks after going back | pass | pass | pass |
| Second upgrade, cut off | SIGKILL as soon as the new Edge container existed, before Foundry and Nexus started | SIGINT at the same point | SIGKILL during `helm upgrade` of Nexus, after Edge and Foundry |
| Migrate command of Nexus 1.4.0 on that state | `Schema ready` | `Schema ready` | `Schema ready` |
| From there | back: restore, revert, `deploy`; `verify` and 18 checks pass; a proxy written after the backup is gone | forward: `deploy --resume`; `verify` and 18 checks pass | back: as Compose A, pass, after the two extra steps below |

## What failed first

- **Nexus image tag.** The two Compose stacks were built with the default tag on one Docker host. The second build moved the tag,
  and `deploy` of the first stack refused (BST-2006). `--tag` per stack solved it.
- **kind, first attempt: invalid backup, discarded.** The operator took `edge` for the name of the Edge database (it is
  `ferrum`), so that dump was empty. The upgrade had passed, but the stack was destroyed and everything was repeated
  from a new 2026.12.0 deployment. The table shows the repeated run.
- **kind, first interruption: too early, not counted.** The run was killed before it changed Edge. The stack was put back from the backup, and the 18 checks passed.
- **kind, going back after the kill.** `deploy` refused twice. First BST-5002: the dead run still held the Lease; `--force-unlock`
  took it over. Then Nexus: `another operation (install/upgrade/rollback) is in progress`, because the killed Helm had left
  its revision `pending-upgrade`. After that revision's Secret was deleted, `deploy` passed.

The guide now has the commands for validation, backup and restore that were used here, the database names, and a section
for a deployment that was cut off. The hint that BST-6004 gives for a pending release was added after the
runs and has a CLI test only.

## Not covered

- **Pending migrations.** The products add none between these suites. The migrate command ran, but had nothing to
  do. A `deploy` that fails at Nexus because migrations are pending, and an old version that refuses a migrated
  database, were not seen.
- VMs and the systemd steps, managed Kubernetes, managed databases, and every cloud blueprint.
- Several nodes, several targets, control planes with data planes, autoscalers, an ingress or load balancer.
- `promotesFrom`, protected environments, and going back through several environments.
- MySQL and MongoDB; Nexus with SQLite on Kubernetes; restore from a `GET /backup` export.
- Large databases, traffic during the upgrade, and its downtime: nothing was measured.
- GitForgeOps, Anvil, Alloy and Migration: they are not part of a deployed stack here.
