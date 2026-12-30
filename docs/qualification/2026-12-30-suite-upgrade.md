# Rehearsal of the upgrade to the 1.6.0 products and its recovery, 2026-12-30 (UTC)

Stacks that the published Bastion 1.5.0 had deployed with suite 2026.12.2, with data, were upgraded to 2026.12.3, checked,
and put back on 2026.12.2 from the backup taken before the upgrade. The upgrade and the recovery passed in every run. In
this upgrade only Nexus migrates its database; Edge does not. All runs took place from 13:06 to 13:36, with the suite as
released.

## Suite upgrade 2026.12.2 to 2026.12.3

- Commit: `9048677d825815dc531b30eb3fe6e903a402e678`
- Target: kubernetes (kind v0.32.0, Kubernetes v1.36.1, one node); the other stacks are in the tables below
- Lock before: `sha256:8424f64d3c540ad3f4b83f11ad05947b17ead094ec9d6c174311196d8221a724`
- Lock after: `sha256:08c4e5c381fd355e994ca8ad625acc1c91d22cde87d062b152062dfdc644b690`
- Upgrade: pass
- Recovery: pass

The new `ferrum-bastion` was built from the commit above with one uncommitted change, as the guide for maintainers says:
`upgradeFrom: ["2026.12.2"]` in `catalog/releases/2026.12.3.yaml`. Without it `lock` refuses the move. The old program was
the published `ferrum-bastion-macos-aarch64-1.5.0.tar.gz`, with its checksum and the signature of `SHA256SUMS` verified.
Lock digests are the ones `ferrum-bastion history` prints.

## Subject

| Item | 2026.12.2 | 2026.12.3 |
|---|---|---|
| Edge | 1.5.0 `sha256:12751507a8188894a3362439aa1eb3333bc90abddc6d4d5337608fe0fe34aa12` | 1.6.0 `sha256:ee8f41fba300e079d6955a0a88442904db18722513c74c68d3636b6e3099e076` |
| Foundry, static login | 1.5.0 `sha256:8cb67683cf25e9f00e2332bcc50cc6b47b63c70b24bc674cbd95527a178e4167` | 1.6.0 `sha256:956b4758726fec5ba00a5ea947b5ce7343683bfffe2f877b17cdbbb113522d24` |
| Nexus, `build nexus` | 1.5.0, commit `8dc73e8` | 1.6.0, commit `b055ae5` |
| PostgreSQL | 16.16 | the same image |

| Stack | Lock written by 1.5.0 | Same suite, locked by the new program | 2026.12.3 |
|---|---|---|---|
| Compose A: Edge and Nexus on PostgreSQL | `9ad4b6711815` | `6705ff71a9fb` | `6a2a0ba21633` |
| Compose B: Nexus on SQLite | `9aaf863cc445` | `6941090e46e0` | `4a23057a41f3` |
| Compose C: staging, and production with `promotesFrom: staging` | `5716ac7c8740` | `eeccb9613e25` | `c7f42807edb6` |
| kind: two Edge replicas, TLS on the admin API, Nexus on PostgreSQL | `1e775fe68d7c` | `8424f64d3c54` | `08c4e5c381fd` |
| VM: target `cp` with Edge (`cp` mode), Foundry and Nexus (SQLite); target `dp` with a data plane; referenced PostgreSQL | `a639a20bcc86` | `86fe3be45e01` | `834c51f50c80` |

On kind and on the VM the Nexus image was built and pushed again for each of the three upgrades below. Each build has
another digest, so the other two locks of 2026.12.3 differ from the ones in the table (kind `e2226c38d28e` and
`9872c541de1c`, VM `2df46a785d1b` and `850bfac4bbba`).

One arm64 workstation: macOS 27.2.1, Docker 29.5.2 (colima), Docker Compose 5.5.1, kind v0.32.0, kubectl v1.37.3, Helm
v4.2.0, ansible-core 2.22.1. The two "VMs" were privileged Ubuntu 24.04 containers with systemd 255 as PID 1, reached over
SSH; Docker 29.10.2 inside the first one ran Foundry and Nexus. On kind and on the VM, Nexus came from a local registry
(`build nexus --push`).

## Data and checks

