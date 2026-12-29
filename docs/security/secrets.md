# Secrets

How Bastion handles secret values, where each value ends up, and what remains the operator's job.
The rules are in ADR-0006; this page describes what the CLI does today.

## Rules

- In `ferrum-stack.yaml` a secret is a **reference** with exactly one source: `generate`, `env`, `file`,
  `kubernetes`, `externalSecret`, `aws`, `azure`, `gcp`, `vault` or `sops`. No value is ever written in
  the stack file. The [stack file reference](../stack-file.md#secret-reference) lists the fields of
  each source, with an example.
- Values are resolved only during `deploy`/`apply`, and only for the products that use them.
- A value never appears in:
  - command-line arguments;
  - `rendered/` or `.bastion/deployed/`;
  - `ferrum-stack.lock`;
  - plans (`plan -o json`);
  - run history;
  - deployment summaries;
  - CLI output.
- Every resolved value is redacted from captured tool output before it is printed or recorded.
- Protected environments refuse `generate` for Compose and VM targets: production secrets come from a
  store the operator controls.

The CLI end-to-end tests check these rules on real deployments. `tests/e2e/cli/compose.sh` scenario 4
and `tests/e2e/cli/kind.sh` scenario 5 search every output, the lock and the state directory for
every secret value. On Kubernetes they also check that no Secret carries a
`last-applied-configuration` annotation.

## Where values go, per target

| Target | Delivery | At rest |
|---|---|---|
| Compose | Environment files referenced by the bundle (`edge.env`, `postgres.env` and others; the generated README lists the keys). | `.bastion/secrets/<stack>/<env>/`: directory 0700, files 0600. The CLI writes no `.gitignore`: add `.bastion/` to your repository's. Values are also in the containers' environment. |
| Kubernetes | Kubernetes Secrets, applied from standard input with server-side apply (no `last-applied` annotation). A `managed` Secret is created by Bastion; an `adopted` one is an existing Secret you name; an `external` one is materialized by the External Secrets Operator. | etcd. Enable encryption at rest in your cluster. `generate` values are also kept in `.bastion/secrets/<stack>/<env>/generated.env` (below). |
| VM (Ansible) | `BASTION_SECRET_*` variables in the `ansible-playbook` process environment. The role writes them to `<config dir>/<product>.secrets.env` (owner and group root, mode 0600, `no_log`); systemd reads it as root and no service account can. | The host's disk. |
| VM fleet from a blueprint | AWS and Google Cloud: Edge-native references (`*_AWS`, `*_GCP`) that Edge resolves at startup with the instance identity, so the instances get references, never values. Azure: Edge's `_AZURE` accepts only a service principal, so a boot-time helper reads Key Vault with the VM's managed identity and hands Edge `_FILE` settings (`docs/providers/azure.md`). | The provider's secret service; on Azure also files on the instance. |
| Terraform/OpenTofu | Blueprints use provider-managed secrets (for example the RDS-managed master password) and write references, not values. | Your state backend. It must be encrypted, because providers can still record sensitive attributes. |

Edge reads `_AWS`, `_AZURE`, `_GCP` and `_VAULT` references natively. When a stack uses one of those
sources for an Edge credential, a VM target with hosts (Ansible) gives Edge the reference, not the
value. Foundry and Nexus read secrets only from environment variables, so a credential they share with
Edge is still written as a value to their own secrets file on the host: the admin JWT key for both,
and for Nexus also the metrics bearer token.

Bastion does not deliver `spec.secrets` to a fleet that a blueprint installs (BST-3073, a warning).
Give those instances their references in the target's `infrastructure.variables` instead:
`edge_secret_env` on AWS, `edge_secrets` on Azure and Google Cloud
([fleets](../guides/fleet-and-cloud.md#instances-a-blueprint-creates-aws-azure-google-cloud)).

## Generated values

- `generate` creates a random value once and keeps it in the local store,
  `.bastion/secrets/<stack>/<env>/generated.env` (directory 0700, file 0600), for every target
  type, Kubernetes included, so later deploys reuse it. On Kubernetes the Secret is also created
  only if it does not exist. A later deploy never rotates it.
- A generated value has 48 alphanumeric characters (`foundryOidcCookieSecret`: 32).
  `generate: {length: N}` sets another length, from 32 to 128; it has no effect on a value that already
  exists. For `foundryOidcCookieSecret`, `validate` refuses a length oauth2-proxy cannot use (BST-3087).
- Generated TLS for Kubernetes (`frontendTls`/`admin.tls` `mode: generated`) is issued by the CLI. The
  Secret holds `ca.crt`, `tls.crt` and `tls.key`. The CA private key is discarded right after
  issuance; nothing is written under `.bastion/`. Use `existing` or `cert-manager` for certificates
  that must be renewed by your own PKI.
- Generated TLS for Compose keeps the certificate and key in the 0600 store.
- Generated server certificates carry an Authority Key Identifier, which clients verifying in X.509
  strict mode require (Python 3.13+ default contexts, `openssl verify -x509_strict`). Certificates
  generated by earlier Bastion versions lack it and are never re-issued by a later deploy. To replace
  one, delete the generated TLS Secret (for example `ferrum-edge-admin-tls`) on Kubernetes, or
  `edge-frontend-tls.crt` and `edge-frontend-tls.key` in the Compose store, then run `deploy` and
  restart the workloads that use it. Clients that pinned the old CA need the new `ca.crt`.

## Residual exposure (operator responsibility)

- **Compose**: anyone who can talk to the Docker daemon can read container environments
  (`docker inspect`), and therefore every secret. Treat Docker socket access as root access. Compose
  targets are for evaluation and single hosts.
- **Kubernetes**: anyone allowed to `get` Secrets in the namespace can read them. Restrict that RBAC
  and enable etcd encryption.
- **The machine running the CLI** holds every generated value (Kubernetes targets included,
  generated Kubernetes TLS excepted) and the Compose env files in `.bastion/secrets/`.
  Back up that directory as securely as the secrets themselves, or use an external store
  (`env`, `file`, `vault`, `sops` or a cloud secret manager) so nothing important lives there.
- **CI**: pass store credentials through the CI platform's secret mechanism or OIDC. The pipeline
  templates under `pipelines/` never echo them.
- **Rotation**: Bastion does not rotate secrets. Rotate in the source store, then run `deploy`.
  - On Kubernetes, Secrets fed from external references are re-applied on every deployment.
    Secrets whose values Bastion generated are created only once.
  - **Nexus master key (`nexusSecretKey`)**: Nexus uses `nexusSecretKey` (minimum 32 characters,
    validated before any Secret, env file, or fingerprint is written — `BST-6112` in the CLI and
    pre-write assertion in `ferrum_nexus`) to encrypt persisted settings, so the general
    source-store rotation procedure does **not** apply to it; replacing the key in place renders
    existing Nexus settings unreadable. Across Kubernetes, Compose, and Linux VM (Ansible)
    deployments, `deploy` validates the resolved `nexusSecretKey` — including migrations to a
    customer-managed (`kubernetes:`) Secret or back to `generate` — against the target's
    established key fingerprints (Kubernetes: `ferrum-nexus-key-marker`, `DeploymentRecord`
    generated and external fingerprints, and live `ferrum-nexus-credentials` while Nexus exists;
    Compose: existing `nexus.env`, `DeploymentRecord`, and existing Compose Nexus service
    containers/volumes; Linux VMs: `DeploymentRecord`, installed `ferrum-nexus.secrets.env`, and
    the retained `.bastion-nexus-key.sha256` marker in Nexus's data directory) and fails closed
    (`BST-6113` in the CLI; task failure in `ferrum_nexus`) before overwriting credentials or
    restarting Nexus. When Nexus uses a referenced external database, Bastion retains the target's
    key fingerprint across `destroy --delete-data` so a rebuild cannot silently bind a different
    key to surviving encrypted data. Migrating `nexusSecretKey` from `generate` to a CLI-verifiable
    external store (`env`, `file`, `vault`, `aws`, `azure`, `gcp`, `sops`) or a `kubernetes:`
    Secret is permitted when the exact existing key value is supplied. Handing off an already
    Bastion-bound `ferrum-nexus-credentials` Secret directly to an `externalSecret:` ref is refused
    (`BST-6113`) because Bastion cannot verify the remote store's value before External Secrets
    Operator overwrites `secret-key`.
  - **Bastion-managed PostgreSQL (`postgresPassword`)**: the official PostgreSQL container image
    only applies `POSTGRES_PASSWORD` when initializing an empty `PGDATA` volume; changing the
    Secret or env file alone does not update existing database role passwords inside PostgreSQL. To
    rotate an externally sourced `postgresPassword` on an existing deployment:
    1. Update the database role password inside the running database first, piping the SQL over
       stdin rather than command-line arguments:
       - **Kubernetes** (`postgresPassword`, role `postgres`):
         `kubectl exec -i -n <ns> pod/ferrum-postgres-0 -c postgres -- psql -U postgres -d postgres -v ON_ERROR_STOP=1`
         with `ALTER USER postgres WITH PASSWORD ...;`
       - **Compose** (`postgresPassword`, role `ferrum`): from the rendered target directory,
         `docker compose --env-file bastion.env exec -T postgres psql -U ferrum -d ferrum -v ON_ERROR_STOP=1`
         with `ALTER USER ferrum WITH PASSWORD ...;`. (Compose Nexus's managed database password is
         internally generated by Bastion and has no external-source rotation procedure.)
    2. Update `postgresPassword` in your external secret store (`env`, `file`, `vault`, `sops`, or
       cloud secret manager) and run `deploy`. On Kubernetes, `deploy` verifies password
       authentication (`PGREQUIREAUTH=scram-sha-256,md5,password`) against owned
       `pod/ferrum-postgres-0`'s non-loopback pod IP before updating `ferrum-postgres-credentials`
       or application database URL Secrets and fails closed (`BST-6113`) if the replacement
       password does not authenticate.
    3. Restart workloads that read database credentials at startup (below).
  - The products read secrets at startup. If a workload does not restart on its own, restart it
    (`kubectl rollout restart`, `docker compose up -d --force-recreate`, `systemctl restart`).
