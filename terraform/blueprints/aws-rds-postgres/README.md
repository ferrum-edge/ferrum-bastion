# Blueprint: aws-rds-postgres

RDS for PostgreSQL for Ferrum Edge running **elsewhere**, typically on EKS (Helm/Kubernetes
target) in an existing VPC. It creates:
- the database ([`rds-postgres`](../../modules/aws/rds-postgres/README.md))
- an empty Secrets Manager secret for the full database URL
- a least-privilege read policy document for that secret

It creates no network, no compute, and no IAM role except the one RDS Enhanced Monitoring uses.

Status: **experimental** (validated with mocked tests only; ADR-0009).

## How Bastion uses it

The render copies the blueprint and the modules (see `terraform/README.md`). The common variables
are accepted and ignored except `stack_name`, `environment`, `region` and `labels`.

Outputs:
- `database_url_secret_ref`: the URL secret ARN.
- `gateway_endpoints = []` and `ansible_inventory = {}` (no gateway or hosts here).

## Operator permissions

What the identity that runs OpenTofu or Terraform needs, besides access to the state backend
([`terraform/README.md`](../../README.md#state-backend-permissions)). "Manage" means create, read,
change, tag and delete. The list follows from the resources and data sources of this blueprint and
the calls of the AWS provider. It has not been tried with a restricted identity on a real account
(ADR-0009).

| Service | Permissions | When |
|---|---|---|
| EC2 | Manage the security group `<name>-db` and its rules. Reads: `ec2:DescribeSecurityGroups`, `ec2:DescribeSecurityGroupRules`, `ec2:DescribeNetworkInterfaces`. | always |
| EC2, reads | `ec2:DescribeVpcs`, `ec2:DescribeVpcAttribute`, `ec2:DescribeSubnets`, `ec2:DescribeRouteTables` | `private_subnet_ids` is not empty |
| RDS | Manage the instance `<name>`, its final snapshot `<name>-final` and the parameter group `<name>-pg*` | always |
| RDS | Manage the DB subnet group `<name>` | `db_subnet_group_name` is null |
| IAM | Manage the Enhanced Monitoring role (`<name>-rdsmon-*`, `<name>` cut to 24 characters) and its attachment of `AmazonRDSEnhancedMonitoringRole`; `iam:PassRole` on that role | always |
| Secrets Manager | Manage the URL secret `<name>/ferrum-edge/db-url`, but not its value | always |
| Secrets Manager, KMS | `secretsmanager:CreateSecret`, `secretsmanager:TagResource` and `kms:DescribeKey` for the master secret, which RDS creates on behalf of the caller | always |
| KMS | `kms:CreateGrant` and `kms:DescribeKey` on the storage key, limited with `kms:ViaService` to `rds.<region>.amazonaws.com` | `storage_kms_key_arn` is set |
| KMS | `kms:GenerateDataKey` and `kms:Decrypt` on the key of the URL secret, limited with `kms:ViaService` to `secretsmanager.<region>.amazonaws.com` | `url_secret_kms_key_arn` is set |

- EC2 `Describe` actions accept only `*` as the resource.
- In an account that has never used RDS, the first run also needs `iam:CreateServiceLinkedRole` for it.
- The identity needs no permission to read a secret value.
- Not confirmed: whether RDS checks further EC2 reads of the caller when it creates the instance. The
  AWS managed policy `AmazonRDSFullAccess` lists the candidates.

The person who does the [bootstrap](#bootstrap) needs other permissions:

| Permissions | When |
|---|---|
| `secretsmanager:GetSecretValue` on the master secret, `secretsmanager:PutSecretValue` on the URL secret | always |
| `kms:GenerateDataKey` on the key of the URL secret; `kms:Decrypt` as well to replace a value later | `url_secret_kms_key_arn` is set |

## Wiring the URL into the chart on EKS

The ferrum-gateway chart reserves `FERRUM_DB_URL`, `FERRUM_ADMIN_JWT_SECRET` and
`FERRUM_CP_DP_GRPC_JWT_SECRET`, with every `_AWS`/`_VAULT`/`_AZURE`/`_GCP`/`_FILE` suffix, in
`env`/`extraEnv` (chart `values.yaml:442-449`). So `FERRUM_DB_URL_AWS` cannot be set through the
chart. Use one of:

1. **External Secrets Operator** (recommended):
   - An `ExternalSecret` reads `database_url_secret_ref` and writes a Kubernetes Secret with key
     `url`.
   - The chart uses `database.existingSecret: {name: <secret>, urlKey: url}`.
   - Attach `url_secret_read_policy_json` to the ESO role (IRSA or Pod Identity).
2. `secretFileMounts` with the Secrets Store CSI driver (AWS provider), as `_FILE` resolution.

Bastion's `ExternalSecret` rendering is owned by the Kubernetes target, not this blueprint.

## Brownfield

- `vpc_id` is required. Subnets come from `private_subnet_ids` or an existing
  `db_subnet_group_name`.
- Allow the EKS cluster, node or pod security groups with `allowed_security_group_ids`, or use
  pod CIDRs with `allowed_cidr_blocks`.
- To adopt an existing instance:

```hcl
import {
  to = module.database.aws_db_instance.this
  id = "shop-prod-edge"
}
```

## Bootstrap

Same as the module: create a dedicated Edge user with the RDS-managed master credential
(`database_master_user_secret_arn`), then `put-secret-value` the full URL into
`database_url_secret_ref`. Do this before the Edge pods start. The rds-postgres README has the
commands.

## Inputs and outputs

| Name | Type | Default | Description |
|---|---|---|---|
| `stack_name` | `string` | required | Stack name (metadata.name). |
| `environment` | `string` | required | Environment name. |
| `target_name` | `string` | `null` | Bastion target name as a label (lowercase letters, digits, `-`), tagged `bastion-target` with the other ownership tags. Bastion always sets it; destroy requires it. |
| `region` | `string` | required | AWS region. |
| `labels` | `map(string)` | `{}` | Extra tags (ownership tags are always set). |
| `ferrum_edge_image` | `string` | `""` | Common variable; ignored (no compute in this blueprint). |
| `ferrum_edge_version` | `string` | `""` | Common variable; ignored. |
| `ferrum_edge_binary_sha256` | `map(string)` | `{}` | Common variable; ignored. |
| `enable_http3` | `bool` | `false` | Common variable; ignored. |
| `name` | `string` | `null` | DB identifier (default <stack_name>-<environment>-edge). |
| `vpc_id` | `string` | required | Existing VPC of the EKS cluster. |
| `private_subnet_ids` | `list(string)` | `[]` | Existing private subnets (two or more AZs) for the DB subnet group. |
| `db_subnet_group_name` | `string` | `null` | Existing DB subnet group (instead of private_subnet_ids). |
| `allowed_security_group_ids` | `list(string)` | `[]` | Security groups allowed to connect: the EKS cluster security group, node group security groups, or security groups for pods. |
| `allowed_cidr_blocks` | `list(string)` | `[]` | IPv4 CIDRs allowed to connect (e.g. the pod CIDR when security groups cannot be referenced). |
| `engine_version` | `string` | `"16"` | PostgreSQL version. |
| `instance_class` | `string` | `"db.t4g.medium"` | RDS instance class. |
| `allocated_storage` | `number` | `20` | Initial storage GiB. |
| `max_allocated_storage` | `number` | `100` | Storage autoscaling ceiling GiB. |
| `multi_az` | `bool` | `true` | Multi-AZ standby. |
| `deletion_protection` | `bool` | `true` | Deletion protection. |
| `backup_retention_period` | `number` | `7` | Backup retention days. |
| `performance_insights_enabled` | `bool` | `false` | Performance Insights. |
| `storage_kms_key_arn` | `string` | `null` | Optional CMK for storage. |
| `url_secret_kms_key_arn` | `string` | `null` | Optional CMK for the URL secret. |

| Output | Description |
|---|---|
| `gateway_endpoints` | Not applicable (no gateway in this blueprint); always empty. |
| `database_url_secret_ref` | Secrets Manager ARN of the secret that must hold Edge's full database URL (reference, never the value). |
| `ansible_inventory` | Not applicable (no hosts); always empty. |
| `labels` | Tags applied to every resource that supports them. |
| `database_address` | RDS endpoint hostname. |
| `database_port` | Database port. |
| `database_name` | Database name. |
| `database_master_user_secret_arn` | RDS-managed master credential secret (administration only). |
| `database_security_group_id` | Security group of the database. |
| `database_url_template` | Shape of the URL to write into the URL secret. |
| `url_secret_read_policy_json` | Least-privilege IAM policy for the role that reads the URL secret (External Secrets Operator or Edge's IRSA/Pod Identity role). |

## Cost drivers

| Item | Default | Driver |
|---|---|---|
| RDS instance | db.t4g.medium, Multi-AZ | `instance_class`, `multi_az` (doubles it) |
| Storage | 20 GiB gp3, autoscaling to 100 | `allocated_storage`, `max_allocated_storage`, Multi-AZ |
| Backups | 7 days | Beyond the free allowance (equal to the provisioned storage) |
| Enhanced Monitoring | 60 s | CloudWatch Logs ingestion |
| Secrets Manager | 2 secrets | RDS-managed master and the URL secret |
