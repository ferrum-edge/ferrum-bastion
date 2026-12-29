# Rehearsal of the upgrade to the 1.5.0 products and its recovery, 2026-12-29 (UTC)

The first rehearsal of the [upgrade guide](../guides/upgrading.md) in which both databases really migrate: stacks that
Bastion 1.4.0 had deployed with suite 2026.12.1, with data, were upgraded to 2026.12.2, checked, and put back on 2026.12.1
from the backup taken before the upgrade. It ran on Docker Compose, on kind, and on two systemd hosts with a
control plane and a data plane as separate targets. On each platform an upgrade was also cut off and put back. The upgrade and
the recovery passed everywhere.

**The suite was provisional in one entry: Anvil.** Anvil 1.5.0 was not published yet, and `suite-release.py` refuses
Anvil 1.4.0 beside Edge 1.5.0. Its entry held an invented commit and invented checksums (zeros). All other entries were the
published releases, resolved by the tool, and `make catalog-online` failed on the four Anvil checksums only. No step below
downloads, starts or calls Anvil. The lock digests below are those of the provisional suite: a lock contains the Anvil
entry, so the final suite gives other digests.

## Suite upgrade 2026.12.1 to 2026.12.2

- Commit: `b89ee7be29e7b4116e5e7a8fcaa377a30f1490ca`
- Target: kubernetes (kind v0.32.0, Kubernetes v1.36.1, one node); Compose and VM stacks are in the table below
- Lock before: `sha256:0c8aa7ec332afcecebf68d050696dfc33a76d5def10e4ff668f367a63b0179dd`
- Lock after: `sha256:1e2ae84e8a37d7a57705eed9a96c85bd11fc701c22e22adb9e7c60cc4be3d7ac`
- Upgrade: pass
- Recovery: pass

The new `ferrum-bastion` was built from that commit with one uncommitted change, as the guide for maintainers says:
`upgradeFrom: ["2026.12.1"]` in `catalog/releases/2026.12.2.yaml`. Without it `lock` refuses the move. The old program was a local build of
the tag `v1.4.0`, not the published file. Lock digests are the ones `ferrum-bastion history` prints.

## Subject

| Item | 2026.12.1 | 2026.12.2 |
|---|---|---|
| Edge | 1.4.0 `sha256:94967df3c530313b8b5407debb1c3aafd16c72c265611a59d3aaad7854301973` | 1.5.0 `sha256:12751507a8188894a3362439aa1eb3333bc90abddc6d4d5337608fe0fe34aa12` |
| Foundry, static login | 1.4.0 `sha256:5d07d1a0facb942d0ed51781f0e815356f8e72f5aa36ff703085745de8815fe1` | 1.5.0 `sha256:8cb67683cf25e9f00e2332bcc50cc6b47b63c70b24bc674cbd95527a178e4167` |
| Nexus, `build nexus` | 1.4.0, commit `0cbc43c` | 1.5.0, commit `8dc73e8` |
| PostgreSQL | 16.16 | the same image |

| Stack | Lock written by 1.4.0 | Same suite, locked by the new program | 2026.12.2 |
|---|---|---|---|
| Compose A: Edge and Nexus on PostgreSQL | `8dc0bbc4300a` | `63fc387e3ac9` | `c5efd6e544e2` |
| Compose B: Nexus on SQLite | `bd21d06b89d8` | `73c23d2c4a2f` | `1b4697205b73` |
| Compose C: staging, and production with `promotesFrom: staging` | `84d3076ee821` | `0c19d74e2da5` | `16c62fec64b3` |
| kind: two Edge replicas, TLS on the admin API, Nexus on PostgreSQL | `f195987190cd` | `0c8aa7ec332a` | `1e2ae84e8a37` |
| VM: target `cp` with Edge (`cp` mode), Foundry and Nexus (SQLite); target `dp` with a data plane; referenced PostgreSQL | `0256419c8284` | `9b2216ca6275` | `91fb0bba1f40` |