Made through the public APIs on 2026.12.2, in each of the six environments: a Nexus administrator, a published API with
route enforcement, two clients with a key each (one grant approved, one approved and then revoked), 16 audit entries;
and through Edge's admin API a proxy written by hand, and a proxy and a consumer in a second namespace.

The 18 checks: portal health `ok`, administrator sign-in, `GET /api/health/edge`; the approved key gets 200 from the
backend, the revoked key 403, no key 401; the hand-written proxy gets 200; every audit entry is there; every resource of
both namespaces is there (`GET /backup`, ten lists). After the upgrade a third client was added and the first client's
grant revoked. Two more checks after going back: the third client's key gets 401 and its account is gone. The 200 of the
first client then proves that its revocation was undone.

## Back before the migrate command

The first `deploy` to 2026.12.3 stops at Nexus, so an operator can turn around there. On each of the stacks Compose A,
Compose B, kind and VM:

| Step | Result |
|---|---|
| Paired backup, first `deploy` to 2026.12.3 | fails at Nexus, exit 1 |
| A proxy written through the admin API of the new Edge | 200 |
| Stop the writers, revert, `deploy`, `verify`, **without a restore** | exit 0; 18 checks pass, and the proxy written after the backup is still there |
| Stop the writers, restore both databases, `deploy`, `verify` | exit 0; 18 checks pass, and that proxy is gone (404) |

Nothing had migrated at that point, so 1.5.0 started on both databases as they were. The guide restores them all the same: a
backup leads to a known state, and what was written since then does not stay by accident.

## The full upgrade and the way back

| Step | Compose A | Compose B | kind | VM |
|---|---|---|---|---|
| New program, old lock | refused, exit 3 | refused, exit 3 | refused, exit 3 | refused, exit 3 |
| `lock` of 2026.12.2, `deploy`, `verify` | pass | pass | pass | pass |
| `ferrum-edge validate` with 1.6.0: settings, export of each namespace | pass | pass | pass | pass, with the release binary under `systemd-run` |
| Stop Nexus, paired backup, first `deploy` to 2026.12.3 | fails at Nexus after 6 s | fails at Nexus after 6 s | fails at Nexus after 168 s with `--timeout 150` | `cp` fails at Nexus after 279 s; `dp` is not started |
| Edge's migrations then (`_ferrum_migrations`) | version 2, as before | version 2, as before | version 2, as before | version 2, as before |
| Nexus ledger then | base entry, 016 and 017 | the same | the same | the same |
| Migrate command of Nexus 1.6.0 | `Schema ready` | `Schema ready` | `Schema ready`, as a Job | `Schema ready`, as a one-off unit |
| Ledger then | also `018_consumers_namespace_created` `applied` | the same | the same | the same |
| Second `deploy`, `verify`, 18 checks | pass | pass | pass | pass |
| Edge 1.5.0 on the database that 1.6.0 used | starts, healthy | starts, healthy | starts, ready | starts, healthy |
| Nexus 1.5.0 on the migrated database: server, migrate command | both refuse, exit 1 | both refuse, exit 1 | server refuses, exit 1 (migrate command not tried) | both refuse, exit 1 |
| Revert and `deploy` **without a restore** | not tried | **fails at Nexus, exit 1** | not tried | not tried |
| Stop the writers, restore both databases, revert, `deploy`, `verify` | pass | pass | pass | pass |
| 20 checks after going back | pass | pass | pass | pass |

### Commands and exit codes

The commands are those of the [guide](../guides/upgrading.md) at the commit above, with `<env>` = `dev`. Numbers are exit
codes. `ferrum-bastion` is the new program.

