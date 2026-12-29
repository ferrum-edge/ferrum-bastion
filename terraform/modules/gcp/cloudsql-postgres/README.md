# cloudsql-postgres (Google Cloud)

Cloud SQL for PostgreSQL for Ferrum Edge `database` (and `cp`) mode, with the defaults set for
production:

- **No password in Terraform state.** The Edge user's password reaches Cloud SQL and Secret Manager
  only through write-only arguments ([below](#secrets)).
- Private IP only, through Private Service Access. TLS is required on every connection
  (`ssl_mode = "ENCRYPTED_ONLY"`).
- Deletion protection in both the provider and the Cloud SQL API.
- Daily backups (14 kept) with 7 days of point-in-time recovery, and disk auto-resize.
- Connection, checkpoint, lock-wait and temp-file logging. Successful statements are not logged,
  because Edge stores gateway configuration that can carry credentials.

Status: **experimental** (mocked tests only; see
`tests/terraform/gcp/database_network.tftest.hcl`).

It needs OpenTofu or Terraform 1.11 or later: ephemeral values and write-only arguments.

## Secrets

With `create_edge_user = true` (the default), an ephemeral `random_password` generates the password of
the built-in user `edge_user_name`. It is never in state or plans. Two Secret Manager secrets hold it:

| Secret | Holds |
|---|---|
| `<database_url_secret_id>` | The full `FERRUM_DB_URL`, password included. Give the fleet this one. |
| `<database_url_secret_id>-password` | The password alone. Only the identity that runs OpenTofu or Terraform reads it, so the user and the URL get the same one even when an apply is retried. |

- The module grants no access to either secret.
- To rotate, bump `edge_password_version`, then restart Edge.
- A user created through the Cloud SQL API is a member of `cloudsqlsuperuser`. To run Edge as a plain
  role, set `create_edge_user = false`; the module then creates neither the user nor the secrets. The
  steps are in the
  [blueprint README](../../../blueprints/gcp-cloudsql-postgres/README.md#known-limitations).
- Destroy leaves the user in the instance (`deletion_policy = "ABANDON"`), because objects it owns
  would block `DROP ROLE`.
- Client certificates (`ssl_mode = "TRUSTED_CLIENT_CERTIFICATE_REQUIRED"`) are issued out of band.
  Issuing them here would put the private key in state.

## Inputs and outputs

| Name | Type | Default | Description |
|---|---|---|---|
| `project_id` | `string` | required | Project for the instance and the Secret Manager secrets. |
| `region` | `string` | required | Region of the Cloud SQL instance. |
| `name` | `string` | required | Cloud SQL instance name (lowercase letters, digits, hyphens; names are reserved for a week after deletion). |
| `labels` | `map(string)` | `{}` | Labels (sanitized to GCP rules) for the instance and the secrets. |
| `network_self_link` | `string` | required | VPC that reaches the instance over its private IP. |
| `create_private_service_access` | `bool` | `true` | Allocate a range and create the Private Service Access peering (servicenetworking). Set false when the VPC already has PSA; a second connection on the same VPC conflicts. |
| `psa_prefix_length` | `number` | `20` | Prefix length of the allocated PSA range created by this module. |
| `allocated_ip_range` | `string` | `null` | Name of an existing allocated PSA range the instance must use (null lets Cloud SQL pick from the VPC's PSA ranges). |
| `database_version` | `string` | `"POSTGRES_16"` | Cloud SQL engine version (upstream CI uses PostgreSQL 16; no minimum is documented upstream). |
| `edition` | `string` | `"ENTERPRISE"` | ENTERPRISE or ENTERPRISE_PLUS. |
| `tier` | `string` | `"db-custom-2-7680"` | Machine tier. |
| `availability_type` | `string` | `"ZONAL"` | ZONAL, or REGIONAL for high availability (standby in another zone). |
| `disk_size_gb` | `number` | `20` | Initial disk size in GiB (auto-resize is on). |
| `encryption_key_name` | `string` | `null` | Cloud KMS key for CMEK (null = Google-managed encryption). |
| `deletion_protection` | `bool` | `true` | Both the provider-level and the Cloud SQL API deletion protection. Disable explicitly before deleting data. |
| `backup_start_time` | `string` | `"03:00"` | Daily backup window start (HH:MM, UTC). |
| `retained_backups` | `number` | `14` | Number of automated backups kept. |
| `transaction_log_retention_days` | `number` | `7` | Days of write-ahead logs kept for point-in-time recovery (1-7 for ENTERPRISE). |
| `maintenance_window` | `object(...)` | `null` | Optional maintenance window {day (1=Monday..7), hour (0-23)}. |
| `iam_authentication` | `bool` | `true` | Set cloudsql.iam_authentication=on so people and tools can sign in with IAM. Ferrum Edge itself cannot (no IAM/token database auth upstream) and uses the built-in user below. |
| `ssl_mode` | `string` | `"ENCRYPTED_ONLY"` | Cloud SQL ssl_mode. ENCRYPTED_ONLY requires TLS for every connection. TRUSTED_CLIENT_CERTIFICATE_REQUIRED adds client-certificate mTLS: issue the client certificate out of band (gcloud sql ssl client-certs create), store certificate and key in Secret Manager and give them to the fleet as FERRUM_DB_TLS_CLIENT_CERT_SOURCE / FERRUM_DB_TLS_CLIENT_KEY_SOURCE (upstream docs/configuration.md:375-378). |
| `additional_database_flags` | `map(string)` | `{}` | Extra Cloud SQL database flags (name => value), for example cloudsql.enable_pgaudit plus pgaudit.log, or log_statement. Statement-level logging can record credential-bearing statements such as ALTER ROLE ... PASSWORD in Cloud Logging; review before enabling. |
| `database_name` | `string` | `"ferrum"` | Database created for Ferrum Edge. |
| `create_edge_user` | `bool` | `true` | Create the built-in PostgreSQL user Edge connects with and write FERRUM_DB_URL and the password to Secret Manager. The password is generated ephemerally and sent only through write-only arguments: it is never in state. |
| `edge_user_name` | `string` | `"ferrum_edge"` | Built-in user for Edge. |
| `edge_password_version` | `number` | `1` | Bump to rotate the Edge user's password and write a new version of both secrets (restart Edge afterwards). |
| `database_url_secret_id` | `string` | `"ferrum-edge-db-url"` | Secret Manager secret ID that holds FERRUM_DB_URL. A second secret, `<database_url_secret_id>-password`, holds the Edge user's password alone. |
| `secret_replica_locations` | `list(string)` | `[]` | Secret Manager user-managed replica locations for both secrets; empty uses automatic replication. |

| Output | Description |
|---|---|
| `instance_name` | Cloud SQL instance name. |
| `connection_name` | Instance connection name (project:region:instance). |
| `private_ip_address` | Private IP of the instance. |
| `database_name` | Database created for Ferrum Edge. |
| `database_url_secret_ref` | Secret Manager reference of FERRUM_DB_URL in Edge's _GCP grammar (`projects/<p>/secrets/<s>/versions/latest`). Null when create_edge_user is false (create the user and secret out of band). |
| `database_url_secret` | Secret ID and project, for edge_secrets.FERRUM_DB_URL in the fleet (null when not created). |
| `server_ca_cert_pem` | Cloud SQL server CA certificate (public; the provider marks it sensitive). Pass to the fleet's database_ca_cert_pem for FERRUM_DB_TLS_MODE=verify-ca. |

## Usage

```hcl
module "cloudsql" {
  source            = "../../modules/gcp/cloudsql-postgres"
  project_id        = "shop-prod-edge"
  region            = "europe-west1"
  name              = "shop-prod-ferrum"
  network_self_link = module.network.network_self_link
}

module "fleet" {
  # ...
  edge_secrets         = { FERRUM_DB_URL = module.cloudsql.database_url_secret } # plus the other secrets
  database_tls_mode    = "verify-ca"
  database_ca_cert_pem = module.cloudsql.server_ca_cert_pem
}
```

The URL host is the private IP, so Edge can use `require` or `verify-ca`, not `verify-full`.

## Brownfield

- The VPC already has Private Service Access: set `create_private_service_access = false`, and
  `allocated_ip_range` to choose the range. A second connection on the same VPC conflicts.
- To use a database that already exists, do not use this module. Put the full URL in a secret you own
  and name it in the fleet's `edge_secrets.FERRUM_DB_URL`.
- To adopt an existing instance into management:

```hcl
import {
  to = module.cloudsql.google_sql_database_instance.this
  id = "projects/shop-prod-edge/instances/shop-prod-ferrum"
}
```

Review the plan: flags, backups and IP settings converge to this module.

## Destroying

Destroying takes two steps:
1. Apply with `deletion_protection = false`.
2. Destroy.

Cloud SQL reserves the instance name for a week after deletion.

## Cost drivers

| Item | Driver |
|---|---|
| Instance | `tier`, `edition`; `availability_type = "REGIONAL"` roughly doubles compute and storage |
| Storage | SSD GiB-month; growth is automatic and does not shrink |
| Backups and logs | `retained_backups`, `transaction_log_retention_days` |
| Secret Manager | Two secrets: versions and accesses |
| Cloud Logging | Connection and checkpoint logs |
