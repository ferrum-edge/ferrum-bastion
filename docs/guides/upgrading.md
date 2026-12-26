# Upgrading a stack to a newer suite release

A stack runs exactly one suite release: the `spec.suite` of its `ferrum-stack.yaml`, pinned by
`ferrum-stack.lock` (ADR-0004). Upgrading means moving `spec.suite` to a newer suite, re-locking,
reviewing what changes, and deploying environment by environment. Nothing upgrades on its own: a
newer upstream release or a newer Bastion build never changes what a stack deploys (ADR-0011,
ADR-0012).

The examples below write `<from>` for the suite the stack runs now and `<to>` for the suite it moves
to, both `YYYY.MM.N` ids.

**One upgrade path is offered: 2026.12.0 to 2026.12.1**, in builds newer than Bastion 1.4.0. Bastion 1.4.0
itself offers none: there `lock` refuses the move (BST-2004). The upgrade and the recovery were rehearsed on
Docker Compose and on a one-node kind cluster, not on VMs, managed Kubernetes or cloud databases
([what has been exercised](#what-has-been-exercised)). A path is listed only after such a rehearsal
([new suite release](new-suite-release.md), section 7).

## Before you start

- **Read what changes.** `catalog/releases/<to>.yaml` lists every product version of the suite, the
  evidence that they declare each other, and notes. Each product's catalog entry
  (`catalog/products/<product>.yaml`) links its upstream release notes. Read the upgrade notes of
  every release between the two versions, not only the last.
- **Know what migrates, and when.** Bastion has no backup, migrate or rollback command (ADR-0011);
  the commands below are the products' and the platform's own.

  | Component | Schema change | After it |
  |---|---|---|
  | Edge in `database` or `cp` mode | Applies pending migrations when the new version starts (`ferrum-edge@v1.4.0 docs/migrations.md`). | After a migration the old version refuses the database: going back is a restore. |
  | Edge in `file` or `dp` mode | No database. | Deploy the old version. |
  | Nexus | Never migrates an existing database on start: while migrations are pending the server refuses to start. An operator runs the migrate command once, with every Nexus instance stopped (`ferrum-nexus@v1.4.0 docs/operations.md`, "Upgrading Nexus"). | After a migration the old version refuses the database: going back is a restore. |
  | Foundry | Stateless. | Deploy the old version. |

  A release without migrations leaves the database as it is, but a Nexus release supports only its own
  Edge release. Go back to the old pair by restoring the paired backup in that case too.

- **Plan a maintenance window** when the stack runs Nexus or Edge with a database. The portal is down
  from the backup until the new Nexus starts, and nobody may write through Edge's admin API (Foundry,
  GitForgeOps, scripts) in that time: a later restore loses those writes. A control plane and its
  data planes must run the same build identity (`<version>+configsync.r<revision>`, in the suite's
  notes), so upgrade all of a control plane's data planes in the same window.
- **Plan the way back before the way forward.** With `promotesFrom`, going back in production means
  going back in every environment it promotes from first, each from its own backup
  ([Going back](#going-back)). Keep the paired backup of every upgraded environment until the last one
  runs the new suite and is verified.
- **Rehearse on a copy** of the production databases first.
- **State written before 1.4.0** has no record of what was deployed. With such a state directory
  `verify` exits with 4 and `drift` reports `not-checked` until the next successful `deploy` or `apply`
  writes that record (for managed infrastructure, `provision` or `apply`). Neither result says that something is wrong. To have a verified starting point,
  deploy the suite you run now with the new Bastion build before you change `spec.suite`.
- **Fleets that a blueprint installs have no in-place procedure.** This is a `vm` target with managed
  infrastructure and neither `vm.hosts` nor `vm.inventoryFile`, for example `aws-vm-fleet`: its instances
  install Edge at boot, from the release in the launch template. `deploy` does not install anything there
  and only probes the endpoints, so after a suite change it can succeed while the old release still
  runs. `provision` and `apply` would replace the instances, but nobody has run that as an upgrade or
  gone back from it. Do not use sections 4 and 5 for such a target. Instead create a second stack, with
  its own name, infrastructure state key and databases, on the new suite. Test it as a new
  installation, move traffic to it, and destroy the old stack once you no longer need to return to it.
- **Upgrade one suite at a time.** `lock` refuses a suite that does not list yours in `upgradeFrom`.

## 1. Get a Bastion build that knows the new suite

Each `ferrum-bastion` build embeds the catalog. A build that adds a suite keeps every older suite,
so stacks that have not moved keep locking and rendering what they did. A newer Bastion version
alone never makes a lock stale.

```bash
ferrum-bastion catalog suites
```

The current suite (the newest stable, supported one) is marked `current`; new stacks start on it.
`-o json` adds each suite's `upgradeFrom`. For an existing stack, `ferrum-bastion lock` says when a
newer suite exists. In JSON it reports `newerSuite.id`, and `newerSuite.upgradesFromThisSuite` says
whether that suite upgrades in place from the stack's suite.

## 2. Move the stack file, build Nexus and re-lock

1. Change `spec.suite` from `<from>` to `<to>` in `ferrum-stack.yaml`.
2. If the stack runs Nexus, build its image. Nexus publishes none, so every suite that moves Nexus
   needs a new one. `build nexus` takes the commit from the suite in the stack file:

   ```bash
   ferrum-bastion build nexus --push registry.example.com/ferrum/ferrum-nexus
   ```

   Put the printed reference into `products.nexus.image.reference`. On Compose a local build
   without `--push` and without a reference is enough. The default tag, `ferrum-bastion/nexus:<version>-<commit>`,
   is the same for every stack, and a rebuild has another image ID. When several stacks share one Docker
   host, a build for one makes `deploy` refuse the others (BST-2006), so give each stack its own:
   `ferrum-bastion build nexus --tag <stack>/nexus:<version>`. Keep the old image until you no longer need to
   go back.
3. Lock:

   ```bash
   ferrum-bastion validate
   ferrum-bastion lock
   ```

`lock` checks the move against the lock on disk and refuses, without touching the lock (exit 3):

| Code | Why | What to do |
|---|---|---|
| BST-2004 | `<to>` does not list `<from>` in `upgradeFrom`, or is not newer than `<from>` | Go through an intermediate suite that does, one suite at a time. If there is none, the move is not supported. |
| BST-2005 | `<to>` is older than `<from>` (checked first: an `upgradeFrom` entry never allows it) | A rollback is a restore of the pre-upgrade backup (ADR-0011), not a re-lock. |
| BST-2006 | The Nexus image was built for another commit than the one `<to>` pins | Do step 2. |

BST-2006 compares image digests, so another tag or registry for the old image does not pass. `lock`,
`render`, `plan` and `deploy` also compare the image with what the state directory recorded: earlier
`build nexus` results and the renders deployed for this stack. An image that neither the lock nor
the state directory knows cannot be judged, so take the reference from `build nexus`.

A local Compose build has no registry digest. There `deploy` compares the image behind the local tag
with the image ID that `build nexus` recorded, before it changes a container, and refuses (BST-2006) when
the tag names another image. Run `ferrum-bastion build nexus` again in that case.

If no environment of the stack has ever run `<from>`, nothing needs an upgrade path: delete
`ferrum-stack.lock` and run `lock` again.

## 3. Review the change

Commit the stack file and the lock together, and review them like code:

```bash
ferrum-bastion diff --env staging    # rendered files against the last deployment
ferrum-bastion plan --env staging    # ordered steps
```

The diff shows the new image digests, binary checksums and chart versions. The lock records
everything the environment will run.

## 4. Check the databases with the new versions

With the old versions still running:

- **Edge** (`database` or `cp` mode). Export every namespace with `GET /backup` (header
  `X-Ferrum-Namespace`) and validate the export with the **new** binary and the production settings
  (`ferrum-edge@v1.4.0 docs/upgrade_guide.md`; follow the guide of the release you move to):

  ```bash
  ferrum-edge validate
  ferrum-edge validate -m database --backup <export>    # -m cp for a control plane
  ```

  The new binary is in the image of the new suite, and the settings are the ones `deploy` gives the running
  Edge. Put the exports, one file per namespace, into a directory that only you can read.

  - **Compose.** Render the new suite and use its directory (`deploy` has not changed `.bastion/deployed/` yet):

    ```bash
    ferrum-bastion render --env staging
    cd rendered/<stack>/staging/<target>
    docker compose --project-directory . --env-file bastion.env run --rm --no-deps edge validate
    docker compose --project-directory . --env-file bastion.env run --rm --no-deps \
      -v <export directory>:/exports:ro edge validate -m database --backup /exports/<namespace>.json
    ```

  - **Kubernetes.** A pod made from the running Deployment (same Secrets and settings) with the new image,
    which `ferrum-bastion diff` shows. `k` is defined in [section 5](#5-upgrade-one-environment), and
    `<release>` is `ferrum-edge` or `ferrum-cp`. The pod has no labels, so no Service sends traffic to it.
    `--backup` reads only regular files, so the exports go through a temporary Secret, which holds at most
    1 MiB. Validate larger exports on a host with the new binary and the same settings.

    ```bash
    edge_check() {   # edge_check <arguments of ferrum-edge>
      k get deployment -l app.kubernetes.io/instance=<release> -o json |
        jq --arg image "<new Edge image>" '.items[0].spec.template.spec
          | del(.topologySpreadConstraints, .affinity) | .restartPolicy = "Never"
          | .volumes += [{name: "exports", secret: {secretName: "ferrum-edge-exports"}}]
          | .containers |= [.[0] | .image = $image | .args = $ARGS.positional
              | .volumeMounts += [{name: "exports", mountPath: "/exports", readOnly: true}]
              | del(.startupProbe, .livenessProbe, .readinessProbe, .ports, .lifecycle)]
          | {apiVersion: "v1", kind: "Pod", metadata: {name: "ferrum-edge-check"}, spec: .}' --args -- "$@" |
        k create -f -
      k wait --for=jsonpath='{.status.containerStatuses[0].state.terminated}' --timeout=2m pod/ferrum-edge-check
      k logs ferrum-edge-check
      k get pod ferrum-edge-check \
        -o jsonpath='exit status {.status.containerStatuses[0].state.terminated.exitCode}{"\n"}'
      k delete pod ferrum-edge-check
    }
    k create secret generic ferrum-edge-exports --from-file=<export directory>
    edge_check validate
    edge_check validate -m database --backup /exports/<namespace>.json    # each namespace; -m cp for ferrum-cp
    k delete secret ferrum-edge-exports
    ```

  Success is `Validation passed.` and exit status 0.

- **Nexus.** Follow the "Upgrading to Edge ..." section of ferrum-nexus `docs/operations.md` for
  each Edge version between the two suites. Its checks need the old portal running.

Resolve every finding before you stop anything.

### From the products of suite 2026.12.0 to their 1.4.0 releases

This is a summary of what the 1.4.0 documents of the products say.

- **Read** "Upgrading to 1.2.0" of the Edge guide and follow it with the 1.4.0 artifacts, then its
  notes for 1.1.0, 1.1.1, 1.2.1, 1.3.0 and 1.4.0. For Nexus, read "Upgrading to Edge v1.4.0" and do
  the checks of its sections for v1.1.0 and v1.2.0 too, all with the 1.4.0 binary of Edge.
- **No migrations.** Neither Edge nor Nexus adds one between these releases, so step 4 of section 5
  has nothing to do. The migrate command then only prints `Schema ready`.
- **Control planes and data planes** must both be `1.4.0+configsync.r12`. A data plane of 1.0.1 keeps
  its last configuration but gets no new one from a 1.4.0 control plane.
- **Configurations that Edge 1.4.0 refuses to start with** and 1.0.1 accepted include a PostgreSQL or
  MySQL URL with a TLS parameter the driver does not read, or `verify-ca` without a CA certificate;
  `FERRUM_ACME_AUTO_RENEW_ENABLED` on a published build; and password login to those databases with
  `FERRUM_FIPS_MODE=enforce`. `ferrum-edge validate` with the production settings finds them. Bastion
  writes none of them itself, but the database URL is yours.
- **Gateway configurations it refuses** include a `backend_path` with a query, a fragment or
  whitespace, and a proxy-scoped plugin on a proxy that does not support it. `validate --backup` finds
  them.
- **Nexus** 1.4.0 accepts fewer spellings of `NEXUS_EMAIL_FROM`; it does not start with one it refuses.

## 5. Upgrade one environment

Start with the first non-production environment. Without Nexus and without an Edge database, skip to
step 3. An environment can have several targets on the same databases: stop, and start again, on
**every** target of the environment.

The Kubernetes commands below use this shell function, so that each one reaches the cluster Bastion
deploys to. Define it again for every target:

```bash
k() { kubectl --kubeconfig <kubeconfig> --context <context> -n <namespace> "$@"; }
k get deployments    # must list the target's releases
```

- `<kubeconfig>` is the target's `kubernetes.kubeconfig`; a relative path starts at the directory of the
  stack file. When the target has none, leave `--kubeconfig` out: Bastion then uses `KUBECONFIG` or
  kubectl's default, so run the commands with the same environment as `ferrum-bastion`.
- `<context>` and `<namespace>` are in the rendered README of the target.
- The Deployments are not all named like their releases: the release `ferrum-edge` creates
  `ferrum-edge-ferrum-gateway`, and `ferrum-cp` creates `ferrum-cp-ferrum-gateway`. The commands select by
  release (`app.kubernetes.io/instance`) instead.

"The rendered target directory" of the Compose commands is `.bastion/deployed/<stack>/<environment>/<target>`
beside the stack file: `deploy` keeps there what it deployed last. A `rendered/` directory that you wrote
with `render` can belong to the other suite.

1. **Stop Nexus, and freeze admin writes to Edge.** Traffic through Edge continues.

   | Target | Command |
   |---|---|
   | Kubernetes | `k scale deployment -l app.kubernetes.io/instance=ferrum-nexus --replicas=0` |
   | Compose | in the rendered target directory: `docker compose --project-directory . --env-file bastion.env stop nexus` |
   | VM | `sudo systemctl stop ferrum-nexus.service` |

   Wait until no Nexus process is left. `scale` returns before the pods have ended:

   | Target | Nexus has stopped when |
   |---|---|
   | Kubernetes | `k get pods -l app.kubernetes.io/instance=ferrum-nexus` finds no pod (`Terminating` ones still write) |
   | Compose | `docker compose --project-directory . --env-file bastion.env ps nexus` lists no running container |
   | VM | `systemctl is-active ferrum-nexus.service` prints `inactive` or `failed` |

2. **Take one paired backup** while Nexus is stopped. The two databases refer to each other: a backup
   of one alone does not recover the deployment.
   - **The Nexus database.**
     - SQLite: `sqlite3 nexus.sqlite ".backup '<file>'"` on the data volume (on a VM
       `/var/lib/ferrum-nexus`).
     - PostgreSQL: `pg_dump --format=custom`.
     - MySQL: `mysqldump --single-transaction --routines`.
     - MongoDB: `mongodump`.
     - A managed service: a snapshot.
     - SQLite on Compose: the Nexus image has no `sqlite3`. Copy the whole data directory while Nexus is
       stopped, with its `-wal` and `-shm` files if there are any (last command below).
   - **The Edge database**, with the same kind of tool. Also keep a `GET /backup` export of every
     namespace: unfiltered, with `X-Ferrum-Namespace` set, and without `X-Data-Source: cached` in the
     response.
   - **The PostgreSQL that Bastion deploys** (`ownership: managed` on Compose and Kubernetes) holds both
     databases. On Compose the variables name them. On Kubernetes `BASTION_DATABASES` of
     `ferrum-postgres-0` lists them: the Edge database is `ferrum`, not `edge`.

     ```bash
     umask 077
     # Compose, in the rendered target directory (the second only when Nexus uses PostgreSQL)
     docker compose --project-directory . --env-file bastion.env exec -T postgres \
       sh -c 'exec pg_dump -U "$POSTGRES_USER" --format=custom "$POSTGRES_DB"' > <backup>/edge.dump
     docker compose --project-directory . --env-file bastion.env exec -T postgres \
       sh -c 'exec pg_dump -U "$POSTGRES_USER" --format=custom "$NEXUS_DB_NAME"' > <backup>/nexus.dump
     # Kubernetes, for <database> ferrum and nexus
     k exec ferrum-postgres-0 -- sh -c 'exec pg_dump -U "$POSTGRES_USER" --format=custom "$1"' sh <database> \
       > <backup>/<database>.dump
     k exec -i ferrum-postgres-0 -- pg_restore --list < <backup>/<database>.dump
     # Compose with SQLite
     docker compose --project-directory . --env-file bastion.env cp nexus:/app/data <backup>/nexus-data
     ```

     Check the exit status of every command, and that `pg_restore --list` shows tables: a failed
     `pg_dump` leaves an empty file behind.
   - **The secrets** both used, first of all `NEXUS_SECRET_KEY`, `FERRUM_ADMIN_JWT_SECRET` and
     `FERRUM_BASIC_AUTH_HMAC_SECRET`, and the old stack file and lock (the commit you will revert to).

   Edge exports contain live credentials. Encrypt the backups, and check that you can restore them.

3. **Deploy.**

   ```bash
   ferrum-bastion deploy --env staging
   ```

   `deploy` upgrades in catalog order: Edge control planes before data planes, then Foundry, then
   Nexus. Edge applies its migrations as it starts. If the new Nexus release has migrations, its
   server refuses to start, and `deploy` fails at Nexus after its timeout. That failure is expected;
   the Nexus log names the pending migrations. A failure at any other step is not: stop and see
   [Going back](#going-back). If `deploy` was cut off, see
   [A deployment that was cut off](#a-deployment-that-was-cut-off). If `deploy` succeeds, no Nexus
   migration was pending: go to step 5.

4. **Migrate the Nexus database.** Stop the new Nexus and wait as in step 1, then run its migrate
   command once, from the new image and with the deployment's own settings.

   - **Kubernetes.** A Job made from the Deployment that `deploy` just updated (same image, Secrets
     and volume):

     ```bash
     k get deployment ferrum-nexus -o json |
       jq '{apiVersion: "batch/v1", kind: "Job", metadata: {name: "ferrum-nexus-migrate"},
            spec: {backoffLimit: 0, template: {metadata: {labels: .spec.template.metadata.labels},
              spec: (.spec.template.spec | .restartPolicy = "Never"
                | .containers[0] |= (del(.startupProbe, .livenessProbe, .readinessProbe, .ports)
                    | .args = ["node", "server/dist/db/migrate-cli.js"]))}}}' |
       k create -f -
     k wait --for=condition=complete --timeout=10m job/ferrum-nexus-migrate
     k logs job/ferrum-nexus-migrate
     k delete job ferrum-nexus-migrate
     ```

   - **Compose.** In the rendered target directory:

     ```bash
     docker compose --project-directory . --env-file bastion.env run --rm --no-deps nexus \
       node server/dist/db/migrate-cli.js
     ```

   - **VM.** A one-off copy of the unit that `deploy` just installed, on the Nexus host:

     ```bash
     sed -e 's/^Type=simple/Type=oneshot/' -e '/^Restart/d' \
       -e '/^  .*[^\\]$/s|$| node server/dist/db/migrate-cli.js|' \
       /etc/systemd/system/ferrum-nexus.service | sudo tee /run/systemd/system/ferrum-nexus-migrate.service
     sudo systemctl daemon-reload
     sudo systemctl start ferrum-nexus-migrate.service
     sudo journalctl -u ferrum-nexus-migrate.service
     sudo rm /run/systemd/system/ferrum-nexus-migrate.service && sudo systemctl daemon-reload
     ```

     Before you start it, check that `node server/dist/db/migrate-cli.js` follows the image in the
     printed unit.

   Success is `Schema ready (driver: ...).` and exit status 0. After a failure, fix the cause and run
   the same command again: it continues where it stopped. If it fails again, go back. Do not start
   any other Nexus version on that database.

5. **Deploy again and verify.** The second run starts Nexus on the migrated database:

   ```bash
   ferrum-bastion deploy --env staging
   ferrum-bastion verify --env staging
   ```

   Also check what `verify` cannot: the portal's `GET /api/health` and `GET /api/health/edge`, an
   administrator's sign-in, and a call with a client credential issued before the upgrade. Then lift
   the freeze.

Repeat for each environment. Production needs its confirmation:

```bash
ferrum-bastion deploy --env production --confirm production
```

- **Promotion.** With `promotesFrom: staging` on production, production refuses a lock that every
  staging target has not deployed and verified in its latest run that changed it (BST-5103).
- **Protected environments** also refuse `--update-lock`.
- **VM targets.** `deploy` runs `ansible/playbooks/site.yml`, which converges a target's Edge
  control planes, then its gateways and data planes, one host at a time: a host restarts Edge and
  reports ready before the next one starts, and the first failure stops the run. It does not ask
  whether a backup was taken. The standalone `ansible/playbooks/upgrade.yml` refuses to run without
  `-e bastion_upgrade_backup_confirmed=true` (`ansible/README.md`), but neither playbook stops Nexus
  for a backup or migrates its database: steps 1, 2 and 4 are yours on VMs too.

## A deployment that was cut off

After Ctrl-C, `deploy` ends in order and prints `resume with: ...`. A killed process (SIGKILL, a lost machine) leaves
things behind. In both cases the environment can run a mix of both suites, and Edge can already
have migrated its database. `ferrum-bastion history --env <environment>` shows the run, as `running` if it was killed.

1. Check that the old `ferrum-bastion` process and the `helm`, `kubectl` and `docker` processes it started have
   ended.
2. On Kubernetes after a kill, look for a release that Helm still counts as busy, and remove only the record
   of that revision. This starts and stops nothing:

   ```bash
   k get secrets -l 'owner=helm,status in (pending-install,pending-upgrade,pending-rollback)'
   k delete secret sh.helm.release.v1.<release>.v<revision>
   ```

   Without this every later `deploy` fails with `another operation (install/upgrade/rollback) is in progress`. Do
   not use `helm rollback` here: it would start the old version, perhaps on a migrated database.
3. After a kill the dead run holds the Kubernetes Lease until it expires (BST-5002), which can take an hour. Add
   `--force-unlock` to the next `deploy`; `--resume <run-id>` of that run does not need it.
4. **Forward**: run step 4 of section 5 if Nexus has pending migrations, then deploy again. **Back**: follow
   [Going back](#going-back); the new Edge may have run, so restore the backup.

## Going back

- **If neither the new Edge (with a database) nor the Nexus migrate command has run**, for example
  because `deploy` was refused: revert the stack-and-lock commit and deploy again.
- **Otherwise restore the paired backup.** Everything written after it is lost, revocations and
  rotated credentials included.

**Environments go back in promotion order.** Production with `promotesFrom: staging` accepts a lock only
when the latest run that changed each staging target deployed and verified that lock (BST-5103). Once
staging runs the new suite, the reverted lock is refused in production until staging runs it too. So:

1. Stop production's Nexus and Edge first when its databases must not take more writes (step 1 below).
   Its databases can be restored (step 2 below) while the other environments go back.
2. Take the environments production promotes from, starting with the one that promotes from none. For
   each one do all of the steps below, with **its own** paired backup, up to a successful `verify`.
   Skip one only if, for **every** target, the latest run that changed it deployed and verified the
   reverted lock. An older successful run is not enough: an upgrade that failed or was cut off after it
   can have migrated the databases, and it blocks production. The entries of
   `ferrum-bastion history --env <environment> -o json` give each run's targets, steps, status and lock
   digest. If in doubt, do not skip.
3. Do the steps for production last. Use the same state directory throughout: it holds the evidence.

If staging cannot go back, production cannot either. There is no flag that skips BST-5103.

**The steps for one environment:**

1. **Stop every process that writes to the databases**, on every target of the environment. Traffic
   stops. The writers are Nexus, the Nexus migrate command, and Edge in `database` or `cp` mode. A data
   plane has no database.

   - **Kubernetes.** `<release>` is `ferrum-edge` in `database` mode and `ferrum-cp` for a control plane:

     ```bash
     k delete job ferrum-nexus-migrate --ignore-not-found
     k scale deployment -l 'app.kubernetes.io/instance in (ferrum-nexus, <release>)' --replicas=0
     k get deployments -l 'app.kubernetes.io/instance in (ferrum-nexus, <release>)'
     k get pods -l 'app.kubernetes.io/instance in (ferrum-nexus, <release>)'
     ```

     Both releases must be in the third command's list, with `0/0` ready. Repeat the last command until it
     finds no pod. A pod in `Terminating` still has its database connections. A HorizontalPodAutoscaler
     does not start a Deployment that was scaled to 0.
   - **Compose**, in the rendered target directory. The last command must list neither service as
     running, and no `nexus-run` container of the migrate command:

     ```bash
     docker compose --project-directory . --env-file bastion.env stop nexus edge
     docker compose --project-directory . --env-file bastion.env ps --all
     ```

   - **VM.** On the Nexus host, and on every host that runs Edge in `database` or `cp` mode. Each
     `is-active` must print `inactive` or `failed`:

     ```bash
     sudo systemctl stop ferrum-nexus.service ferrum-nexus-migrate.service   # the Nexus host
     sudo systemctl stop ferrum-edge.service                                 # every Edge host
     systemctl is-active ferrum-nexus.service ferrum-nexus-migrate.service ferrum-edge.service
     ```

   Then check on the database server that no client of either database is connected. Do not restore
   before that.
2. Restore both databases, each into an **empty** database of the same kind, with the tool that took the
   backup (`pg_restore`, `mysql`, `mongorestore`, the managed service's restore, or the SQLite file). If
   the restore creates a new managed instance, point the stack's database secret at it.
   In the PostgreSQL that Bastion deploys, both databases share one server, so the restore replaces them there.
   **These commands delete the current databases**: check the dumps first.

   ```bash
   # Compose, in the rendered target directory: Edge, then Nexus
   docker compose --project-directory . --env-file bastion.env exec -T postgres sh -ec '
     dropdb -U "$POSTGRES_USER" "$POSTGRES_DB"
     createdb -U "$POSTGRES_USER" -O "$POSTGRES_USER" -T template0 "$POSTGRES_DB"
     exec pg_restore -U "$POSTGRES_USER" --exit-on-error --dbname "$POSTGRES_DB"' < <backup>/edge.dump
   docker compose --project-directory . --env-file bastion.env exec -T postgres sh -ec '
     dropdb -U "$POSTGRES_USER" "$NEXUS_DB_NAME"
     createdb -U "$POSTGRES_USER" -O "$NEXUS_DB_NAME" -T template0 "$NEXUS_DB_NAME"
     exec pg_restore -U "$POSTGRES_USER" --exit-on-error --dbname "$NEXUS_DB_NAME"' < <backup>/nexus.dump
   # Kubernetes, for <database> ferrum and nexus
   k exec -i ferrum-postgres-0 -- sh -ec '
     dropdb -U "$POSTGRES_USER" "$1"
     createdb -U "$POSTGRES_USER" -T template0 "$1"
     exec pg_restore -U "$POSTGRES_USER" --exit-on-error --dbname "$1"' sh <database> < <backup>/<database>.dump
   # Compose with SQLite: written by the Nexus user, so that Nexus can write to it. A backup that has
   # -wal and -shm files needs those copied in the same way.
   docker compose --project-directory . --env-file bastion.env run --rm --no-deps -T nexus sh -ec '
     rm -f /app/data/nexus.sqlite /app/data/nexus.sqlite-wal /app/data/nexus.sqlite-shm
     cat > /app/data/nexus.sqlite' < <backup>/nexus-data/nexus.sqlite
   ```

   `dropdb` refuses while a client is connected; go back to step 1 then. To see the clients, in the same `exec`:
   `psql -U "$POSTGRES_USER" -d postgres -c "select datname, usename, client_addr from pg_stat_activity where backend_type = 'client backend'"`
   (the one row for `postgres` is the query itself).
3. Revert the stack-and-lock commit, both files together, and deploy this environment. `lock` refuses the
   downgrade (BST-2005) as long as the lock on disk names the newer suite, so never re-lock here. The
   reverted lock names the old Nexus image. On Compose with a local build it does not: `deploy` uses the
   recorded build of the old version, and refuses when its tag names another image. The secrets must be
   the ones the backup was used with. If a Deployment has an autoscaler, its chart sets no replica count and
   `deploy` leaves it at 0: scale it to its minimum with `k scale`, then deploy again.
4. Run `ferrum-bastion verify --env <environment>`, check the portal as in step 5 of section 5, and
   re-apply revocations made after the backup before reopening the portal.

Restore Edge from its database backup, not from the `GET /backup` export: `POST /restore` needs a
running Edge, and `deploy` would start Nexus against an Edge that is still empty. The export is for
recovering a single namespace, or for an Edge that had no database backup (`ferrum-nexus@v1.4.0
docs/operations.md`, "Restoring", gives that order; on a MongoDB without a replica set it needs
`confirm_non_atomic=true`).

`helm rollback` and starting an old container do not undo a migration.

## What has been exercised

The rules of the move between two suites are covered by unit and CLI tests, and by a two-suite
catalog built with `scripts/suite-release.py` against fake upstream releases. They check:
- the current suite is chosen;
- `newerSuite` is reported;
- an allowed upgrade re-locks and renders the new digests;
- a downgrade, a skipped suite and a Nexus image of another commit are refused.

**The move from 2026.12.0 to 2026.12.1 was run on 2026-12-26**, on throwaway deployments with data, in three
stacks: Compose with Nexus on PostgreSQL, Compose with Nexus on SQLite, and a one-node kind cluster. Each was upgraded
and put back from its backup. On Compose and on kind an upgrade was also killed halfway and
put back. The [record](../qualification/2026-12-26-suite-upgrade.md) has the commands' results and the limits.

**Not exercised:** a move with pending migrations (these two suites have none, so the migrate command had
nothing to do); VMs; managed Kubernetes, managed databases, and the cloud blueprints; control planes with data
planes; several targets or nodes; `promotesFrom` and going back through environments; MySQL and
MongoDB; an autoscaler; production data volumes. For these, sections 4, 5 and "Going back" follow
the products' documentation at their release tags and Bastion's charts, Compose bundle and systemd units.