| Command | Compose A, B | kind | VM |
|---|---|---|---|
| `ferrum-bastion lock --check` on the lock of 1.5.0 | 3 | 3 | 3 |
| `ferrum-bastion lock` | 0 | 0 | 0 |
| `ferrum-bastion deploy --env dev --non-interactive` | 0 | 0 | 0 |
| `ferrum-bastion verify --env dev` | 0 | 0 | 0 |
| `ferrum-bastion build nexus --tag <name>:1.6.0`, on kind and VM with `--push <local registry>` | 0 | 0 | 0 |
| `ferrum-bastion validate`, `lock`, `plan --env dev`, each | 0 | 0 | 0 |
| `ferrum-edge validate` with 1.6.0 | 0 | 0 | 0 |
| `ferrum-edge validate -m database --backup <export>` (on the VM `-m cp`), for each of the two namespaces | 0 | 0 | 0 |
| Stop Nexus: `docker compose stop nexus`, `kubectl scale deployment -l … --replicas=0`, `systemctl stop ferrum-nexus` | 0 | 0 | 0 |
| `ferrum-bastion deploy --env dev --non-interactive`, on kind with `--timeout 150` | **1** | **1** | **1** |
| Stop Nexus again | 0 | 0 | 0 |
| `node server/dist/db/migrate-cli.js` as the guide starts it | `Schema ready` | `Schema ready`, Job complete | `Schema ready`, start of the unit 0 |
| `ferrum-bastion deploy --env dev --non-interactive`; on the VM first with `--target dp` | 0 | 0 | 0, 0 |
| `ferrum-bastion verify --env dev` | 0 | 0 | 0 |
| **18 checks** | 18, 18 | 18 | 18 |
| `git revert --no-edit HEAD`, then `ferrum-bastion lock --check` | 0 | 0 | 0 |
| `ferrum-bastion deploy --env dev --non-interactive` | 0 | 0 | 0 |
| `ferrum-bastion verify --env dev` | 0 | 0 | 0 |
| **20 checks** | 20, 20 | 20 | 20 |

The first `deploy` to 2026.12.3 is meant to fail (BST-6004). The exit code of the migrate command was not written down on
its own on Compose, only its output and the ledger; on kind the Job counts as complete only with exit 0. Each PostgreSQL
backup (`pg_dump --format=custom`) was read back before the upgrade: 18 tables of Edge and 33 of Nexus with data. The
restores ran with `pg_restore --exit-on-error`, and the script stopped at the first command that failed; none did. After
going back, the lock files were those of the prepared stacks again, byte for byte.

The program without a local edit, built after this record had put 2026.12.2 into `upgradeFrom`
(commit `4ef97bf`), accepted the 2026.12.2 lock of Compose stack A and of the kind stack (`lock --check` exit 0). `lock`
moved a copy of each stack file from 2026.12.2 to 2026.12.3 (exit 0) and wrote the same files as in the rehearsal, byte for
byte.

### What the runs showed

- **The error is clear.** Nexus says: "This database needs schema migrations this release ships
  (018_consumers_namespace_created), and the server never applies migrations at startup; nothing was changed." Bastion
  itself reports BST-6004; the reason is in the Nexus log.
- **Only Nexus stands in the way back.** Edge 1.5.0 starts on the database that 1.6.0 used. Nexus 1.5.0 says: "This database
  records schema migrations this build of Ferrum Nexus does not know (018_consumers_namespace_created)". So a revert
  without the restore fails at Nexus.
- **Data plane on its own target.** With the control plane on 1.6.0 the data plane stayed on 1.5.0 and its service stayed
  active. `deploy --target dp` then worked in 23 s, before Nexus was up again.

## Upgrades that were cut off

`deploy` ended with 137 in the rows with SIGKILL and with 1 in the row with SIGINT. No Nexus database had migrated yet.

| Stack | Cut | From there |
|---|---|---|
| Compose A | SIGKILL when the new Edge container existed but had not started | back: restore, revert, `deploy`, `verify`, 20 checks pass |
| Compose A, again | SIGKILL when the new Edge was healthy | back as above, 20 checks pass |
| Compose B | SIGINT at the first point of Compose A | forward: `deploy --resume` (Nexus refuses, exit 1), migrate command, `--resume` again (exit 0), 18 checks pass. Then back, 20 checks pass |
| kind | SIGKILL during `helm upgrade` of Nexus, while old and new Edge pods ran side by side | back after the steps below, 20 checks pass |
| VM | SIGKILL when the control plane ran the new Edge; `dp` still 1.5.0 | back, 20 checks pass |

On kind the killed run left what the guide describes: a `helm` process, which was ended first; a `pending-upgrade` revision
of `ferrum-nexus`, whose Secret was deleted; and the Lease (`deploy` exit 1 with BST-5002 until `--force-unlock`).

