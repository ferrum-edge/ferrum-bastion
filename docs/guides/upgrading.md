# Upgrading a stack to a newer suite release

A stack runs exactly one suite release: the `spec.suite` of its `ferrum-stack.yaml`, pinned by
`ferrum-stack.lock` (ADR-0004). Upgrading means moving `spec.suite` to a newer suite, re-locking,
reviewing what changes, and deploying environment by environment. Nothing upgrades on its own: a
newer upstream release or a newer Bastion build never changes what a stack deploys (ADR-0011,
ADR-0012).

The examples below write `<from>` for the suite the stack runs now and `<to>` for the suite it moves
to, both `YYYY.MM.N` ids.

**Four upgrade paths are offered, one suite at a time:**

| Path | Offered by | Database migrations | Rehearsed on |
|---|---|---|---|
| 2026.12.0 to 2026.12.1 | Bastion 1.5.0 | none | Docker Compose, one-node kind |
| 2026.12.1 to 2026.12.2 | Bastion 1.5.0 | **[Edge and Nexus](#to-the-products-150-releases): the backup is the only way back** | Docker Compose, one-node kind, two systemd containers as VM targets |
| 2026.12.2 to 2026.12.3 | Bastion 1.6.0 | **[Nexus](#to-the-products-160-releases): the backup is the only way back** | Docker Compose, one-node kind, two systemd containers as VM targets |
| 2026.12.3 to 2027.01.0 | Bastion 1.7.0 | [none](#to-the-products-170-releases) | Docker Compose, one-node kind, two systemd containers as VM targets |

Bastion 1.4.0 itself offers none: there `lock` refuses the first move (BST-2004), and the later suites are unknown. No
path was rehearsed on real VMs, managed Kubernetes or managed databases ([what has been
exercised](#what-has-been-exercised)).

## Before you start

- **Read what changes.** `catalog/releases/<to>.yaml` lists every product version of the suite, the
  evidence that they declare each other, and notes. Each product's catalog entry
  (`catalog/products/<product>.yaml`) links its upstream release notes. Read the upgrade notes of
  every release between the two versions, not only the last.
- **Know what migrates, and when.** Bastion has no backup, migrate or rollback command (ADR-0011);
  the commands below are the products' and the platform's own.

  | Component | Schema change | After it |
  |---|---|---|
  | Edge in `database` or `cp` mode | Applies pending migrations when the new version starts (`ferrum-edge@v1.7.0 docs/migrations.md`), also when `deploy` starts it: nothing asks for a backup first. | After a migration the old version refuses the database: going back is a restore. |
  | Edge in `file` or `dp` mode | No database. | Deploy the old version. |
  | Nexus | Never migrates an existing database on start: while migrations are pending the server refuses to start. An operator runs the migrate command once, with every Nexus instance stopped (`ferrum-nexus@v1.7.0 docs/operations.md`, "Upgrading Nexus"). | After a migration the old version refuses the database: going back is a restore. |
  | Foundry | Stateless. | Deploy the old version. |

  A release without migrations leaves the database as it is, but a Nexus release supports only its own
  Edge release. Go back to the old pair by restoring the paired backup in that case too, unless the
  products' documents say that it works without, as they do [from 1.7.0 to 1.6.0](#to-the-products-170-releases).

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
- **State written before 1.4.0** has no record of what was deployed. With such a state directory `verify` exits with 4
  and `drift` reports `not-checked` until the next successful `deploy` or `apply` writes that record (for managed
  infrastructure, `provision` or `apply`). Neither result says that something is wrong. To have a verified starting
  point, deploy the suite you run now with the new Bastion build before you change `spec.suite`.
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
and a stack that has not moved keeps the products and images it had. Its lock can still become stale:
the version number is not compared, but the lock also covers what all suites share: the charts that
Bastion maintains, the minimum versions of the tools, and the provider catalog. It covers the catalog
entry of your suite too, its support status included. See
[the lockfile](../support-policy.md#the-lockfile).

```bash
ferrum-bastion catalog suites
```

The current suite (the newest stable, supported one) is marked `current`; new stacks start on it.
`-o json` adds each suite's `upgradeFrom`. For an existing stack, `ferrum-bastion lock` says when a
newer suite exists. In JSON it reports `newerSuite.id`, and `newerSuite.upgradesFromThisSuite` says
whether that suite upgrades in place from the stack's suite.

**Before you change `spec.suite`, bring the lock of the suite you run up to date:**

1. Run `ferrum-bastion lock --check`. If it exits with 0, there is nothing to do.
2. If it exits with 3, run `ferrum-bastion lock`, review the difference and commit it. Then deploy that commit
   environment by environment as usual: production with `promotesFrom` accepts the new lock only after staging
   deployed and verified it (BST-5103).

[Going back](#going-back) returns to this lock. `deploy` refuses a stale one (BST-4001), and a recovery is a bad moment
to find that out.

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
the tag names another image. Run `ferrum-bastion build nexus` again in that case. Without any build of the new version
and without a reference, `deploy` stops with BST-4011 before it changes anything: do step 2.

If no environment of the stack has ever run `<from>`, nothing needs an upgrade path: delete
`ferrum-stack.lock` and run `lock` again. Never do that for a stack that is deployed: nothing would then stop
`deploy` from moving it, and Edge would migrate its database at once.

## 3. Review the change

Commit the stack file and the lock together, and review them like code:

```bash
ferrum-bastion diff --env staging    # rendered files against the last deployment
ferrum-bastion plan --env staging    # ordered steps
```

The diff shows the new image digests, binary checksums and chart versions. The lock records
everything the environment will run.

## 4. Check the databases with the new versions

The commands of this guide use one shell function (bash or zsh) per platform, so that each one reaches what Bastion
deployed, whatever else your shell has set. Define it for each target. Commands for a VM run on the host that the text
names.

```bash
# Compose: DIR is an absolute path beside the stack file; deploy keeps there what it deployed last
DIR=<path>/.bastion/deployed/<stack>/<environment>/<target>
dc() (
  cd "${DIR:?}" || exit
  env -i PATH="$PATH" HOME="$HOME" DOCKER_HOST="${DOCKER_HOST-}" DOCKER_CONTEXT="${DOCKER_CONTEXT-}" \
    DOCKER_CONFIG="${DOCKER_CONFIG-}" docker compose --project-name <project> \
    --project-directory . --env-file bastion.env "$@"
)
docker ps --all --filter label=com.docker.compose.project=<project> --format \
  '{{.Names}} {{.Label "com.ferrumedge.bastion.stack"}} {{.Label "com.ferrumedge.bastion.environment"}} {{.Label "com.ferrumedge.bastion.target"}}'

# Kubernetes
k() { kubectl --kubeconfig <kubeconfig> --context <context> -n <namespace> "$@"; }
k get deployments --show-labels
```

- **Before you go on**, every container or Deployment listed must carry your stack, environment and target
  (on Kubernetes the labels `bastion.ferrumedge.com/stack` and `/environment`). An empty list means the wrong
  daemon, project or cluster.
- `<project>` is in the rendered README of the target: `<stack>_<environment>` unless `compose.projectName` is
  set. Like Bastion, `dc` drops the other variables of your shell: an exported `COMPOSE_PROJECT_NAME` or image
  variable would win over `bastion.env`. Add other `DOCKER_` variables if your daemon needs them. Give `dc`
  absolute paths.
- `<kubeconfig>` is the target's `kubernetes.kubeconfig`; a relative path starts at the directory of the
  stack file. When the target has none, leave `--kubeconfig` out: Bastion then uses `KUBECONFIG` or
  kubectl's default, so run the commands with the same environment as `ferrum-bastion`.
- `<context>` and `<namespace>` are in the rendered README of the target.
- The Deployments are not all named like their releases: the release `ferrum-edge` creates
  `ferrum-edge-ferrum-gateway`, and `ferrum-cp` creates `ferrum-cp-ferrum-gateway`. The commands select by
  release (`app.kubernetes.io/instance`) instead.

With the old versions still running:

- **Edge** (`database` or `cp` mode). Export every namespace with `GET /backup` (header
  `X-Ferrum-Namespace`) and validate the export with the **new** binary and the production settings
  (`ferrum-edge@v1.7.0 docs/upgrade_guide.md`; follow the guide of the release you move to):

  ```bash
  ferrum-edge validate
  ferrum-edge validate -m database --backup <export>    # -m cp for a control plane
  ```

  The new binary is in the image of the new suite, and the settings are the ones `deploy` gives the running
  Edge. Put the exports, one file per namespace, into a directory that only you can read.

  - **Compose.** Render the new suite and run its Edge from there. Edge's own user cannot read your private
    files, so the second command runs as you (rootless Docker: `--user 0`):

    ```bash
    ferrum-bastion render --env staging
    NEW=<path>/rendered/<stack>/staging/<target>
    DIR=$NEW dc run --rm --no-deps edge validate
    DIR=$NEW dc run --rm --no-deps --user "$(id -u):$(id -g)" -v <export directory>:/exports:ro \
      edge validate -m database --backup /exports/<namespace>.json
    ```

  - **Kubernetes.** A pod with the settings and Secrets of the running Edge and the new image, which
    `ferrum-bastion diff` shows. `<release>` is `ferrum-edge` or `ferrum-cp`. The pod has no labels, so no
    Service sends traffic to it. The export goes through a temporary Secret of at most 1 MiB; validate a
    larger one on a host with the new binary and the same settings.

    ```bash
    edge_check() (   # edge_check <export file> <arguments of ferrum-edge>
      name=ferrum-edge-check-$(date +%s)-$RANDOM; export=$1; shift
      k create secret generic "$name" --from-file=export.json="$export" || exit
      trap 'k delete secret "$name"' EXIT
      k get deployment -l app.kubernetes.io/instance=<release> -o json |
        jq --arg name "$name" --arg image "<new Edge image>" '.items[0].spec.template.spec
          | del(.topologySpreadConstraints, .affinity) | .restartPolicy = "Never"
          | .volumes += [{name: "export", secret: {secretName: $name}}]
          | .containers |= [.[0] | .image = $image | .args = $ARGS.positional
              | .volumeMounts += [{name: "export", mountPath: "/exports", readOnly: true}]
              | del(.startupProbe, .livenessProbe, .readinessProbe, .ports, .lifecycle)]
          | {apiVersion: "v1", kind: "Pod", metadata: {name: $name}, spec: .}' --args -- "$@" |
        k create -f - || exit
      trap 'k delete pod,secret "$name"' EXIT
      ended='{.status.containerStatuses[0].state.terminated'
      k wait --for=jsonpath="$ended}" --timeout=2m pod/"$name" || exit
      k logs "$name"
      code=$(k get pod "$name" -o jsonpath="$ended.exitCode}") && exit "$code"
    )
    edge_check <export file> validate; echo "exit status $?"
    edge_check <export file> validate -m database --backup /exports/export.json; echo "exit status $?"
    ```

    Repeat the last command for each namespace, with `-m cp` for `ferrum-cp`.

  - **VM**, with the default install method `binary`, on a host that runs Edge in `database` or `cp` mode. The new lock
    has the URL, the asset name and the checksum under `products.edge`: `binaryReleaseUrl` and `binaries`. Put the
    exports into a directory of that host that only you can read, and run there:

    ```bash
    curl -fsSLo ferrum-edge "<binaryReleaseUrl><asset>"
    echo "<sha256>  ferrum-edge" | sha256sum -c - && chmod 755 ferrum-edge
    edge_check() (   # with the settings of the running Edge
      sudo systemd-run --quiet --pipe --wait -p EnvironmentFile=/etc/ferrum/ferrum-edge.env \
        -p EnvironmentFile=-/etc/ferrum/ferrum-edge.secrets.env "$PWD/ferrum-edge" "$@"
    )
    edge_check validate; echo "exit status $?"
    edge_check validate -m cp --backup "$PWD/<namespace>.json"; echo "exit status $?"    # -m database without data planes
    ```

    Delete the exports from the host afterwards.

  Success is `Validation passed.` and exit status 0.

- **Nexus.** Follow the "Upgrading to Edge ..." section of ferrum-nexus `docs/operations.md` for
  each Edge version between the two suites. Its checks need the old portal running.

Resolve every finding before you stop anything.

### To the products' 1.7.0 releases

Suite 2027.01.0 has Edge and Nexus 1.7.0. This is a summary of what their documents say about the move from 1.6.0.

- **Edge 1.7.0 fixes a vulnerability.** In 1.6.0 and older, one AI request can use up the memory of the gateway, on a
  route with `ai_semantic_cache`, or with `ai_semantic_firewall` and request inspection
  ([GHSA-7qw3-mh9h-85g8](https://github.com/ferrum-edge/ferrum-edge/security/advisories/GHSA-7qw3-mh9h-85g8)). If you
  have such a route, upgrade soon, and lower its request body limit until then.
- **Neither product has a database migration from 1.6.0.** The first `deploy` of section 5 goes through, and step 4
  has nothing to do: the migrate command would only print `Schema ready`. Stop Nexus and take the paired backup all
  the same (steps 1 and 2).
- **Read** "Upgrading to 1.7.0" in `ferrum-edge@v1.7.0 docs/upgrade_guide.md`, and "Upgrading to Edge v1.7.0" in
  `ferrum-nexus@v1.7.0 docs/operations.md`.
- **Only the AI plugins of Edge change, and `ferrum-edge validate` cannot see it.** Go through the table "At a glance:
  1.7.0" of its guide if you use `ai_response_guard`, `ai_semantic_firewall`, `ai_prompt_shield`, `ai_request_guard`,
  `ai_semantic_cache` or `ai_tool_governor`. Rules now also match cited sources and the input and results of tools, so
  they can refuse or redact what 1.6.0 let through. Try yours in a test environment. `ai_semantic_firewall` sends this
  text to its embedding provider, also in `mode: dry_run`. `ai_tool_governor` refuses calls of a custom tool of the
  OpenAI Responses API that has no key, unless `default_action` allows them. Bastion configures no AI plugin.
- **Control planes and data planes** must both be `1.7.0+configsync.r12`. A 1.6.0 data plane keeps its last
  configuration, and refuses new traffic once it has had no control plane for `FERRUM_DP_CONFIG_MAX_STALE_SECONDS` (one
  hour by default). Upgrade data planes on targets of their own, which only VM control planes have, before that
  (section 5, step 3).
- **Nexus marks an email as `failed`** when five attempts to send it ended without a recorded outcome, and does not send
  it again by itself. Emails that 1.6.0 left in the queue after five attempts are marked too, each when its next attempt
  is due and SMTP is configured. The Nexus guide has the query that finds them.
- **No new settings, and the `FERRUM_*` defaults stay.**
- **Going back to 1.6.0 works without a restore**, and keeps what was written since the upgrade: follow [Going
  back](#going-back), but leave out step 2. The databases then stay as they are, so in step 3 keep the **current**
  secrets, not those of the backup. Always put both products back. Remove the path
  `$.candidates[*].groundingMetadata` first if you added it to an `ai_semantic_firewall`: Edge 1.6.0 refuses it. The
  products do not support downgrades, so keep the backup, and restore it if 1.6.0 does not work as before.

### To the products' 1.6.0 releases

Suite 2026.12.3 has Edge and Nexus 1.6.0. This is a summary of what their documents say about the move from 1.5.0.

- **Nexus has a database migration, and the backup is the only way back.** `018_consumers_namespace_created` only adds
  an index, but Nexus 1.6.0 does not start on an existing database until its migrate command has run, and Nexus 1.5.0
  refuses a migrated database. Bastion takes no backup, runs no migration and restores nothing: section 5, steps 1, 2
  and 4, and [Going back](#going-back) are yours. The first `deploy` fails at Nexus as described there.
- **Check the ledger after the migrate command.** It must list `018_consumers_namespace_created` as `applied`. The new
  index needs free disk space in the Nexus database: check it first.
- **Edge has no database migration from 1.5.0**, so a stack without Nexus has none. Edge 1.5.0 also starts on a database
  that 1.6.0 used. With Nexus, restore both databases all the same: that Edge database has every later change, and the
  Nexus backup does not. Neither Nexus release supports the Edge of the other.
- **Read** "Upgrading to 1.6.0" in `ferrum-edge@v1.6.0 docs/upgrade_guide.md`, and "Upgrading to Edge v1.6.0" and
  "Migrations in v1.6.0" in `ferrum-nexus@v1.6.0 docs/operations.md`.
- **Edge 1.6.0 refuses configurations that 1.5.0 accepted.** Go through the table "At a glance: 1.6.0" of its guide
  while 1.5.0 still runs. `validate` and `validate --backup` find the plugin settings, among them `allow_plaintext: true`
  with `FERRUM_FIPS_MODE=enforce`. They do not find the Kubernetes resources: HTTPRoutes with a header or query
  match of the type `RegularExpression`, and Istio and mesh resources. The guide says how to look for each. Some changes
  show only in requests. Nothing that Bastion renders, and none of its examples, uses a refused setting.
- **Control planes and data planes** must both be `1.6.0+configsync.r12`. A 1.5.0 data plane keeps its last
  configuration, and refuses new traffic once it has had no control plane for `FERRUM_DP_CONFIG_MAX_STALE_SECONDS` (one
  hour by default). Upgrade data planes on targets of their own, which only VM control planes have, before that
  (section 5, step 3).
- **No new settings, and the `FERRUM_*` defaults stay.** The plugin `ai_semantic_firewall` now inspects windows of 65536
  bytes by default (`streaming.max_window_bytes`, before 4096), and `FERRUM_TLS_PREFER_SERVER_CIPHER_ORDER` also applies
  to HTTP/3.
- **Edge in `file` mode, going back:** check the resources file with the 1.5.0 `ferrum-edge validate` first. 1.5.0
  refuses a proxy that has `listen_path` and `listen_port` but no `backend_scheme`.

### To the products' 1.5.0 releases

Suite 2026.12.2 has Edge and Nexus 1.5.0. This is a summary of what their documents say about the move from 1.4.0.

- **Both have database migrations, the first of the 1.x line, and the backup is the only way back.** The migrations
  only add indexes, but Edge 1.4.0 and Nexus 1.4.0 refuse to start on a migrated database. Take the backup of section
  5, step 2, before the first `deploy`, also when the stack has no Nexus.
- **Read** "Upgrading to 1.5.0" in `ferrum-edge@v1.5.0 docs/upgrade_guide.md`, and "Upgrading to Edge v1.5.0" and
  "Migrations in v1.5.0" in `ferrum-nexus@v1.5.0 docs/operations.md`.
- **Edge migrates when the first new gateway starts** in `database` or `cp` mode (`V002`, on MongoDB index plan 2). On
  PostgreSQL with very many namespaces or a slow disk this can take longer than
  `FERRUM_DB_POOL_STATEMENT_TIMEOUT_SECONDS` (30), and the gateway then does not start. The Edge guide says how to run
  `migrate up` before the new gateways in that case.
- **An Edge 1.4.0 that still runs on the migrated database cannot start again.** Do not restart or reschedule old
  gateways during the upgrade, and turn off anything that rolls a failed release back by itself, such as Flux upgrade
  remediation.
- **Nexus migrates only with its command** (section 5, step 4), so the first `deploy` fails at Nexus. The new indexes
  need free disk space: check it first. The ledger must then list `016_access_requests_latest` and
  `017_api_specs_rolled_back_from_index` as `applied`, on every kind of database. `000_base_v0_6` has no state.
- **Control planes and data planes** must both be `1.5.0+configsync.r12`. A 1.4.0 data plane keeps its last
  configuration, and refuses new traffic once it has had no control plane for `FERRUM_DP_CONFIG_MAX_STALE_SECONDS` (one
  hour by default). Upgrade data planes on targets of their own, which only VM control planes have, before that
  (section 5, step 3).
- **No new settings and no changed defaults.** Edge 1.5.0 refuses no configuration or backup that 1.4.0 accepted.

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

`dc` and `k` are the functions of [section 4](#4-check-the-databases-with-the-new-versions).

1. **Stop Nexus, and freeze admin writes to Edge.** Traffic through Edge continues.

   | Target | Command |
   |---|---|
   | Kubernetes | `k scale deployment -l app.kubernetes.io/instance=ferrum-nexus --replicas=0` |
   | Compose | `dc stop nexus` |
   | VM | `sudo systemctl stop ferrum-nexus.service` |

   Wait until no Nexus process is left. `scale` returns before the pods have ended:

   | Target | Nexus has stopped when |
   |---|---|
   | Kubernetes | `k get pods -l app.kubernetes.io/instance=ferrum-nexus` finds no pod (`Terminating` ones still write) |
   | Compose | `dc ps nexus` lists no running container |
   | VM | `systemctl is-active ferrum-nexus.service` prints `inactive` or `failed` |

2. **Take one paired backup** while Nexus is stopped. The two databases refer to each other: a backup
   of one alone does not recover the deployment.

   **First find out which database each product uses.** Edge and Nexus can use different servers, and the PostgreSQL
   that Bastion deploys can hold an empty database for a product that uses another one. A dump of that is no backup.

   ```bash
   # Compose: the server and database, without the credentials. <secrets> is BASTION_SECRETS_DIR in bastion.env
   sed -n -E 's#^((FERRUM|NEXUS)_DB_URL)=(.*@)?([^?]*).*#\1 \4#p' <secrets>/edge.env <secrets>/nexus.env
   # Kubernetes
   k get deployments -l 'app.kubernetes.io/instance in (ferrum-edge,ferrum-cp,ferrum-nexus)' -o jsonpath='{range .items[*]}{.metadata.name}{" "}{.spec.template.metadata.annotations.bastion\.ferrumedge\.com/db-ownership}{"\n"}{end}'
   ```

   | Compose prints | Kubernetes prints | The product uses | Back up with |
   |---|---|---|---|
   | `postgres:5432/...` | `managed` | the PostgreSQL that Bastion deploys | the commands below |
   | another server | `referenced` | your own server | its snapshot, or `pg_dump --format=custom`, `mysqldump --single-transaction --routines`, `mongodump` |
   | nothing for Nexus | nothing for Nexus | SQLite on its data volume | Compose: below. Kubernetes: a snapshot of the volume |

   On a VM, `spec.products.<product>.database` names the entry of `spec.databases`. SQLite is in
   `/var/lib/ferrum-nexus` on the Nexus host, unless you set `ferrum_nexus_data_dir`.

   Run only the lines for what the products use. `<backup>` is the absolute path of a new directory: later steps run in
   other directories and shells.

   ```bash
   mkdir -m 700 <backup>    # only you can read what is in it
   # Compose: Edge, Nexus
   dc exec -T postgres sh -c 'exec pg_dump -U "$POSTGRES_USER" --format=custom "$POSTGRES_DB"' > <backup>/edge.dump
   dc exec -T postgres sh -c 'exec pg_dump -U "$POSTGRES_USER" --format=custom "$NEXUS_DB_NAME"' > <backup>/nexus.dump
   dc exec -T postgres pg_restore --list < <backup>/<product>.dump
   # Compose, Nexus on SQLite: the image has no sqlite3, so copy the directory of the stopped Nexus
   dc cp nexus:/app/data <backup>/nexus-data
   # Kubernetes: Edge, Nexus
   k exec ferrum-postgres-0 -- sh -c 'exec pg_dump -U "$POSTGRES_USER" --format=custom ferrum' > <backup>/edge.dump
   k exec ferrum-postgres-0 -- sh -c 'exec pg_dump -U "$POSTGRES_USER" --format=custom nexus' > <backup>/nexus.dump
   k exec -i ferrum-postgres-0 -- pg_restore --list < <backup>/<product>.dump
   # VM, Nexus on SQLite: on the Nexus host, with sqlite3 installed there. Then copy the file off the host
   data=/var/lib/ferrum-nexus    # your ferrum_nexus_data_dir, if you set one
   sudo mkdir -p -m 700 <backup>
   sudo sqlite3 "${data:?}/nexus.sqlite" ".backup <backup>/nexus.sqlite"
   sudo sqlite3 -readonly <backup>/nexus.sqlite 'PRAGMA integrity_check'
   ```

   Check every exit status, that `pg_restore --list` shows tables with data (a failed `pg_dump` leaves an empty file
   behind), and that the integrity check prints `ok`.

   Also keep:
   - **An export of every Edge namespace** (`GET /backup`): unfiltered, with `X-Ferrum-Namespace` set, and
     without `X-Data-Source: cached` in the response.
   - **The secrets** both used, first of all `NEXUS_SECRET_KEY`, `FERRUM_ADMIN_JWT_SECRET` and
     `FERRUM_BASIC_AUTH_HMAC_SECRET`, and the old stack file and lock (the commit you will revert to).

   Edge exports contain live credentials. Encrypt the backups, and check that you can restore them.

3. **Deploy.**

   ```bash
   ferrum-bastion deploy --env staging
   ```

   `deploy` upgrades in catalog order: Edge control planes before data planes, then Foundry, then
   Nexus. Edge applies its migrations as it starts. If the new Nexus release has migrations, its
   server refuses to start, and `deploy` fails at Nexus with BST-6004. That failure is expected:

   | Target | `deploy` fails | What it reports |
   |---|---|---|
   | Compose | within seconds | the Nexus container is `unhealthy` |
   | Kubernetes | after `--timeout` (600 seconds by default) | the release `ferrum-nexus` is not ready |
   | VM | after 90 attempts to reach Nexus, a few minutes | the task `Wait until Nexus reports healthy` failed |

   Only the Nexus log says why. It must name the pending migrations:

   ```bash
   dc logs --tail 5 nexus                                        # Compose
   k logs -l app.kubernetes.io/instance=ferrum-nexus --tail=5    # Kubernetes
   sudo journalctl -u ferrum-nexus.service --no-pager -n 20      # VM, on the Nexus host
   ```

   A failure at any other step, or for another reason, is not expected: stop and see
   [Going back](#going-back). If `deploy` was cut off, see
   [A deployment that was cut off](#a-deployment-that-was-cut-off). If `deploy` succeeds, no Nexus
   migration was pending: go to step 5.

   After the failure at Nexus, `deploy` does not reach the targets that come later. This matters for data planes on
   targets of their own, which only VM control planes have. They still run the old version and keep serving their last
   configuration, but the new control plane refuses them (`build mismatch` in the data plane's log). Do step 4 at once, or
   upgrade them first with `ferrum-bastion deploy --env staging --target <target>`.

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

   - **Compose:** `dc run --rm --no-deps nexus node server/dist/db/migrate-cli.js`

   - **VM.** A one-off copy of the unit that `deploy` just installed, on the Nexus host. It has no `ExecStop`, which
     would look for a container that is gone by then and mark a successful migration as failed:

     ```bash
     sed -e 's/^Type=simple/Type=oneshot/' -e '/^Restart/d' -e '/^ExecStop/d' \
       -e '/^  .*[^\\]$/s|$| node server/dist/db/migrate-cli.js|' \
       /etc/systemd/system/ferrum-nexus.service | sudo tee /run/systemd/system/ferrum-nexus-migrate.service
     sudo systemctl daemon-reload
     sudo systemctl start ferrum-nexus-migrate.service; echo "exit status $?"
     sudo journalctl -u ferrum-nexus-migrate.service --no-pager
     sudo rm /run/systemd/system/ferrum-nexus-migrate.service && sudo systemctl daemon-reload
     ```

     Before you start it, check that `node server/dist/db/migrate-cli.js` follows the image in the
     printed unit.

   Success is `Schema ready (driver: ...).` and exit status 0. After a failure, fix the cause and run
   the same command again: it continues where it stopped. If it fails again, go back. Do not start
   any other Nexus version on that database.

   An older image prints `Schema ready` too, and applies nothing. So check that the ledger lists every migration of
   the new release with the state `applied`. The base entry of a database that Nexus created itself, such as
   `000_base_v0_6`, has no state.

   ```bash
   # Compose, the PostgreSQL that Bastion deploys
   dc exec -T postgres sh -c 'exec psql -U "$POSTGRES_USER" -d "$NEXUS_DB_NAME" -c "SELECT id, state FROM schema_migrations ORDER BY id"'
   # Kubernetes, the PostgreSQL that Bastion deploys
   k exec ferrum-postgres-0 -- sh -c 'exec psql -U "$POSTGRES_USER" -d nexus -c "SELECT id, state FROM schema_migrations ORDER BY id"'
   # Compose, Nexus on SQLite (Node.js warns that its SQLite module is experimental)
   dc run --rm --no-deps -T nexus node -e 'const { DatabaseSync } = require("node:sqlite");
     const db = new DatabaseSync("/app/data/nexus.sqlite", { readOnly: true });
     console.table(db.prepare("SELECT id, state FROM schema_migrations ORDER BY id").all())'
   # VM, Nexus on SQLite, on the Nexus host
   data=/var/lib/ferrum-nexus    # your ferrum_nexus_data_dir, if you set one
   sudo sqlite3 -readonly "${data:?}/nexus.sqlite" 'SELECT id, state FROM schema_migrations ORDER BY id'
   ```

   For another database, `ferrum-nexus@v1.7.0 docs/operations.md`, "Schema and upgrades", has the query.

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

1. Check that the old `ferrum-bastion` process and the `helm`, `kubectl`, `docker` and `ansible-playbook` processes
   it started have ended. A killed `ferrum-bastion` can leave a `helm` that goes on: end it.
2. On Kubernetes after a kill, look at the release that the run was working on, and remove only the record of the
   revision that Helm still counts as busy. This starts and stops nothing:

   ```bash
   k get secrets -l 'owner=helm,name=<release>,bastion.ferrumedge.com/stack=<stack>,bastion.ferrumedge.com/environment=<environment>,status in (pending-install,pending-upgrade,pending-rollback)'
   k delete secret sh.helm.release.v1.<release>.v<revision>
   ```

   Without this every later `deploy` fails with `another operation (install/upgrade/rollback) is in progress`. Do
   not use `helm rollback` here: it would start the old version, perhaps on a migrated database.
3. After a kill the dead run holds the Kubernetes Lease until it expires (BST-5002), which can take an hour. See who
   holds it now:

   ```bash
   k get lease bastion.<stack>.<environment> -o jsonpath='{.spec.holderIdentity} {.spec.renewTime}{"\n"}'
   ```

   Only if that is the run that was killed, add `--force-unlock` to the next `deploy` (`--resume <run-id>` of
   that run does not need it). If it is another run, someone else is deploying: wait for it, and start again at step 1.
4. Go forward or back.

   **Forward**, in this order:

   - If the Nexus migrate command of section 5, step 4 was already started, do not deploy while it runs: on a VM that
     would remove its container. Wait until the Job `ferrum-nexus-migrate`, the unit `ferrum-nexus-migrate.service` or
     the container of `dc run` has ended. On Kubernetes, read `k logs job/ferrum-nexus-migrate`, then run
     `k delete job ferrum-nexus-migrate`: while the ended Job exists, no new one can be created. Then go on at step 4
     of section 5. If the migration succeeded, only its ledger check is left.
   - On VMs, the run can end after it installed a new version on a host and before it restarted the service. The next
     `deploy` notices that and restarts the service. Bastion 1.7.0 and older do not notice it. There, look at the
     installed version on each Edge host: `/usr/local/bin/ferrum-edge version`, or the image in
     `systemctl cat ferrum-edge.service` if Edge runs as a container. Only where that is the new version, run
     `sudo systemctl daemon-reload && sudo systemctl restart ferrum-edge.service`, control planes first and one host at
     a time. Do not restart a host that still has the old version: the old Edge keeps serving, but it does not start
     on a database that the new one has migrated. `deploy` installs the new version there.
   - Go on at step 3 of section 5, also if Nexus was not reached: deploy again. Do not migrate before that. On
     Kubernetes and VMs the migrate command uses the Nexus version that is installed there, and the old one applies no
     migration. If `deploy` then fails at Nexus and the log names pending migrations, do steps 4 and 5 of section 5.

   **Back**: follow [Going back](#going-back); the new Edge may have run, so restore the backup.

## Going back

- **If neither the new Edge (with a database) nor the Nexus migrate command has run**, for example
  because `deploy` was refused: revert the stack-and-lock commit and deploy again.
- **Otherwise restore the paired backup.** Everything written after it is lost, revocations and
  rotated credentials included. The one exception is [from 1.7.0 to 1.6.0](#to-the-products-170-releases), where
  the restore can be left out.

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
   - **Compose.** The last command must list neither service as running, and no `nexus-run` container of
     the migrate command:

     ```bash
     dc stop nexus edge
     dc ps --all
     ```

   - **VM.** On the Nexus host, and on every host that runs Edge in `database` or `cp` mode. Each
     `is-active` must print `inactive` or `failed`:

     ```bash
     sudo systemctl stop ferrum-nexus.service ferrum-nexus-migrate.service   # the Nexus host
     sudo systemctl stop ferrum-edge.service                                 # every Edge host
     systemctl is-active ferrum-nexus.service ferrum-nexus-migrate.service ferrum-edge.service
     ```

     The first command complains that `ferrum-nexus-migrate.service` is not loaded when no migration was started. That
     is fine.

   Then check on the database server that no client of either database is connected. Do not restore
   before that.
2. Restore both databases, each into an **empty** database of the same kind, with the tool that took the backup
   (`pg_restore`, `mysql`, `mongorestore`, the managed service's restore, or the SQLite file). If the restore creates a
   new managed instance, point the stack's database secret at it. For a product that uses the PostgreSQL that Bastion
   deploys, or SQLite on Compose or a VM, these commands **delete the current database** and restore the backup. Before
   the first one, check again that `dc` or `k` reaches this stack and environment ([section
   4](#4-check-the-databases-with-the-new-versions)), and run only the lines for the databases you backed up:

   ```bash
   pg_replace='dropdb -U "$POSTGRES_USER" "$1"
     createdb -U "$POSTGRES_USER" -O "$2" -T template0 "$1"
     exec pg_restore -U "$POSTGRES_USER" --exit-on-error --dbname "$1"'
   # Compose: Edge, Nexus
   dc exec -T postgres sh -ec "$pg_replace" sh ferrum ferrum < <backup>/edge.dump
   dc exec -T postgres sh -ec "$pg_replace" sh nexus nexus < <backup>/nexus.dump
   # Kubernetes: Edge, Nexus
   k exec -i ferrum-postgres-0 -- sh -ec "$pg_replace" sh ferrum postgres < <backup>/edge.dump
   k exec -i ferrum-postgres-0 -- sh -ec "$pg_replace" sh nexus postgres < <backup>/nexus.dump
   # Compose, Nexus on SQLite. Copy -wal and -shm files of the backup in the same way.
   dc run --rm --no-deps -T nexus sh -ec 'rm -f /app/data/nexus.sqlite /app/data/nexus.sqlite-wal /app/data/nexus.sqlite-shm
     cat > /app/data/nexus.sqlite' < <backup>/nexus-data/nexus.sqlite
   # VM, Nexus on SQLite, on the Nexus host
   data=/var/lib/ferrum-nexus    # your ferrum_nexus_data_dir, if you set one
   sudo sh -ec 'test -s "$2"
     rm -f "$1/nexus.sqlite" "$1/nexus.sqlite-wal" "$1/nexus.sqlite-shm"
     install -m 0600 -o "$(stat -c %u "$1")" -g "$(stat -c %g "$1")" "$2" "$1/nexus.sqlite"' sh "${data:?}" <backup>/nexus.sqlite
   ```

   `dropdb` refuses while a client is connected; go back to step 1 then. This lists the clients (on Kubernetes
   with `k exec ferrum-postgres-0 --` for `dc exec -T postgres`):

   ```bash
   dc exec -T postgres sh -c 'exec psql -U "$POSTGRES_USER" -d postgres -c "$1"' sh \
     "select datname, usename, client_addr from pg_stat_activity where backend_type = 'client backend' and pid <> pg_backend_pid()"
   ```
3. Revert the stack-and-lock commit, both files together, and deploy this environment. The reverted lock is the one
   you deployed before the upgrade ([section 1](#1-get-a-bastion-build-that-knows-the-new-suite)). If `deploy` calls it
   stale (BST-4001), another Bastion version wrote it: run `ferrum-bastion lock`, which now keeps the old suite, and
   commit the result. Do that once and use the same lock for every environment. Do not run `lock` before the revert: it
   refuses the downgrade (BST-2005) as long as the lock on disk names the newer suite.

   The reverted lock names the old Nexus image. On Compose with a local build it does not: `deploy` uses the
   recorded build of the old version, and refuses when its tag names another image. The secrets must be
   the ones the backup was used with. If a Deployment has an autoscaler, its chart sets no replica count and
   `deploy` leaves it at 0: scale it to its minimum with `k scale`, then deploy again.
4. Run `ferrum-bastion verify --env <environment>`, check the portal as in step 5 of section 5, and
   re-apply revocations made after the backup before reopening the portal.

Restore Edge from its database backup, not from the `GET /backup` export: `POST /restore` needs a
running Edge, and `deploy` would start Nexus against an Edge that is still empty. The export is for
recovering a single namespace, or for an Edge that had no database backup (`ferrum-nexus@v1.7.0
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

**The move from 2026.12.1 to 2026.12.2 was rehearsed on 2026-12-29**, on stacks that Bastion 1.4.0 had deployed. The
full rehearsal used the published products and a provisional Anvil entry, which no step used: Compose with Nexus on
PostgreSQL and on SQLite, Compose with staging and production (`promotesFrom`), a one-node kind cluster, and two
systemd containers with a control plane and a data plane as separate targets. Both databases migrated: the first
`deploy` failed at Nexus as described, the migrate command and the second `deploy` worked, and Edge and Nexus 1.4.0
refused the migrated databases. All stacks were put back from their backups, also after upgrades that were cut off.
With the final suite one upgrade and one recovery were repeated on Compose and on kind. The
[record](../qualification/2026-12-29-suite-upgrade.md) has the results and the limits.

**The move from 2026.12.2 to 2026.12.3 was rehearsed on 2026-12-30**, on stacks that the published Bastion 1.5.0 had
deployed: Compose with Nexus on PostgreSQL and on SQLite, Compose with staging and production, a one-node kind cluster,
and two systemd containers with a control plane and a data plane as separate targets. Only Nexus migrated: the first
`deploy` failed at Nexus as described, the migrate command and the second `deploy` worked, and Nexus 1.5.0 refused the
migrated database. All stacks were put back from their backups, also after upgrades that were cut off. The
[record](../qualification/2026-12-30-suite-upgrade.md) has the results and the limits.

**The move from 2026.12.3 to 2027.01.0 was rehearsed on 2026-12-31 and 2027-01-01**, on stacks that the published Bastion
1.6.0 had deployed: Compose with Nexus on PostgreSQL and on SQLite, a one-node kind cluster, and two systemd containers
with a control plane and a data plane as separate targets. No database migrated, so the first `deploy` went through. The
stacks were put back without a restore, which kept the later changes, and from their backups, also after upgrades that
were cut off. Compose with staging and production, and most of the cut-off upgrades, ran on the first day only, when the
suite's entries for GitForgeOps, Migration and Anvil were still provisional; no deployed stack uses these three. The
[record](../qualification/2027-01-01-suite-upgrade.md) has the results and the limits.

**Not exercised:** real virtual machines (the two hosts were containers with systemd); managed Kubernetes, managed
databases, and the cloud blueprints; control planes with data planes on Kubernetes or Compose; several hosts per
target or several nodes; MySQL and MongoDB; an autoscaler; production data volumes; traffic during the upgrade. For
these, sections 4, 5 and "Going back" follow the products' documentation at their release tags and Bastion's charts,
Compose bundle and systemd units.
