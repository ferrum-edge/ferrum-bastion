# Rehearsal of the upgrade to the 1.5.0 products and its recovery, 2026-12-29 (UTC)

The first rehearsal of the [upgrade guide](../guides/upgrading.md) in which both databases really migrate: stacks that
Bastion 1.4.0 had deployed with suite 2026.12.1, with data, were upgraded to 2026.12.2, checked, and put back on 2026.12.1
from the backup taken before the upgrade. The upgrade and the recovery passed in every run. There were two rounds:

| Round | Content of suite 2026.12.2 | Bastion commit | What ran (UTC) |
|---|---|---|---|
| 1, the full rehearsal | **provisional in one entry, Anvil** | `b89ee7be29e7b4116e5e7a8fcaa377a30f1490ca` | 11:19 to 11:51: Docker Compose (three stacks), kind, and two systemd containers with a control plane and a data plane as separate targets; also upgrades that were cut off |
| 2, the final suite | **as released** | `cac0e48b486e39f16e9290d4164c832f22c3dfcd` | 14:35 to 14:42: one upgrade and one recovery each on Compose A and on kind |

In round 1 Anvil 1.5.0 was not published yet, and `suite-release.py` refuses Anvil 1.4.0 beside Edge 1.5.0. Its entry held an
invented commit and invented checksums (zeros). All other entries were the published releases, resolved by the tool, and
`make catalog-online` failed on the four Anvil checksums only. No step below downloads, starts or calls Anvil.

Before round 2 the suite was generated again from the published releases. In the catalog only the Anvil entry changed
(commit, date, checksums), and a comment in `catalog/products/edge.yaml`. The README and the notes of the Nexus chart
changed too. A lock contains the Anvil commit and that chart's digest. A comparison of the locks of both rounds showed
these two differences (with the catalog digest that follows from the first), and on kind the Nexus image, which was
built again. Nothing else differs.

## Suite upgrade 2026.12.1 to 2026.12.2

- Commit: `cac0e48b486e39f16e9290d4164c832f22c3dfcd`
- Target: kubernetes (kind v0.32.0, Kubernetes v1.36.1, one node), round 2; the other stacks are in the tables below
- Lock before: `sha256:b647ea80b2136c2d427bcb5913387e6686a3ddc08f47bf3b6d0b95b32c07ef29`
- Lock after: `sha256:6ebcecb07e86dad6c0e2ef3e10dc9770d106c7b28cc62100d8068124211e5f82`
- Upgrade: pass
- Recovery: pass

In both rounds the new `ferrum-bastion` was built from the commit above with one uncommitted change, as the guide for
maintainers says: `upgradeFrom: ["2026.12.1"]` in `catalog/releases/2026.12.2.yaml`. Without it `lock` refuses the move.
The old program was a local build of the tag `v1.4.0`, not the published file. Lock digests are the ones `ferrum-bastion
history` prints.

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
| Round 2, Compose A | as above | `410ea1a816dc` | `df0b82aa7e2e` |
| Round 2, kind | as above | `b647ea80b213` | `6ebcecb07e86` |

Round 2 used the same Compose A and kind stacks, with the same data, after round 1 had put them back on 2026.12.1. The
other rows are round 1.

One arm64 workstation: macOS 27.2.1, Docker 29.5.2 (colima), Docker Compose 5.5.1 as `docker-compose`, kind v0.32.0,
kubectl v1.37.3, Helm v4.2.0, ansible-core 2.22.1. The two "VMs" were privileged Ubuntu 24.04 containers with systemd
255 as PID 1, reached over SSH; Docker 29.10.2 inside the first one ran Foundry and Nexus. On kind and on the VM, Nexus
came from a local registry (`build nexus --push`).

## Data and checks

Made through the public APIs on 2026.12.1, in each of the six environments: a Nexus administrator, a published API with
route enforcement, two clients with a key each (one grant approved, one approved and then revoked), 16 audit entries;
and through Edge's admin API a proxy written by hand, and a proxy and a consumer in a second namespace.

