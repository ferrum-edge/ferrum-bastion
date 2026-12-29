# rds-postgres (AWS)

RDS for PostgreSQL for Ferrum Edge `database` (and `cp`) mode, with the defaults set for
production:

- **No password in Terraform state.** `manage_master_user_password = true`: RDS generates the
  master password and keeps it, rotated, in a Secrets Manager secret
  (`master_user_secret_arn`).
- Storage is encrypted (optional CMK). gp3 with storage autoscaling.
- Not publicly accessible.
- Multi-AZ, deletion protection, final snapshot, 7-day backups.
- `rds.force_ssl = 1`.
- Enhanced monitoring at 60 s. Logs exported to CloudWatch.
- The security group admits only the given security groups (the Edge fleet, EKS nodes or pods) and
  optional CIDRs. `0.0.0.0/0` is rejected, and so is a database that nothing can reach.

Status: **experimental** (mocked tests only; see `tests/terraform/aws/rds_postgres.tftest.hcl`).

## The database URL secret

Edge takes one connection string, `FERRUM_DB_URL` (docs/configuration.md:241), and resolves it
from Secrets Manager with `FERRUM_DB_URL_AWS = <secret ARN>`. The module creates **an empty
secret** for that URL (`database_url_secret_arn`). Terraform never writes its value. That is
deliberate:

1. Writing the URL from Terraform would place the password in state, which ADR-0006 forbids.
2. The master credential rotates every 7 days. A URL built from it would break at the first
   rotation. Edge needs a **dedicated, non-rotating (or separately rotated) user**.

One-time bootstrap, done by an operator with network access to the database (for example over
SSM port forwarding through an Edge instance):

```sh
# 1. Read the master credential (shown only on the operator's terminal).
aws secretsmanager get-secret-value --secret-id "$(tofu output -raw database_master_user_secret_arn)" \
  --query SecretString --output text
# 2. Connect with psql as the master user and create the Edge user:
#      CREATE ROLE ferrum_edge LOGIN PASSWORD '<generated>';
#      GRANT ALL ON DATABASE ferrum TO ferrum_edge;
#      \c ferrum
#      GRANT ALL ON SCHEMA public TO ferrum_edge;
# 3. Store the full URL (shape: tofu output database_url_template; percent-encode the password).
aws secretsmanager put-secret-value --secret-id "$(tofu output -raw database_url_secret_ref)" \
  --secret-string 'postgres://ferrum_edge:<password>@<address>:5432/ferrum?sslmode=require'
```

Edge resolves references at startup. Until the URL secret has a value, database-mode instances
fail to start: the systemd unit restarts them and the ASG replaces them. Bootstrap with
`min_size = desired_capacity = 0`, populate the secret, then scale up (see the aws-vm-fleet
blueprint README).

