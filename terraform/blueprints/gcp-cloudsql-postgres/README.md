# Blueprint: gcp-cloudsql-postgres

Cloud SQL for PostgreSQL for Ferrum Edge database mode. The instance has a private IP only, and
TLS is required on every connection. Deletion protection is on, backups have point-in-time
recovery, and the blueprint creates a dedicated Edge user whose URL and password are stored in
Secret Manager.

Composition:
- [`network`](../../modules/gcp/network/README.md) (references the VPC; creates one without subnetworks only when none is given)
- [`cloudsql-postgres`](../../modules/gcp/cloudsql-postgres/README.md)

Status: **experimental**. Validated with `tofu validate`, mocked `tofu test`
(`tests/terraform/gcp/run.sh`), checkov and trivy. No real-project run is recorded (ADR-0009).

## How Bastion uses it (render contract section 5)

- `database_url_secret_ref = projects/<p>/secrets/<id>/versions/latest` is Edge's `_GCP`
  grammar. It is a reference, never the value.
- `gateway_endpoints = []` and `ansible_inventory = {}`.
- Pass `database_url_secret` (`{project, secret}`) to `gcp-mig-fleet` as
  `edge_secrets.FERRUM_DB_URL`, and `server_ca_cert_pem` as `database_ca_cert_pem` for
  `verify-ca`.

## Operator permissions