One arm64 workstation: macOS 27.2.1, Docker 29.5.2 (colima), Docker Compose 5.5.1 as `docker-compose`, kind v0.32.0, kubectl
v1.37.3, Helm v4.2.0, ansible-core 2.22.1. The two "VMs" were privileged Ubuntu 24.04 containers with systemd 255 as PID 1, reached
over SSH; Docker 29.10.2 inside the first one ran Foundry and Nexus. On kind and on the VM, Nexus came from a local registry (`build nexus --push`).

## Data and checks

Made through the public APIs on 2026.12.1, in each of the six environments: a Nexus administrator, a published API with route
enforcement, two clients with a key each (one grant approved, one approved and then revoked), 16 audit entries; and through Edge's
admin API a proxy written by hand, and a proxy and a consumer in a second namespace.

The 18 checks: portal health `ok`, administrator sign-in, `GET /api/health/edge`; the approved key gets 200 from the backend,
the revoked key 403, no key 401; the hand-written proxy gets 200; every audit entry is there; every resource of both
namespaces is there (`GET /backup`, ten lists). After the upgrade a third client was added and the first client's grant revoked. Two
more checks after going back: the third client's key gets 401 and its account is gone. The 200 of the first client then
proves that its revocation was undone.

## Runs

| Step | Compose A | Compose B | kind | VM |
|---|---|---|---|---|
| New program, old lock | refused, exit 3 | refused, exit 3 | refused, exit 3 | refused, exit 3 |
| `lock` of 2026.12.1, `deploy`, `verify` | pass | pass | pass | pass |
| `ferrum-edge validate` with 1.5.0: settings, export of each namespace | pass | pass | pass | pass, with the release binary under `systemd-run` |
| Stop Nexus, paired backup, first `deploy` to 2026.12.2 | fails at Nexus after 6 s | fails at Nexus after 6 s | fails at Nexus after 169 s with `--timeout 150` | `cp` fails at Nexus after 284 s; `dp` is not started |
| Ledger then | base entry only | base entry only | base entry only | base entry only |
| Migrate command of Nexus 1.5.0 | `Schema ready` | `Schema ready` | `Schema ready`, as a Job | `Schema ready`, as a one-off unit |
| Ledger then | `016_access_requests_latest` and `017_api_specs_rolled_back_from_index` `applied` | the same | the same | the same |
| Second `deploy`, `verify`, 18 checks | pass | pass | pass | pass |
| Edge 1.4.0 and Nexus 1.4.0 (server, migrate command) on the migrated databases | all refuse, exit 1 | all refuse, exit 1 | refuse, exit 1 (migrate command not tried) | all refuse, exit 1 |
| Stop the writers, restore both databases, revert, `deploy`, `verify` | pass | pass | pass | pass |
| 20 checks after going back | pass | pass | pass | pass |

- **The error is clear.** Nexus says: "This database needs schema migrations this release ships (016_access_requests_latest,
  017_api_specs_rolled_back_from_index), and the server never applies migrations at startup; nothing was changed." Bastion itself
  reports BST-6004; the reason is in the Nexus log. Edge logged `Applied migration V2: config_changes_type_index`.
- **The refusals are clear.** Edge 1.4.0: `migration history integrity check failed: kind=unknown_applied_version`, version 2.
  Nexus 1.4.0: "This database records schema migrations this build of Ferrum Nexus does not know".
- **Data plane on its own target.** With the control plane on 1.5.0 the data plane stayed on 1.4.0 and kept serving: 14 of 18
  checks passed, the other four need the portal, which was down. The new control plane refused its subscription (`build
  mismatch`). `deploy --target dp` then worked in 27 s, before Nexus was up again.
- **The reverted lock** of the prepared stacks was current as it was (`lock --check` exit 0).

## Upgrades that were cut off