The 18 checks: portal health `ok`, administrator sign-in, `GET /api/health/edge`; the approved key gets 200 from the
backend, the revoked key 403, no key 401; the hand-written proxy gets 200; every audit entry is there; every resource of
both namespaces is there (`GET /backup`, ten lists). After the upgrade a third client was added and the first client's
grant revoked. Two more checks after going back: the third client's key gets 401 and its account is gone. The 200 of the
first client then proves that its revocation was undone.

## Runs of round 1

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

### Commands and exit codes

The commands are those of the [guide](../guides/upgrading.md) at the round's commit, with `<env>` = `dev`. Numbers are exit
codes. `ferrum-bastion` is the new program.

| Command | Compose A, B | kind | VM | Round 2: Compose A | Round 2: kind |
|---|---|---|---|---|---|
| `ferrum-bastion lock --check` on the lock of 1.4.0 | 3 | 3 | 3 | 3 | 3 |
| `ferrum-bastion lock` | 0 | 0 | 0 | 0 | 0 |
| `ferrum-bastion deploy --env dev --non-interactive` | 0 | 0 | 0 | 0 | 0 |
| `ferrum-bastion verify --env dev` | 0 | 0 | 0 | 0 | 0 |
| `ferrum-bastion build nexus --tag <name>:1.5.0`, on kind and VM with `--push <local registry>` | 0 | 0 | 0 | 0 | 0 |
| `ferrum-bastion validate`, `lock`, `plan --env dev`, each | 0 | 0 | 0 | 0 | 0 |
| `ferrum-edge validate` with 1.5.0 | 0 | 0 | 0 | 0 | 0 |
| `ferrum-edge validate -m database --backup <export>`, for each of the two namespaces | 0 | 0 | 0 | 0 | 0 |
| Stop Nexus: `docker compose stop nexus`, `kubectl scale deployment -l … --replicas=0`, `systemctl stop ferrum-nexus` | 0 | 0 | 0 | 0 | 0 |
| `ferrum-bastion deploy --env dev --non-interactive`, on kind with `--timeout 150` | **1** | **1** | **1** | **1** | **1** |
| Stop Nexus again | 0 | 0 | 0 | 0 | 0 |
| `node server/dist/db/migrate-cli.js` as the guide starts it | `Schema ready` | `Schema ready`, Job complete | `Schema ready` | `Schema ready` | `Schema ready`, Job complete |
| `ferrum-bastion deploy --env dev --non-interactive`; on the VM first with `--target dp` | 0 | 0 | 0, 0 | 0 | 0 |
| `ferrum-bastion verify --env dev` | 0 | 0 | 0 | 0 | 0 |
| **18 checks** | 18, 18 | 18 | 18 | 18 | 18 |
| `git revert --no-edit HEAD`, then `ferrum-bastion lock --check` | 0 | 0 | 0 | 0 | 0 |
| `ferrum-bastion deploy --env dev --non-interactive` | 0 | 0 | 0 | 0 | 0 |
| `ferrum-bastion verify --env dev` | 0 | 0 | 0 | 0 | 0 |
| **20 checks** | 20, 20 | 20 | 20 | 20 | 20 |