After the cuts on kind, on the VM and the second one on Compose A, a proxy was written through Edge's admin API; after
going back it was gone (404). Only Compose B, whose upgrade was finished first, had a third client to lose: in the other
rows the two extra checks have nothing to find. After the first cut of Compose A nothing was written.

One more run on Compose A stopped on purpose between the migrate command and the second `deploy`, and went back from there:
restore, revert, `deploy`, `verify`, 20 checks pass.

## Staging and production (Compose C)

`deploy --env staging` and `deploy --env production`, each with `--non-interactive`.

- Production refused every new lock until staging had deployed and verified it (exit 5, BST-5103): the re-locked
  2026.12.2, 2026.12.3 (also after staging's first, failed `deploy`), and on the way back the reverted lock, also after
  production's databases were restored.
- Both environments passed 18 checks after the upgrade and 20 after going back, staging first.
- **Without the preparation** (the lock of 1.5.0 moved straight to 2026.12.3; staging only) the upgrade worked too, but
  the reverted lock was refused (exit 3, BST-4001). `lock` after the revert, then staging and production, fixed it: 20
  checks pass in both.

## The Compose bundle without the CLI

The section "Upgrade" of `containers/compose/README.md`, by hand, on one stack with Nexus on SQLite: stop Nexus, back up
(`pg_dump`, copy of the SQLite file), start the new Edge, run the migrate command, start everything. Every command ended
with 0, and the portal's health was `ok`. Going back was not tried with the bundle alone.

## What failed first

No product and no command of the guide failed. Two faults of the test script itself:

- In the run between the migrate command and the second `deploy`, the script's own reading of Edge's migration version and of
  the Nexus ledger failed, because it called itself by a relative path. The migrate command had printed `Schema ready`.
- After the resumed upgrade of Compose B, the rest of the script did not run, because a Docker command had read it as its
  input. The checks were then started on their own.

## Teardown

At 16:49, after the local suites of the same day, with the new program:
`ferrum-bastion destroy --env <env> --confirm <env> --delete-data --non-interactive`. The stacks had been stopped in between;
the VM and kind containers were started again for it. The test backend was disconnected from the Compose networks first.

| Stack | Exit | Left over |
|---|---|---|
| Compose A | 0 | nothing: no container, network or volume with the stack's name |
| Compose B | 0 | nothing, checked the same way |
| Compose C, production, then staging | 0, 0 | nothing, checked the same way |
| kind | 0 | nothing: no Helm release, no object with the stack's label, the namespace `ferrum` and the persistent volume are gone |
| VM, both targets | 0 | nothing: no `ferrum` unit, binary, user, container, `/etc/ferrum` or `/var/lib/ferrum*` on either host |
| The Compose bundle without the CLI | 0 (`docker compose down -v`) | nothing |

The persistent volume on kind went about 25 seconds after `destroy` had ended, when the cluster's storage provisioner, just
started again, deleted it. The PostgreSQL of the VM stack is not Bastion's: its container, the two hosts and the kind cluster
were removed by hand afterwards.

## Not covered

- Real virtual machines or hosts, more than one host per target, RHEL, SELinux; managed Kubernetes, managed databases, every
  cloud blueprint; several nodes, autoscalers, an ingress or load balancer; `cp-dp` on Kubernetes or Compose.
- MySQL and MongoDB; Edge on SQLite; Nexus with SQLite on Kubernetes; restore from a `GET /backup` export.
- Configurations that Edge 1.6.0 newly refuses: the test data uses none of them.
- An upgrade from 2026.12.1 or older in one step: `lock` refuses it.
- TLS between control plane and data plane; protected environments; other profiles than `local`, `api-management` and
  `custom`.
- Large databases, how long the migration takes there, traffic during the upgrade, and its downtime: nothing was measured.
- A data plane that stays without a control plane longer than `FERRUM_DP_CONFIG_MAX_STALE_SECONDS`.
- A `deploy` cut off while the Nexus migrate command runs, and a failed migration.
- GitForgeOps, Anvil, Alloy and Migration: they are not part of a deployed stack here. On kind, `verify` skips the Anvil
  acceptance. The [local suites](2026-12-30-local.md) of the same day cover the integrations.