| Stack | Cut | Edge's database then | From there |
|---|---|---|---|
| Compose A | SIGKILL when the new Edge container existed but had not started | not migrated | back: restore, revert, `deploy`, `verify`, 20 checks pass |
| Compose A | SIGKILL after Edge had started | migrated (Edge's log) | back as above, 20 checks pass |
| Compose B | SIGINT at the first point of Compose A | not migrated | forward: `deploy --resume` (Edge migrates, Nexus refuses), migrate command, `--resume` again, `verify`, 18 checks pass. Then back, 20 checks pass |
| kind, twice | SIGKILL during `helm upgrade` of Nexus; the second time old and new Edge pods ran side by side | migrated (`_ferrum_migrations`, read the second time) | back after the steps below, 20 checks pass, both times |
| VM, twice | SIGKILL during the playbook of `cp`: the new binary was installed, the service not restarted | not migrated (read the second time) | back, 20 checks pass, both times |
| VM, again | SIGKILL after the new Edge had started; `dp` still 1.4.0 | migrated (`_ferrum_migrations`) | back, 20 checks pass |

On kind the killed run left what the guide describes: a `helm` process, which was ended first; the Lease (BST-5002 until
`--force-unlock`); and a `pending-upgrade` revision of `ferrum-nexus`, whose Secret was deleted.

After every cut on kind and on the VM, and after the second one on Compose A, a proxy was written through Edge's admin API;
after going back it was gone (404). Only Compose B, whose upgrade was finished first, had a third client to lose: in the other
rows the two extra checks have nothing to find. After the first cut of Compose A nothing was written.

## Staging and production (Compose C)

- Production refused every new lock until staging had deployed and verified it (BST-5103): the re-locked 2026.12.1, 2026.12.2 (also
  after staging's first, failed `deploy`), and on the way back the reverted lock, also after production's databases were restored.
- Both environments passed 18 checks after the upgrade and 20 after going back, staging first.
- **Without the preparation** (the lock of 1.4.0 moved straight to 2026.12.2; staging only) the upgrade worked too, but the reverted
  lock was refused (BST-4001). `lock` after the revert, then staging and production, fixed it: 20 checks pass in both.

## What failed first

- An earlier trial on the same day, with provisional products, found one product fault and several wrong commands. The fault: the
  Nexus image depended on the caller's umask (fixed in `9fbb940`). The commands of the guide were corrected in `e676e4c`. All runs above came after that,
  on new deployments of Bastion 1.4.0.
- Some cuts came too early, before Edge had migrated: on Compose the trigger was the new container, on the VM the version of the
  installed binary. Those stacks were put back and cut again with the migration itself as the trigger.

## Final suite

**Not run yet.** When Anvil 1.5.0 is published, the suite is generated again, and `lock`, `deploy`, `verify` and one recovery are
repeated on Compose and on kind. Until this section has that result, 2026.12.2 lists no upgrade path.

## Not covered

- Real virtual machines or hosts, more than one host per target, RHEL, SELinux; managed Kubernetes, managed databases, every
  cloud blueprint; several nodes, autoscalers, an ingress or load balancer; `cp-dp` on Kubernetes or Compose.
- MySQL and MongoDB; Edge on SQLite; Nexus with SQLite on Kubernetes; restore from a `GET /backup` export.
- TLS between control plane and data plane; protected environments; other profiles than `local`, `api-management` and `custom`.
- Large databases, how long the migrations take there, the disk space of the new indexes, traffic during the upgrade, and its downtime:
  nothing was measured.
- A data plane that stays without a control plane longer than `FERRUM_DP_CONFIG_MAX_STALE_SECONDS`.
- A `deploy` cut off while the Nexus migrate command runs, and a failed migration.
- GitForgeOps, Anvil, Alloy and Migration: they are not part of a deployed stack here. On kind, `verify` skips the Anvil acceptance.
  The [local suites](2026-12-29-local.md) of the same day cover the integrations, without Anvil.