**Known limitation: database TLS.** `rds.force_ssl = 1` refuses plaintext. With
`FERRUM_DB_TLS_MODE=require` (the aws-vm-fleet blueprint's default) the connection is encrypted
but the server is not verified. It is the default because RDS certificates chain to the Amazon
RDS CAs, which are not in Edge's bundled public roots (upstream docs/configuration.md "Database
TLS": `verify-full` without a configured CA uses the public roots). To verify the server:

```sh
region=eu-west-1
curl -fsSL "https://truststore.pki.rds.amazonaws.com/$region/$region-bundle.pem" -o rds-ca-bundle.pem
aws secretsmanager create-secret --name ferrum/rds-ca-bundle --secret-string file://rds-ca-bundle.pem
```

- aws-vm-fleet blueprint: set `database_ca_bundle_secret_arn` to that secret's ARN. The blueprint
  sets `FERRUM_DB_TLS_MODE=verify-full` and `FERRUM_DB_TLS_CA_CERT_SOURCE=aws://<arn>` and grants
  the instance role read on the secret.
- Elsewhere: set `FERRUM_DB_TLS_MODE=verify-full` and `FERRUM_DB_TLS_CA_CERT_SOURCE=aws://<arn>`
  (docs/configuration.md:372-374) and allow `secretsmanager:GetSecretValue` on the secret. That CA
  replaces the public root store, and the URL host must be the instance endpoint (`address`).

## Inputs and outputs

| Name | Type | Default | Description |
|---|---|---|---|
| `name` | `string` | required | DB instance identifier and name prefix. |
| `tags` | `map(string)` | `{}` | Tags applied to every resource that supports them. |
| `vpc_id` | `string` | required | VPC of the database. |
| `subnet_ids` | `list(string)` | `[]` | Private subnets for a new DB subnet group (two or more AZs). Ignored when db_subnet_group_name is set. |
| `db_subnet_group_name` | `string` | `null` | Existing DB subnet group to use instead of creating one. |
| `allowed_security_group_ids` | `list(string)` | `[]` | Security groups allowed to connect on the database port (the Edge fleet, EKS node or pod security groups). |
| `allowed_cidr_blocks` | `list(string)` | `[]` | IPv4 CIDRs allowed to connect on the database port (prefer security groups). |
| `engine_version` | `string` | `"16"` | PostgreSQL major (or major.minor) version. Edge documents no minimum; its CI uses 16 (catalog/products/edge.yaml). |
| `instance_class` | `string` | `"db.t4g.medium"` | DB instance class. |
| `allocated_storage` | `number` | `20` | Initial storage in GiB. |
| `max_allocated_storage` | `number` | `100` | Storage autoscaling ceiling in GiB (0 disables autoscaling). |
| `storage_kms_key_arn` | `string` | `null` | Optional customer-managed KMS key for storage. null uses aws/rds. Storage is encrypted either way. |
| `master_username` | `string` | `"ferrum_admin"` | Master user name. The password is generated and stored by RDS in Secrets Manager (manage_master_user_password); it never enters Terraform state. |
| `master_user_secret_kms_key_arn` | `string` | `null` | Optional customer-managed KMS key for the RDS-managed master user secret. |
| `db_name` | `string` | `"ferrum"` | Initial database created for Ferrum Edge. |
| `port` | `number` | `5432` | Database port. |
| `multi_az` | `bool` | `true` | Run a synchronous standby in a second AZ (doubles instance cost). |
| `deletion_protection` | `bool` | `true` | Refuse deletion of the instance. Turn off explicitly before destroying (ADR-0005: data is never deleted implicitly). |
| `skip_final_snapshot` | `bool` | `false` | Skip the final snapshot on deletion. |
| `backup_retention_period` | `number` | `7` | Days of automated backups (1-35). |
| `backup_window` | `string` | `null` | Daily backup window (UTC, hh24:mi-hh24:mi); null lets RDS choose. |
| `maintenance_window` | `string` | `null` | Weekly maintenance window (ddd:hh24:mi-ddd:hh24:mi); null lets RDS choose. |
| `performance_insights_enabled` | `bool` | `false` | Enable Performance Insights. |
| `performance_insights_kms_key_arn` | `string` | `null` | Optional KMS key for Performance Insights. |
| `monitoring_interval` | `number` | `60` | Enhanced Monitoring interval in seconds (0 disables; 1, 5, 10, 15, 30, 60). |
| `cloudwatch_logs_exports` | `list(string)` | `["postgresql", "upgrade"]` | PostgreSQL logs exported to CloudWatch Logs. |
| `iam_database_authentication_enabled` | `bool` | `false` | Enable IAM database authentication. Ferrum Edge cannot use it (it takes a static FERRUM_DB_URL), but operators may. |
| `ca_cert_identifier` | `string` | `"rds-ca-rsa2048-g1"` | RDS server certificate authority. |
| `parameters` | `map(string)` | `{}` | Extra DB parameter group parameters (name -> value). rds.force_ssl=1 is always set. |
| `apply_immediately` | `bool` | `false` | Apply modifications immediately instead of in the maintenance window. |
| `create_url_secret` | `bool` | `true` | Create an empty Secrets Manager secret to hold Edge's full postgres:// URL (FERRUM_DB_URL_AWS). Terraform never writes its value. |
| `url_secret_name` | `string` | `null` | Name of the URL secret (default <name>/ferrum-edge/db-url). |
| `url_secret_kms_key_arn` | `string` | `null` | Optional customer-managed KMS key for the URL secret (also grant it to the Edge role via secret_kms_key_arns). |
| `url_secret_recovery_window_days` | `number` | `7` | Recovery window of the URL secret when deleted (0 forces immediate deletion). |

| Output | Description |
|---|---|
| `identifier` | DB instance identifier. |
| `arn` | DB instance ARN. |
| `address` | Hostname of the DB instance (use it in the URL with sslmode verify-full). |
| `port` | Database port. |
| `db_name` | Initial database name. |
| `master_username` | Master user name (administration only; create a dedicated user for Edge). |
| `master_user_secret_arn` | ARN of the RDS-managed Secrets Manager secret holding the master credentials (JSON username/password; rotated by RDS). |
| `security_group_id` | Database security group. |
| `database_url_secret_arn` | ARN of the (initially empty) secret that must hold Edge's full postgres:// URL; use it as FERRUM_DB_URL_AWS. null when create_url_secret = false. |
| `url_secret_kms_key_arn` | KMS key of the URL secret (null = aws/secretsmanager). |
| `database_url_template` | Shape of the URL to store in the URL secret (placeholders in <>; percent-encode the password). |

## Usage

```hcl
module "database" {
  source                     = "../../modules/aws/rds-postgres"
  name                       = "shop-prod-edge"
  tags                       = local.labels
  vpc_id                     = "vpc-0123456789abcdef0"
  subnet_ids                 = ["subnet-0aaaaaaaaaaaaaaa1", "subnet-0aaaaaaaaaaaaaaa2"]
  allowed_security_group_ids = [module.fleet.security_group_ids.fleet]
}
```

## Brownfield

To use a database that already exists, do not use this module. Put the full URL in a secret you
own and pass its ARN as `FERRUM_DB_URL_AWS` (aws-vm-fleet: `database_url_secret_arn`).

To adopt an existing instance into management:

```hcl
import {
  to = module.database.aws_db_instance.this
  id = "shop-prod-edge" # DB instance identifier
}
import {
  to = module.database.aws_db_subnet_group.this[0]
  id = "shop-prod-edge"
}
```

Importing an instance that uses a static password will make the plan switch it to
`manage_master_user_password`. RDS then takes over the password, so update any client that
uses it.

## Destroying

`deletion_protection = true` and a final snapshot are the defaults. Destroying requires two
steps:
1. Apply with `deletion_protection = false`.
2. Destroy.

The URL secret has a 7-day recovery window.

## Cost drivers

| Item | Driver |
|---|---|
| Instance | `instance_class` × 2 with `multi_az` (default db.t4g.medium; burstable, so watch CPU credits) |
| Storage | gp3 GiB-month, up to `max_allocated_storage`; Multi-AZ doubles it |
| Backups | Free up to the provisioned storage size; beyond that, per GiB-month (retention, final snapshot) |
| Monitoring | Enhanced Monitoring is billed through CloudWatch Logs; Performance Insights (opt-in) beyond its free tier |
| Secrets Manager | Two secrets (RDS-managed master and the URL) |
