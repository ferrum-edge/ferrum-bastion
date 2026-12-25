# ADR-0011: Lifecycle changes go through the stack file, not dedicated commands

- Status: accepted
- Date: 2026-12-06

## Context
The original proposal listed `scale`, `upgrade`, `rollback`, `backup`, `restore`, `migrate` and
`adopt` as candidate commands. It also required that commands not be advertised until they work.
Bastion's model is declarative: `ferrum-stack.yaml` plus `ferrum-stack.lock` describe the desired
deployment, `deploy` converges to it, and history records what was deployed (run id, lock digest,
render digest). A command that changes a deployment without changing those files would make the
repository disagree with what runs, and the change would escape review.

## Decision
- **upgrade**: change `spec.suite` (or move to a newer suite release), run `lock`, review
  `diff`/`plan`, then `deploy`.
  - A stale lock is refused (exit 3).
  - Protected environments refuse `--update-lock` and need `--confirm`.
  - `promotesFrom` enforces the promotion order.
  - New upstream releases never upgrade a stack automatically (ADR-0004).
  - On VMs the Ansible upgrade playbook additionally requires a confirmed backup for components with
    forward-only migrations.
  - Nexus does not migrate its database on start. The operator stops it, backs up, and runs its
    migrate command ([docs/guides/upgrading.md](../guides/upgrading.md)); Bastion does none of these.
- **rollback**: revert the commit that changed the stack and lock, then `deploy`.
  - Edge database mode, the control plane and Nexus run forward-only schema migrations. After one
    has run, rolling back needs the database backup taken before the upgrade; Bastion does not
    pretend otherwise.
  - `helm rollback` still works on Bastion-installed releases. Bastion's record then no longer
    matches the cluster, and the next `deploy` converges back to what the stack file says.
- **scale**: change `replicas` (Kubernetes) or the blueprint's instance counts, then `deploy` or
  `apply`.
- **backup / restore**: not implemented. Use the database service's own backups: managed-service
  snapshots and retention (for example `backup_retention_period` on the `aws-rds-postgres`
  blueprint), or `pg_dump`/`pg_restore`. Use Edge's admin API `GET /backup` for its configuration
  (ferrum-edge `docs/admin_backup_restore.md`).
  `spec.backup` is accepted by the schema for forward compatibility, but `validate` refuses
  `spec.backup.enabled: true` until an implementation exists, so the setting cannot look effective.
- **migrate**: the migration onboarding script (`integrations/migration/onboard.sh`) wraps
  `ferrum-migrate` and can deploy the evaluation through `ferrum-bastion`. The CLI does not
  duplicate it.
- **adopt**: existing infrastructure is referenced with `ownership: existing` and never changed or
  destroyed. Taking over workloads that Bastion did not create needs ownership-transfer rules that
  are not designed yet, so Bastion refuses to take over a namespace it did not create.

None of these commands is advertised by `ferrum-bastion --help`. `docs/STATUS.md` lists them as
absent, with the procedure to use instead.

## Consequences
- Qualification of upgrade and rollback (ADR-0009) means exercising these procedures. The rollback
  procedure can be exercised today. The upgrade procedure needs a second suite release in the
  catalog, so nothing can be `qualified` before then.
- A future command (for example a guided `upgrade` that edits the stack and lock and shows the diff)
  must keep the stack file the source of truth, and needs a new ADR.
