# Rehearsal of the upgrade to the 1.7.0 products and its recovery, 2026-12-31 and 2027-01-01 (UTC)

Stacks that the published Bastion 1.6.0 had deployed with suite 2026.12.3, with data, were upgraded to 2027.01.0, checked, and
put back on 2026.12.3 in two ways: without a restore, and from the backup taken before the upgrade. No database migrates in
this upgrade. The upgrade and both ways back passed on every stack in both rounds:

| Round | Content of suite 2027.01.0 | Bastion commit | What ran (UTC) |
|---|---|---|---|
| 1, the full rehearsal | **provisional in three entries: GitForgeOps, Migration, Anvil** | a local commit, later rebased, with the provisional suite; neither is in the repository | 2026-12-31, 22:51 to 23:28: Docker Compose (three stacks and the bundle), kind, and two systemd containers with a control plane and a data plane as separate targets; also upgrades that were cut off |
| 2, the final suite | **as released** | `3234346` | 2027-01-01, 01:45 to 01:54: the upgrade and both ways back on Compose A and B, kind and the two systemd containers, and one upgrade on kind that was cut off |

In round 1 the three products were not published yet. Their entries had the commits of the prepared release branches and
invented checksums. All other entries were the published releases, resolved by the tool. No step below downloads, starts or
calls one of the three.

## Suite upgrade 2026.12.3 to 2027.01.0

- Commit: `323434687a840e0dc8b42827870438169e2b1baf`
- Target: kubernetes (kind v0.32.0, Kubernetes v1.36.1, one node), round 2; the other stacks are in the tables below
- Lock before: `sha256:3ed1e534c026022783686d626178e0b41bbd35ac2c8f258684d83cfc06a23c09`
- Lock after: `sha256:955ae5b88f1f731b22c66c3f4f187717251cb880a9edebc66c9171440be5b5e1`
- Upgrade: pass
- Recovery: pass

In both rounds the new `ferrum-bastion` was built with one uncommitted change, as the guide for maintainers says:
`upgradeFrom: ["2026.12.3"]` in `catalog/releases/2027.01.0.yaml`. Without it `lock` refuses the move. The old program was the
published `ferrum-bastion-macos-aarch64-1.6.0.tar.gz`, with its checksum and the signature of `SHA256SUMS` verified. Lock
digests are the ones `ferrum-bastion history` prints.

## Subject

| Item | 2026.12.3 | 2027.01.0 |
|---|---|---|
| Edge | 1.6.0 `sha256:ee8f41fba300e079d6955a0a88442904db18722513c74c68d3636b6e3099e076` | 1.7.0 `sha256:e64576587891c0a674c8c998f2ad932443ecb86c7e76eb40bafa4fdc15c2da69` |
| Foundry, static login | 1.6.0 `sha256:956b4758726fec5ba00a5ea947b5ce7343683bfffe2f877b17cdbbb113522d24` | 1.7.0 `sha256:331cf91b705cbb074ecb06a919648afa69eae714abc57286afa641e17461ba04` |
| Nexus, `build nexus` | 1.6.0, commit `b055ae5` | 1.7.0, commit `820015a` |
| PostgreSQL | 16.16 | the same image |

| Stack, round 1 | Lock written by 1.6.0 | Same suite, locked by the new program | New suite |
|---|---|---|---|
| Compose A: Edge and Nexus on PostgreSQL | `24fd9b6f40f3` | `239f64934d43` | `10b7d071cb88` |
| Compose B: Nexus on SQLite | `3c17afd02604` | `11f05478b36c` | `9b56aa9afefb` |
| Compose C: staging, and production with `promotesFrom: staging` | `72d8cfc82a1c` | `2884a47478d3` | `3cba8dc00c0f` |
| kind: two Edge replicas, TLS on the admin API, Nexus on PostgreSQL | `47ddc8105532` | `e9026f046215` | `aa8e4fcfb3ec` |
| VM: target `cp` with Edge (`cp` mode), Foundry and Nexus (SQLite); target `dp` with a data plane; referenced PostgreSQL | `eaa74ce7dc39` | `df821020b0ab` | `853dc8cae4ce` |

| Stack, round 2 | Lock written by 1.6.0 | Same suite, locked by the new program | New suite |
|---|---|---|---|
| Compose A | `24fd9b6f40f3` | `239f64934d43` | `8f84167cbbc2` |
| Compose B | `3c17afd02604` | `11f05478b36c` | `5ce8af2d5d67` |
| kind | `e008c21c4a8b` | `3ed1e534c026` | `955ae5b88f1f` |
| VM | `83c49a0e6d78` | `8adf75f5586f` | `4730f0db046c` |

