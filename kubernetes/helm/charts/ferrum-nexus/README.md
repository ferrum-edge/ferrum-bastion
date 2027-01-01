# ferrum-nexus (Bastion bridge chart)

Deploys [Ferrum Nexus](https://github.com/ferrum-edge/ferrum-nexus) v1.7.0 (commit
`820015a56cb84e0df1e2036239d75e15d6e0d1bf`), the developer portal for Ferrum Edge. Upstream
publishes **no image and no chart**: build the image from the tagged commit
(`scripts/build-nexus-image.sh`) or supply your own, push it to your registry and pin its digest.
Every environment variable the chart sets is read by upstream `server/src/config/index.ts` and is
cited in `templates/deployment.yaml`.

It is usable without Bastion. `docs/architecture/render-contract.md`, section 3.3, lists most of the keys that the
Bastion CLI sets; `cli/src/render/kubernetes.rs` has all of them.

## What it renders

| Object | When |
|---|---|
| Deployment `<fullname>`: **1 replica, strategy Recreate** (fixed) | always |
| Service `<fullname>` (port 80 -> 8787) | always |
| PersistentVolumeClaim `<fullname>-data` (`helm.sh/resource-policy: keep`, Argo CD `Prune=false` and `IgnoreExtraneous`) | `database.driver=sqlite` and `persistence.enabled` |
| ServiceAccount | `serviceAccount.create` |
| NetworkPolicy (ingress only, fail-closed) | `networkPolicy.enabled` (default) |
| HTTPRoute / Ingress | `httpRoute.enabled` / `ingress.enabled` |

Upstream requires exactly one active Nexus writer (ferrum-nexus `docs/operations.md`, "8. Scaling") and
its migrations need every instance stopped, so the chart never runs two pods at once (Recreate, no
PDB). Plan for a short portal outage on every rollout.

## Required inputs

- `image.repository` + `image.digest` (`sha256:<64 hex>`; the render fails without a digest).
- `edge.adminUrl` (`https://ferrum-edge-ferrum-gateway-admin.<namespace>.svc:9443`) and, for a
  private CA, `edge.caSecret.{name,key}` (projected to `FERRUM_ADMIN_CA_FILE`). `http://` is refused
  unless `edge.allowInsecureHttp=true`.
- `edge.namespace`: must equal Edge `FERRUM_NAMESPACE` (default `ferrum`), otherwise
  `/api/health/edge` reports the namespace as not routed.
- `publicUrl`: the portal's public origin (`NEXUS_PUBLIC_URL`; e-mail links, SSO redirects).
- `existingSecret` (Bastion: `ferrum-nexus-credentials`): `secret-key` (master key; losing it makes
  encrypted settings unreadable), `admin-jwt-secret` (must equal Edge `FERRUM_ADMIN_JWT_SECRET`),
  optional `bootstrap-token` (founding super-admin token; the reference is `optional: true`, so
  the pod starts without it and `NEXUS_BOOTSTRAP_TOKEN` stays unset).
- `database.driver` (`sqlite` | `postgres` | `mysql` | `mongodb`) and, except for sqlite,
  `database.existingSecret` (Bastion: `ferrum-nexus-db`, key `url`).

## Bastion extensions (not in render contract 3.3; safe defaults)

`edge.allowInsecureHttp`, `persistence.{accessModes,existingClaim,annotations}`,
`service.annotations`, `networkPolicy.allowedNamespaceSelectors` / `allowedPodSelectors`
(fail-closed: empty lists admit nothing), `allowPrivateUpstreams` (false), `logLevel`,
`terminationGracePeriodSeconds` (30), `serviceAccount`, `podSecurityContext` (uid/gid 1000, the
image's `node` user), `securityContext` (`readOnlyRootFilesystem`, drop ALL, RuntimeDefault),
`probes`, scheduling keys, `extraEnv` (managed names refused), `httpRoute`, `ingress`,
`nameOverride`, `fullnameOverride`. `values.schema.json` is strict.

Health: `/api/health` answers 200 for `ok` and `degraded` (Edge down only degrades the portal) and
503 only when the database probe fails; it is used for startup and readiness. Liveness is a TCP
check so an Edge outage never restarts Nexus.

## Upgrades and schema migrations (runbook)

Nexus creates its schema only in an **empty** database and **refuses to start** when migrations are
pending. Nexus 1.5.0 and 1.6.0 both have new ones, 1.7.0 has none. A new Nexus version with schema changes therefore needs:

1. Stop Nexus: `kubectl -n <ns> scale deployment/ferrum-nexus --replicas=0` returns before the pod has ended. Wait
   until `kubectl -n <ns> get pods -l app.kubernetes.io/instance=<release>` finds none; a `Terminating` one still
   writes. Freeze admin writes to Edge until step 6 is done: going back loses them.
2. Back up the Nexus database **and** the Edge database together, plus `secret-key` and
   `admin-jwt-secret`. This backup is the only way back.
3. If the new Nexus version pairs with a newer Edge, upgrade Edge now, control planes before data planes.
   Nexus 1.7.0 needs Edge 1.7.0, which changes no database of Edge 1.5.0 or 1.6.0, but migrates an older one when it
   starts.
4. Run the migration once from the **new** image with the same environment, e.g. a one-off Job
   or pod using the new digest, the same `NEXUS_DB_DRIVER` / `NEXUS_DB_URL` (or SQLite volume) and
   command `node server/dist/db/migrate-cli.js`. For PostgreSQL it takes an advisory lock and needs
   a direct (not transaction-pooled) connection.
5. Check the ledger. It must list every migration of the new version with the state `applied`. `Schema ready` alone is
   no proof: an older image prints it too. The queries are those of `ferrum-nexus@v1.7.0 docs/operations.md`, "Schema and
   upgrades":

   | `database.driver` | Query |
   |---|---|
   | `sqlite`, `postgres`, `mysql` | `SELECT id, state FROM schema_migrations ORDER BY id` |
   | `mongodb` | `db.schema_migrations.find().sort({ _id: 1 })` |
6. `helm upgrade` with the new `image.digest`; the Deployment returns to 1 replica. Then lift the freeze.

An older Nexus refuses the migrated database: going back means restoring both backups. The chart does not run
migrations automatically (a Helm hook could race a running instance). With the Bastion CLI, follow
`docs/guides/upgrading.md`.

## Example (without Bastion)

```bash
helm upgrade --install ferrum-nexus kubernetes/helm/charts/ferrum-nexus -n ferrum \
  -f kubernetes/helm/values-profiles/api-management/ferrum-nexus.yaml \
  --set image.repository=registry.example.com/ferrum/ferrum-nexus \
  --set image.digest=sha256:<digest printed by scripts/build-nexus-image.sh>
```

## Verification status

- Static: `helm lint --strict` (postgres and sqlite ci values), every profile rendered and
  kubeconform-validated, negative renders (`tests/e2e/kubernetes/static.sh`).
- kind e2e (`tests/e2e/kubernetes/run.sh`): PostgreSQL driver, private-CA admin TLS,
  `/api/health` 200 and `/api/health/edge` reporting the gateway reachable. The SQLite + PVC path and
  SMTP are rendered and schema-checked only. See `tests/e2e/kubernetes/RESULTS.md`.
