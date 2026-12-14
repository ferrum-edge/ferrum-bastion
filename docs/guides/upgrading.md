# Upgrading a stack to a newer suite release

A stack runs exactly one suite release: the `spec.suite` of its `ferrum-stack.yaml`, pinned by
`ferrum-stack.lock` (ADR-0004). Upgrading means moving `spec.suite` to a newer suite, re-locking,
reviewing what changes, and deploying environment by environment. Nothing upgrades on its own: a
newer upstream release or a newer Bastion build never changes what a stack deploys (ADR-0011,
ADR-0012).

The examples below write `<from>` for the suite the stack runs now and `<to>` for the suite it moves
to, both `YYYY.MM.N` ids.

## Before you start

- **Read what changes.** `catalog/releases/<to>.yaml` lists every product version of the suite, the
  evidence that they declare each other, and notes. Each product's catalog entry
  (`catalog/products/<product>.yaml`) links its upstream release notes.
- **Back up stateful components.** Edge in database or cp mode, Foundry, and Nexus run
  forward-only schema migrations when the new version starts. After that, going back means
  restoring the backup taken before the upgrade (ADR-0011). Bastion does not take backups.
  - Managed databases: snapshots.
  - Self-run PostgreSQL: `pg_dump`.
  - Edge configuration: its admin API `GET /backup`.
- **Upgrade one suite at a time.** A suite lists the suites it upgrades from in place (`upgradeFrom`).
  `lock` refuses anything else.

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

## 2. Move the stack file and re-lock

Change `spec.suite` from `<from>` to `<to>` in `ferrum-stack.yaml`, then:

```bash
ferrum-bastion validate
ferrum-bastion lock
```

`lock` checks the move against the lock on disk and refuses, without touching the lock (exit 3):

| Code | Why | What to do |
|---|---|---|
| BST-2004 | `<to>` does not list `<from>` in `upgradeFrom`, or is not newer than `<from>` | Go through an intermediate suite that does, one suite at a time. |
| BST-2005 | `<to>` is older than `<from>` (checked first: an `upgradeFrom` entry never allows it) | A rollback is a restore of the pre-upgrade backup (ADR-0011), not a re-lock. |

If no environment of the stack has ever run `<from>`, nothing needs an upgrade path: delete
`ferrum-stack.lock` and run `lock` again.

**Nexus image.** Nexus publishes no image; Kubernetes stacks run one built from the suite's
pinned commit. Build and push it for the new suite, then put the printed digest-pinned reference
into `products.nexus.image.reference` before re-locking:

```bash
ferrum-bastion build nexus --push registry.example.com/ferrum/ferrum-nexus
```

`build nexus` reads the commit of the stack's suite.

## 3. Review the change

Commit the stack file and the lock together, and review them like code:

```bash
ferrum-bastion diff --env staging    # rendered files against the last deployment
ferrum-bastion plan --env staging    # ordered steps
```

The diff shows the new image digests, binary checksums and chart versions. The lock records
everything the environment will run.

## 4. Deploy environment by environment

Deploy the first non-production environment, verify it, and promote:

```bash
ferrum-bastion deploy --env staging
ferrum-bastion verify --env staging
ferrum-bastion deploy --env production --confirm production
```

- **Promotion.** With `promotesFrom: staging` on production, production refuses a lock that every
  staging target has not deployed and verified in its latest run that changed it (BST-5103).
- **Protected environments** also refuse `--update-lock`.
- **Upgrade order.** Within a deployment, `deploy` upgrades in catalog order: Edge control planes
  before data planes, and Edge before Foundry and Nexus.
- **VM targets.** `deploy` runs `ansible/playbooks/site.yml`, which converges a target's Edge
  control planes, then its gateways and data planes, one host at a time: a host restarts Edge and
  reports ready before the next one starts, and the first failure stops the run. It does not ask
  whether a backup was taken. Take the backup first. The standalone `ansible/playbooks/upgrade.yml` refuses to run
  without `-e bastion_upgrade_backup_confirmed=true` (`ansible/README.md`).

## Going back

- **Before a forward-only migration ran** (for example, staging failed before Edge restarted):
  revert the stack-and-lock commit and deploy again.
- **After one ran:** restore the backup taken before the upgrade, then deploy the reverted commit.
  `lock` refuses the downgrade (BST-2005) as long as the lock on disk names the newer suite. Revert
  the lock together with the stack file.

## What has been exercised

The upgrade path between two suites is covered by CLI tests and by a two-suite catalog built with
`scripts/suite-release.py` against fake upstream releases. Both check:
- the current suite is chosen;
- `newerSuite` is reported;
- an allowed upgrade re-locks and renders the new digests;
- a downgrade and a skipped suite are refused.

The catalog holds one real suite release today, so no deployment has been upgraded between real
releases. [docs/STATUS.md](../STATUS.md) says when one has.