On kind and on the VM the Nexus image was built and pushed again for each upgrade. Each build has another digest, so the
other locks of the new suite differ from the ones in the tables (round 1: kind `2e5ff3dfcd2e`, `3c323ec244ef` and
`3ff3d74889ce`, VM `79328dfa4957` and `965f41622f64`; round 2: kind `9d444abfad07`).

One arm64 workstation: macOS 27.2.1, Docker 29.5.2 (colima), Docker Compose 5.5.1, kind v0.32.0, kubectl v1.37.3, Helm
v4.2.0, ansible-core 2.22.1. The two "VMs" were privileged Ubuntu 24.04 containers with systemd as PID 1, reached over SSH;
Docker inside the first one ran Foundry and Nexus. On kind and on the VM, Nexus came from a local registry (`build nexus
--push`).

## Data and checks

Made through the public APIs on 2026.12.3, in each environment (six in round 1, four in round 2): a Nexus administrator, a
published API with route enforcement, two clients with a key each (one grant approved, one approved and then revoked), 16
audit entries; and through Edge's admin API a proxy written by hand, and a proxy and a consumer in a second namespace.

- **The 18 checks:** portal health `ok`, administrator sign-in, `GET /api/health/edge`; the approved key gets 200 from the
  backend, the revoked key 403, no key 401; the hand-written proxy gets 200; every audit entry is there; every resource of
  both namespaces is there (`GET /backup`, ten lists).
- **Three more after going back without a restore:** a proxy and a third client that were made on 1.7.0 still work, and the
  client can sign in.
- **Two more after going back with the restore:** the third client's key gets 401 and its account is gone. Where the first
  client's grant was revoked on 1.7.0, its 200 proves that the revocation was undone.
- **The running gateway:** `ferrum-edge --version` in every gateway, and the image digest (on the VM the checksum of the
  program that the process runs) compared with the lock.

## The upgrade and the ways back

| Step, both rounds | Compose A | Compose B | kind | VM |
|---|---|---|---|---|
| New program, old lock | refused, exit 3 | refused, exit 3 | refused, exit 3 | refused, exit 3 |
| `lock` of 2026.12.3, `deploy`, `verify`; the gateway is still 1.6.0 | pass | pass | pass | pass |
| `ferrum-edge validate` with 1.7.0: settings, export of each namespace | pass | pass | pass | pass, with the release binary under `systemd-run` |
| Stop Nexus, paired backup, **one** `deploy`, `verify` | pass, 9 and 8 s | pass, 9 and 8 s | pass, 28 s twice | pass, 91 and 95 s, `cp` and `dp` |
| Edge's migrations (`_ferrum_migrations`) and the Nexus ledger then | as before: version 2; base entry, 016, 017, 018 | the same | the same | the same |
| Every gateway runs Edge 1.7.0 with the digest of the lock | yes | yes | yes, both replicas | yes, control plane and data plane |
| 18 checks | pass | pass | pass | pass |
| Stop the writers, revert, `deploy`, `verify`, **without a restore** | pass | pass | pass | pass |
| Every gateway is 1.6.0 again; 21 checks | pass | pass | pass | pass |
| Then stop the writers, restore both databases, `deploy`, `verify`; 20 checks | pass | pass | pass | pass |
| Round 1 only: upgrade again; migrate command of Nexus 1.7.0; `deploy`; 18 checks | `Schema ready`, ledger unchanged; pass | the same | the same, as a Job | the same, as a one-off unit |
| Round 1 only: stop the writers, restore both databases, revert, `deploy`, `verify`; 20 checks | pass | pass | pass | pass |

### Commands and exit codes

The commands are those of the [guide](../guides/upgrading.md) at the commit above, with `<env>` = `dev`. Its section on
upgrades that were cut off got more steps between the rounds, for Nexus migrations and for VMs; those were not run.

`ferrum-bastion lock --check` on the lock of 1.6.0 ended with 3. All others ended with 0: `lock`, `deploy --env dev
--non-interactive`, `verify --env dev`, `build nexus`, `validate`, `plan --env dev`, `ferrum-edge validate` (settings, and `-m
database --backup`, on the VM `-m cp`), the migrate command, and after `git revert --no-edit HEAD` again `lock --check`,
`deploy` and `verify`.

Each PostgreSQL backup was read back before the upgrade: 18 tables of Edge and 33 of Nexus with data. The restores ran with
`pg_restore --exit-on-error`. After each way back the lock files were those of the prepared stacks again, byte for byte.

### What the runs showed

- **A new Bastion alone does not update the gateway.** After `lock` and `deploy` with 1.7.0 on suite 2026.12.3 every gateway
  was still Edge 1.6.0.
- **On kind the old gateway pods end later than `deploy`.** Right after `deploy` and `verify` had succeeded, two pods of 1.6.0
  were still ending next to the two new ones (seen in a practice run before round 1).