What the identity that runs OpenTofu or Terraform needs, besides access to the state backend
([`terraform/README.md`](../../README.md#state-backend-permissions)). "Manage" means create, read,
change, tag and delete. The list follows from the resources and data sources of this blueprint and
the calls of the Google provider. It has not been tried with a restricted identity on a real project
(ADR-0009).

| Scope | Role or permission | When |
|---|---|---|
| `project_id` | `roles/cloudsql.admin`: instance, database and user | always |
| `project_id` | `roles/compute.networkAdmin`: the VPC, or the Private Service Access range and its peering (`servicenetworking.services.addPeering`) | `existing_network_self_link` is null, or `create_private_service_access = true` (default) |
| `project_id` | A custom role with `secretmanager.secrets.create` | `create_edge_user = true` (default) |
| The secrets `<database_url_secret_id>` and `<database_url_secret_id>-password` | A custom role with `secretmanager.secrets.get`, `update` and `delete`, and `secretmanager.versions.add`, `get`, `enable`, `disable` and `destroy` | `create_edge_user = true` (default) |
| The versions of the secret `<database_url_secret_id>-password` | `secretmanager.versions.access` (`roles/secretmanager.secretAccessor` contains it): read the password back | `create_edge_user = true` (default) |

- The two secrets do not exist before the first run. Grant their roles on the project, with IAM
  conditions that match only these secrets. For the custom role, one condition per secret:

  ```
  resource.name == "projects/<project number>/secrets/<secret>" ||
  resource.name.startsWith("projects/<project number>/secrets/<secret>/versions/")
  ```

  For `secretmanager.versions.access`, only the versions of the password secret:

  ```
  resource.name.startsWith("projects/<project number>/secrets/<database_url_secret_id>-password/versions/")
  ```
- Not confirmed: whether Cloud SQL checks further network permissions of the caller when Private Service
  Access already exists and `create_private_service_access = false`.

## Brownfield first

| You already have | Pass | The blueprint then |
|---|---|---|
| The Edge VPC | `existing_network_self_link` | Creates no network resource (only the PSA range and peering) |
| Private Service Access on that VPC | `create_private_service_access = false`, `allocated_ip_range` (optional) | Reuses the existing peering |
| An instance | `import` (below) | Adopts it. Review the plan: flags, backups and IP settings converge to this blueprint. |
| Nothing | (defaults) | Creates a custom-mode VPC without subnetworks, a /20 PSA range and the peering |

With `create_private_service_access = true` (the default) the VPC must be in `project_id`, because the
range is reserved there.

```hcl
import {
  to = module.cloudsql.google_sql_database_instance.this
  id = "projects/shop-prod-edge/instances/shop-prod-ferrum"
}
```

## Security decisions

- `ipv4_enabled = false` with a private network: there is no public IP and no authorized
  networks. `ssl_mode = ENCRYPTED_ONLY` by default. `TRUSTED_CLIENT_CERTIFICATE_REQUIRED` is
  opt-in, with client certificates issued out of band (`gcloud sql ssl client-certs create`) and
  given to Edge through `FERRUM_DB_TLS_CLIENT_CERT_SOURCE` / `FERRUM_DB_TLS_CLIENT_KEY_SOURCE`
  (upstream `docs/configuration.md:375-378`). Issuing them with Terraform would put the private
  key in state.
- Deletion protection is on in both the provider and the API. Backups are on, 14 are retained,
  and point-in-time recovery keeps 7 days of logs.
- Logging flags: connections, disconnections, checkpoints, lock waits and temp files are logged;
  `log_min_messages = error`.
  - Statement text is not logged (`log_min_duration_statement = -1`, `log_statement` unset). Edge
    writes gateway configuration, which can carry credentials, into this database.
  - pgAudit or `log_statement` can be turned on with `additional_database_flags` after review.
  - Query Insights records neither client addresses nor application tags.
- `cloudsql.iam_authentication = on` lets people and tools sign in with IAM. Edge cannot: it has
  no IAM/token database authentication upstream and reads a password URL
  (`docs/configuration.md:241`).
- The Edge user is a built-in user created through the Cloud SQL API, which makes it a member of
  `cloudsqlsuperuser`. Edge needs DDL rights because it runs migrations at startup. Its password
  comes from an ephemeral `random_password` and reaches Cloud SQL (`password_wo`) and Secret
  Manager (`secret_data_wo`) only through write-only arguments, so **it is never in state or
  plans** (OpenTofu/Terraform >= 1.11). `deletion_policy = ABANDON` leaves the role in place on
  destroy, because owned objects would block `DROP ROLE`.
- With `create_edge_user = true` (the default), the credential is stored in **two** Secret Manager
  secrets. Cover both in access rules, audit alerts and inventories:

  | Secret | Default name | Holds | Read by |
  |---|---|---|---|
  | `<database_url_secret_id>` | `ferrum-edge-db-url` | The full `FERRUM_DB_URL`, password included | The fleet's service account |
  | `<database_url_secret_id>-password` | `ferrum-edge-db-url-password` | The Edge user's password alone | Only the identity that runs OpenTofu or Terraform: it reads the password back, so the user and the URL get the same one even when an apply is retried |

  The blueprint grants no access to either. `gcp-mig-fleet` grants its service account the URL secret
  only; do not give it the password secret.

## Known limitations

**Database TLS is `require` on the fleet by default** (`gcp-mig-fleet` `database_tls_mode`):
encrypted, server not verified. `verify-full` cannot pass because the URL host is the private IP.
`verify-ca` checks the chain and validity without the hostname (upstream docs/configuration.md
"Database TLS") and works with this blueprint's server CA. To turn it on, in `gcp-mig-fleet`:

```hcl
database_tls_mode    = "verify-ca"
database_ca_cert_pem = <gcp-cloudsql-postgres output server_ca_cert_pem>
```

The CA is exclusive (it replaces the public roots). When Cloud SQL rotates its server CA, add the
new CA first, re-apply the fleet with the new `server_ca_cert_pem`, then complete the rotation.

**The Edge user is a member of `cloudsqlsuperuser`.** Every built-in user created through the Cloud
SQL API joins that role and gets `CREATEROLE` and `CREATEDB` (Cloud SQL docs, "About PostgreSQL
users"). The module accepts this so that the generated password stays out of state. To run Edge as a
plain role instead:

1. Set `create_edge_user = false` and apply. The module then creates neither the user nor the two
   secrets.
2. Set a password for the `postgres` user (prompted, not on the command line):
   `gcloud sql users set-password postgres --instance=<instance> --prompt-for-password`.
3. From a host in the VPC (`tofu output -raw server_ca_cert_pem > server-ca.pem`):

   ```sh
   psql "host=<private_ip_address> dbname=ferrum user=postgres sslmode=verify-ca sslrootcert=server-ca.pem"
   ```

   ```sql
   CREATE ROLE ferrum_edge LOGIN;
   \password ferrum_edge
   GRANT CONNECT, TEMPORARY ON DATABASE ferrum TO ferrum_edge;
   GRANT USAGE, CREATE ON SCHEMA public TO ferrum_edge;
   ```

   Roles created with `psql` do not join `cloudsqlsuperuser`. Edge creates its tables at first
   start, so test the grants in a non-production instance first.
4. Store the URL (`postgres://ferrum_edge:<percent-encoded password>@<private_ip_address>:5432/ferrum`)
   without putting it in argv or shell history: `gcloud secrets create ferrum-edge-db-url
   --replication-policy=automatic --data-file=-`, paste the URL, then press Ctrl-D.
5. Pass `{project, secret = "ferrum-edge-db-url"}` to `gcp-mig-fleet` as `edge_secrets.FERRUM_DB_URL`.

## Rotation

Bump `edge_password_version`. Terraform sets a new password and writes a new version of both secrets.
Connections Edge opens after that fail until Edge reads the new `latest` version. Rotate in a
maintenance window, then roll the fleet:
`gcloud compute instance-groups managed rolling-action replace <mig> --region <region>`.

## Protocol limitations

- PostgreSQL on 5432, reachable only through the VPC peering (and from networks that import its
  routes).
- The URL host is the private IP, so Edge can use `require` or `verify-ca` but not `verify-full`.
- `REGIONAL` availability gives a standby in another zone. Cross-region replicas are out of
  scope.

## Inputs and outputs

| Name | Type | Default | Description |
|---|---|---|---|
| `stack_name` | `string` | required | Bastion stack name (metadata.name), a DNS label. |
| `environment` | `string` | required | Bastion environment name, a DNS label. |
| `target_name` | `string` | `null` | Bastion target name as a label (lowercase letters, digits, `-`), tagged `bastion-target` with the other ownership tags. Bastion always sets it; destroy requires it. |
| `region` | `string` | required | GCP region. |
| `labels` | `map(string)` | `{}` | Labels (sanitized to GCP rules); ownership labels are always added. |
| `ferrum_edge_image` | `string` | `""` | Accepted for the common interface; unused by this database blueprint. |
| `ferrum_edge_version` | `string` | `""` | Accepted for the common interface; unused by this database blueprint. |
| `ferrum_edge_binary_sha256` | `map(string)` | `{}` | Accepted for the common interface; unused by this database blueprint. |
| `enable_http3` | `bool` | `false` | Accepted for the common interface; unused by this database blueprint. |
| `project_id` | `string` | required | Project for every resource. |
| `instance_name` | `string` | `null` | Cloud SQL instance name (null = <stack_name>-<environment>-ferrum). |
| `existing_network_self_link` | `string` | `null` | Existing VPC the Edge fleet uses (null creates a VPC without subnetworks). |
| `create_private_service_access` | `bool` | `true` | Create the PSA range and peering. Set false when the VPC already has Private Service Access. |
| `allocated_ip_range` | `string` | `null` | Existing PSA range name for the instance (when create_private_service_access is false). |
| `database_version` | `string` | `"POSTGRES_16"` | Cloud SQL engine version. |
| `tier` | `string` | `"db-custom-2-7680"` | Machine tier. |
| `edition` | `string` | `"ENTERPRISE"` | ENTERPRISE or ENTERPRISE_PLUS. |
| `availability_type` | `string` | `"ZONAL"` | ZONAL or REGIONAL (HA). |
| `disk_size_gb` | `number` | `20` | Initial disk size (auto-resize on). |
| `encryption_key_name` | `string` | `null` | Cloud KMS key for CMEK (null = Google-managed). |
| `deletion_protection` | `bool` | `true` | Provider and API deletion protection. |
| `retained_backups` | `number` | `14` | Automated backups kept. |
| `transaction_log_retention_days` | `number` | `7` | PITR log retention (days). |
| `iam_authentication` | `bool` | `true` | cloudsql.iam_authentication flag (people and tools; Edge uses the built-in user). |
| `ssl_mode` | `string` | `"ENCRYPTED_ONLY"` | ENCRYPTED_ONLY (default) or TRUSTED_CLIENT_CERTIFICATE_REQUIRED (client certificates issued out of band; see the module). |
| `additional_database_flags` | `map(string)` | `{}` | Extra Cloud SQL flags (for example pgAudit). Statement logging can record credential-bearing statements; review before enabling. |
| `create_edge_user` | `bool` | `true` | Create the Edge built-in user, the FERRUM_DB_URL secret and the password secret (password write-only, never in state). |
| `edge_user_name` | `string` | `"ferrum_edge"` | Built-in user for Edge. |
| `edge_password_version` | `number` | `1` | Bump to rotate the Edge password and write a new version of both secrets. |
| `database_url_secret_id` | `string` | `"ferrum-edge-db-url"` | Secret Manager secret ID for FERRUM_DB_URL. A second secret, `<database_url_secret_id>-password`, holds the Edge user's password alone. |
| `secret_replica_locations` | `list(string)` | `[]` | User-managed replica locations for both secrets (empty = automatic). |

| Output | Description |
|---|---|
| `gateway_endpoints` | None: this blueprint provisions no gateway. |
| `database_url_secret_ref` | Secret Manager reference of FERRUM_DB_URL (projects/<p>/secrets/<s>/versions/latest); a reference, never the value. |
| `ansible_inventory` | None: a managed database has no hosts. |
| `database_url_secret` | {project, secret} to use as edge_secrets.FERRUM_DB_URL in gcp-mig-fleet. |
| `private_ip_address` | Private IP of the instance. |
| `connection_name` | Instance connection name. |
| `server_ca_cert_pem` | Server CA (public certificate) for the fleet's database_ca_cert_pem (verify-ca). |
| `network_self_link` | VPC the instance is reachable from. |
| `network_created` | Which network resources this blueprint created. |
| `labels` | Labels before GCP sanitization (labels plus ownership labels). |

## Cost drivers

| Item | Default | Driver |
|---|---|---|
| Instance | db-custom-2-7680, Enterprise, ZONAL | `tier`, `edition`; `REGIONAL` roughly doubles compute and storage |
| Storage | 20 GB SSD, auto-resize | Growth is automatic and does not shrink |
| Backups and PITR logs | 14 backups, 7 days | `retained_backups`, `transaction_log_retention_days` |
| Secret Manager | 2 secrets (URL, password) | Versions and accesses |
| Cloud Logging | connection and checkpoint logs | Ingestion volume |