The first `deploy` to 2026.12.2 is meant to fail (BST-6004, or the playbook's failure on the VM). The exit code of the
migrate command was not written down on its own, only its output and the ledger; on kind the Job counts as complete only
with exit 0. Each backup (`pg_dump --format=custom`, SQLite file) was read back before the upgrade; in round 2 the dumps
held 18 tables of Edge and 33 of Nexus with data. The restores ran with `pg_restore --exit-on-error`, and the script
stopped at the first command that failed; none did. Durations of `deploy` in round 2: Compose A 6 s (fails), 4 s, 7 s
(back); kind 170 s (fails), 18 s, 22 s (back).

The program without a local edit, built after this record had put 2026.12.1 into `upgradeFrom` (commit
`1f5bb08`), accepted both locks of each round 2 stack (`lock --check` exit 0). `lock` moved both stacks from 2026.12.1
to 2026.12.2 (exit 0) and wrote the same files, byte for byte.

### What the runs showed

- **The error is clear.** Nexus says: "This database needs schema migrations this release ships
  (016_access_requests_latest, 017_api_specs_rolled_back_from_index), and the server never applies migrations at
  startup; nothing was changed." Bastion itself reports BST-6004; the reason is in the Nexus log. Edge logged `Applied
  migration V2: config_changes_type_index`.
- **The refusals are clear.** Edge 1.4.0: `migration history integrity check failed: kind=unknown_applied_version`,
  version 2. Nexus 1.4.0: "This database records schema migrations this build of Ferrum Nexus does not know".
- **Data plane on its own target.** With the control plane on 1.5.0 the data plane stayed on 1.4.0 and kept serving: 14 of 18
  checks passed, the other four need the portal, which was down. The new control plane refused its subscription (`build
  mismatch`). `deploy --target dp` then worked in 27 s, before Nexus was up again.
- **The reverted lock** of the prepared stacks was current as it was (`lock --check` exit 0).

## Upgrades that were cut off

All in round 1. `deploy` ended with 137 in the rows with SIGKILL and with 1 in the row with SIGINT.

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

After every cut on kind and on the VM, and after the second one on Compose A, a proxy was written through Edge's admin
API; after going back it was gone (404). Only Compose B, whose upgrade was finished first, had a third client to lose:
in the other rows the two extra checks have nothing to find. After the first cut of Compose A nothing was written.

## Staging and production (Compose C)

Round 1, `deploy --env staging` and `deploy --env production`, each with `--non-interactive`.

- Production refused every new lock until staging had deployed and verified it (exit 5, BST-5103): the re-locked
  2026.12.1, 2026.12.2 (also after staging's first, failed `deploy`), and on the way back the reverted lock, also after
  production's databases were restored.
- Both environments passed 18 checks after the upgrade and 20 after going back, staging first.
- **Without the preparation** (the lock of 1.4.0 moved straight to 2026.12.2; staging only) the upgrade worked too, but
  the reverted lock was refused (exit 3, BST-4001). `lock` after the revert, then staging and production, fixed it: 20
  checks pass in both.

## What failed first

- An earlier trial on the same day, with provisional products, found one product fault and several wrong commands. The
  fault: the Nexus image depended on the caller's umask (fixed in `9fbb940`). The commands of the guide were corrected
  in `e676e4c`. All runs above came after that, on new deployments of Bastion 1.4.0.
- Some cuts came too early, before Edge had migrated: on Compose the trigger was the new container, on the VM the
  version of the installed binary. Those stacks were put back and cut again with the migration itself as the trigger.

## Teardown

`ferrum-bastion destroy --env <env> --confirm <env> --delete-data --non-interactive`, then a look for containers,
networks and volumes that carry the stack's name:

| Stack | Exit | Left over |
|---|---|---|
| Compose B | 0 | nothing |
| Compose C, production, then staging | 0, 0 | nothing |
| Compose A, after round 2 | 0 | nothing |
| kind, after round 2 | 0 | nothing: the namespace `ferrum` is gone, and no persistent volume or cluster role with the stack's name exists |
| VM | `destroy` was not run at the end: the two systemd containers and the database container were removed with their volumes | nothing |

## Not covered

- Round 2 did not repeat Compose B and C, the VM stack, the cut-off upgrades and the refusals of the 1.4.0 products.
- Real virtual machines or hosts, more than one host per target, RHEL, SELinux; managed Kubernetes, managed databases, every
  cloud blueprint; several nodes, autoscalers, an ingress or load balancer; `cp-dp` on Kubernetes or Compose.
- MySQL and MongoDB; Edge on SQLite; Nexus with SQLite on Kubernetes; restore from a `GET /backup` export.
- TLS between control plane and data plane; protected environments; other profiles than `local`, `api-management` and
  `custom`.
- Large databases, how long the migrations take there, the disk space of the new indexes, traffic during the upgrade,
  and its downtime: nothing was measured.
- A data plane that stays without a control plane longer than `FERRUM_DP_CONFIG_MAX_STALE_SECONDS`.
- A `deploy` cut off while the Nexus migrate command runs, and a failed migration.
- GitForgeOps, Anvil, Alloy and Migration: they are not part of a deployed stack here. On kind, `verify` skips the Anvil
  acceptance. The [local suites](2026-12-29-local.md) of the same day cover the integrations.