## Upgrades that were cut off

`deploy` ended with 137 in the rows with SIGKILL and with 1 in the row with SIGINT.

| Stack | Cut | From there |
|---|---|---|
| Compose A | SIGKILL when the new Edge container existed but had not started | back: restore, revert, `deploy`, `verify`, 20 checks pass |
| Compose A, again | SIGKILL when the new Edge was healthy | back as above, 20 checks pass |
| Compose A, a third time | the same | back **without a restore**, 18 checks pass |
| Compose B | SIGINT at the first point of Compose A | forward: `deploy --resume` (exit 0), 18 checks pass. Then back, 20 checks pass |
| kind | SIGKILL during `helm upgrade` of Nexus, while old and new Edge pods ran side by side | the `helm` process that was left finished the upgrade of Nexus by itself. Back: `deploy` was refused (BST-5002) until `--force-unlock`, 20 checks pass |
| kind, again | the same, and the `helm` process was killed too | a `pending-upgrade` revision of `ferrum-nexus` was left and its Secret deleted. Back: BST-5002, then `--force-unlock`; `deploy` and `verify` pass. **The 20 checks did not run**: see "What failed first" |
| kind, round 2 | as in the row above | as in the row above, and the 20 checks pass |
| VM | SIGKILL when the control plane ran the new Edge; `dp` still 1.6.0 | back, 20 checks pass |

All rows but the one of round 2 are from round 1. After the first cut on kind, the one of round 2, the one on the VM and the
second one on Compose A, a proxy was written through Edge's admin API. After going back with the restore it was gone (404).

## Staging and production (Compose C), round 1

- Production refused every new lock until staging had deployed and verified it (exit 5, BST-5103): the re-locked 2026.12.3, the
  new suite, and on the way back the reverted lock, also after production's databases were restored.
- Both environments passed 18 checks after the upgrade and 20 after going back, staging first.
- **Without the preparation** (the lock of 1.6.0 moved straight to the new suite; staging only) the upgrade worked too, but the
  reverted lock was refused (exit 3, BST-4001). `lock` after the revert, then staging and production, fixed it: 20 checks pass
  in both.

## The Compose bundle without the CLI, round 1

The section "Upgrade" of `containers/compose/README.md`, by hand, on one stack with Nexus on SQLite: stop Nexus, back up
(`pg_dump`, copy of the SQLite file), start the new Edge, run the migrate command (`Schema ready`, nothing to do), start
everything. Every command ended with 0, and the portal's health was `ok`. Going back was not tried with the bundle alone.

## What failed first

No product and no command of the guide failed. Faults of the test's own scripts and set-up:

- Two Compose stacks could not run side by side at first: the default network range comes from the project name, and both names
  gave the same one. `deploy` said so and named the setting. Both stacks then had a `compose.networkSubnet`.
- After the second cut on kind the checks could not run, because the Compose bundle of the test used the same local ports. The
  bundle has its own ports since then, and round 2 repeated this cut with all checks.

## Teardown

`ferrum-bastion destroy --env <env> --confirm <env> --delete-data --non-interactive` with the new program: exit 0 for every
environment, in round 1 on 2026-12-31, 23:28 to 23:30, in round 2 on 2027-01-01, 01:53 to 01:55. On Compose no container,
network or volume with a stack's name was left. On kind the namespace `ferrum` and the persistent volume were gone. On the two
hosts no `ferrum` unit, binary, user, container, `/etc/ferrum` or `/var/lib/ferrum*` was left.

## Not covered

- Real virtual machines or hosts, more than one host per target, RHEL, SELinux; managed Kubernetes, managed databases, every
  cloud blueprint; several nodes, autoscalers, an ingress or load balancer; `cp-dp` on Kubernetes or Compose.
- MySQL and MongoDB; Edge on SQLite; Nexus with SQLite on Kubernetes; restore from a `GET /backup` export.
- Not repeated with the final suite, so only tested with the provisional entries of round 1: staging and production, the
  bundle without the CLI, the migrate command, and every cut but the one on kind.
- **AI plugins**: the test data uses none. That Edge 1.7.0 fixes GHSA-7qw3-mh9h-85g8 was not tested here, only that every
  gateway runs that release.
- An upgrade from 2026.12.2 or older in one step: `lock` refuses it.
- TLS between control plane and data plane; protected environments; other profiles than `local`, `api-management` and
  `custom`.
- Large databases, traffic during the upgrade, and its downtime: nothing was measured.
- A data plane that stays without a control plane longer than `FERRUM_DP_CONFIG_MAX_STALE_SECONDS`.
- GitForgeOps, Anvil, Alloy and Migration: they are not part of a deployed stack here. On kind, `verify` skips the Anvil
  acceptance.
