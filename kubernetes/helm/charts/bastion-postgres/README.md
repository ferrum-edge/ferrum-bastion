# bastion-postgres (EVALUATION ONLY)

A single-instance PostgreSQL 16.16 (official `postgres:16.16-alpine` image, pinned by digest in
`catalog/dependencies.yaml`) for evaluation and non-protected environments: Edge database mode and
Nexus on PostgreSQL without a managed database. Render contract section 3.3a, release
`ferrum-postgres`.

**Not for production**: no replication, no backups, no TLS, no point-in-time recovery, one pod.
The Bastion CLI refuses it in protected environments; reference a managed database (RDS, Cloud SQL,
Azure Database for PostgreSQL, an operator such as CloudNativePG) instead.

## What it renders

- StatefulSet `<release>` (1 replica) with a `volumeClaimTemplates` PVC `data-<release>-0`
  (`persistence.size`, default 2Gi). The PVC is **kept** by `helm uninstall` (the StatefulSet keeps the default `persistentVolumeClaimRetentionPolicy` Retain, so Kubernetes never
  deletes StatefulSet claims automatically); delete it yourself to drop the data.
- Service `<release>` (ClusterIP 5432) and headless Service `<release>-headless`.
- ConfigMap with an init script that creates each database in `databases` (default
  `[ferrum, nexus]`) that does not exist. It runs at **every pod start**, so a database you add to
  the list later is created too. None is ever dropped.
- ServiceAccount (no token mounted) and an ingress NetworkPolicy admitting only pods whose
  `app.kubernetes.io/instance` is `ferrum-edge`, `ferrum-cp` or `ferrum-nexus` (fail-closed).

The release name is the fullname, so the in-cluster host is `ferrum-postgres.<namespace>.svc`.

## Inputs

| Key | Default | Notes |
|---|---|---|
| `image.repository` / `image.digest` | `docker.io/library/postgres` / pinned | digest-only; empty digest fails the render |
| `existingSecret` | `ferrum-postgres-credentials` | key `postgres-password` (superuser `postgres`) |
| `databases` | `[ferrum, nexus]` | lowercase identifiers |
| `persistence.enabled` / `size` / `storageClass` | `true` / `2Gi` / cluster default | `false` uses an emptyDir (data lost on restart) |
| `networkPolicy.allowedPodSelectors` | Edge, CP, Nexus releases | add peers if you rename releases |

Security: uid/gid 70 (the image's `postgres` user), `readOnlyRootFilesystem` (data, socket and `/tmp`
are volumes), all capabilities dropped, `seccompProfile: RuntimeDefault`, grace period 60s (the
image stops on SIGINT, fast shutdown).

## Connection URLs

Bastion writes these into Secrets `ferrum-edge-db` and `ferrum-nexus-db` (key `url`):

```text
postgres://postgres:<password>@ferrum-postgres.<namespace>.svc:5432/ferrum
postgres://postgres:<password>@ferrum-postgres.<namespace>.svc:5432/nexus
```

## Verification status

Installed by the kind e2e (`tests/e2e/kubernetes/run.sh`) as the database of Edge (2 replicas) and
Nexus; the PVC surviving `helm uninstall` is asserted there.
