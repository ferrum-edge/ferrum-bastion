# Blueprint: aws-vm-fleet

Ferrum Edge on EC2 behind a Network Load Balancer, from the official release binary (sha256
verified). It can also create RDS for PostgreSQL and Route 53 alias records.

Composition:
- [`network-lookup-or-create`](../../modules/aws/network-lookup-or-create/README.md)
- [`edge-vm-fleet`](../../modules/aws/edge-vm-fleet/README.md)
- [`rds-postgres`](../../modules/aws/rds-postgres/README.md) (optional)
- [`dns`](../../modules/aws/dns/README.md) (optional)

Status: **experimental**. Validated with `tofu validate`, mocked `tofu test`, checkov and trivy;
no real-account run is recorded yet (ADR-0009, `tests/terraform/aws/REAL_CLOUD.md`).

## How Bastion uses it (render contract section 5)

`ferrum-bastion render` copies this directory to `infrastructure/blueprints/aws-vm-fleet/` and
`terraform/modules/` to `infrastructure/modules/`. The relative `../../modules/...` sources only
resolve inside that layout, so keep it when moving the files.

`bastion.auto.tfvars.json` holds the common variables (`stack_name`, `environment`, `region`,
`labels`, `ferrum_edge_image`, `ferrum_edge_version`, `ferrum_edge_binary_sha256`,
`enable_http3`) plus the stack's `infrastructure.variables`, copied verbatim.

Contract outputs:
- `gateway_endpoints`: the only one of the three the CLI reads (`verify` probes and the proxy URL).
- `database_url_secret_ref` and `ansible_inventory`: for you. Bastion does not pass them to another
  target or to Ansible; use them by hand ([Ansible](#ansible)).

Run it by hand like any root module (`tofu init`, `plan -out`, review, `apply` the plan). AWS
credentials come from the operator's normal AWS configuration. Bastion never stores them.

Every taggable resource carries `managed-by = ferrum-bastion`, `bastion-stack` and
`bastion-environment`, and `bastion-target` when `target_name` is set (Bastion always sets it):
- through provider `default_tags`, and through the launch template for ASG-launched instances,
  volumes and ENIs
- these three keys cannot be overridden through `labels`

## Operator permissions

What the identity that runs OpenTofu or Terraform needs, besides access to the state backend
([`terraform/README.md`](../../README.md#state-backend-permissions)). "Manage" means create, read,
change, tag and delete. The list follows from the resources and data sources of this blueprint and
the calls of the AWS provider. It has not been tried with a restricted identity on a real account
(ADR-0009).

| Service | Permissions | When |
|---|---|---|
| EC2 | Manage the security groups `<name>-nlb`, `<name>-fleet` and `<name>-admin` with their rules, and the launch template `<name>-*` with its versions | always |
| EC2 | `ec2:RunInstances` and `ec2:CreateTags`: Auto Scaling checks that the caller may launch from the template | always |
| EC2, reads | `ec2:DescribeSecurityGroups`, `ec2:DescribeSecurityGroupRules`, `ec2:DescribeLaunchTemplates`, `ec2:DescribeLaunchTemplateVersions`, `ec2:DescribeInstanceTypes`, `ec2:DescribeInstances`, `ec2:DescribeNetworkInterfaces` | always |
| EC2 Auto Scaling | Manage the group `<name>` and its instance refreshes | always |
| EC2 Auto Scaling | `autoscaling:PutScalingPolicy`, `autoscaling:DescribePolicies`, `autoscaling:DeletePolicy` | `cpu_target_utilization` is not null (default 65) |
| Elastic Load Balancing | Manage the load balancer, its listeners and target groups; `elasticloadbalancing:DescribeTargetHealth` | always |
| IAM | Manage the instance role, its inline policies and the instance profile; `iam:PassRole` on that role. Both names start with `<name>-edge-` (a `<name>` over 18 characters is shortened). | always |
| Systems Manager | `ssm:GetParameter` on `/aws/service/ami-amazon-linux-latest/*` | `ami_id` is null |
| EC2, reads | `ec2:DescribeVpcs`, `ec2:DescribeVpcAttribute`, `ec2:DescribeSubnets`, `ec2:DescribeRouteTables` | always: a lookup when `vpc_id` is set, otherwise part of managing the VPC |
| EC2 networking | Manage the VPC, its default security group, private subnets and route tables; `ec2:DescribeNetworkAcls` | `vpc_id` is null |
| EC2, reads | `ec2:DescribeAvailabilityZones` | `vpc_id` is null and `availability_zones` is empty |
| EC2 networking | Manage public subnets, their route table and the internet gateway | `vpc_id` is null, and `lb_internal = false` or `nat_gateway_mode` is not `none` |
| EC2 networking | Manage NAT gateways and Elastic IPs; `ec2:DescribeAddressesAttribute` | `vpc_id` is null and `nat_gateway_mode` is not `none` (default `single`) |
| EC2 networking | Manage VPC endpoints and the security group `<name>-vpc-endpoints`; `ec2:DescribePrefixLists` | `vpc_id` is null and `create_vpc_endpoints = true` (default false) |
| EC2, CloudWatch Logs, IAM | Manage the flow log, the log group `/ferrum-bastion/<name>/vpc-flow-logs` and the role `<name>-flowlogs-*` (`<name>` cut to 24 characters); `iam:PassRole` on that role | `vpc_id` is null and `flow_logs_enabled` (default true) |
| RDS and its Secrets Manager secrets | As in [`aws-rds-postgres`](../aws-rds-postgres/README.md#operator-permissions), with `<name>-edge` as the name and without the rows for `storage_kms_key_arn` and `url_secret_kms_key_arn` | `create_database = true` |
| Route 53 | `route53:GetHostedZone`, `route53:ListResourceRecordSets` and `route53:ChangeResourceRecordSets` on the zone; `route53:GetChange` | `dns_record_names` is not empty |
| Route 53 | `route53:ListHostedZones`, `route53:ListTagsForResource`: find the zone by name | `dns_record_names` is not empty and `route53_zone_id` is null |

- EC2 `Describe` actions accept only `*` as the resource.
- In an account that has never used Auto Scaling or Elastic Load Balancing, the first run also needs
  `iam:CreateServiceLinkedRole` for them; with `create_database = true`, for RDS too.
- The identity needs no permission to read a secret value. The secrets in `secret_arns` are read by
  the instance role only.
- With `ebs_kms_key_arn`, the key policy must let the service-linked role of Auto Scaling use the key.
- Not confirmed: whether Elastic Load Balancing checks further EC2 reads of the caller when it creates
  the load balancer. The AWS managed policy `ElasticLoadBalancingFullAccess` lists the candidates.

## Ports

The NLB, the target groups and Edge use the same ports: `http_port` (80) and `https_port` (443),
TCP_UDP with `enable_http3`. There is no 443 → 8443 translation: Edge advertises HTTP/3 as
`Alt-Svc: h3=":<FERRUM_PROXY_HTTPS_PORT>"` (ferrum-edge docs/http3.md:45-46), so the advertised
port must be the one clients reach. edge-cloud-init lowers `net.ipv4.ip_unprivileged_port_start`
on the hosts so the unprivileged `ferrum` user can bind 80/443. See the edge-vm-fleet README.

## Brownfield first

| You already have | Pass | The blueprint then |
|---|---|---|
| VPC and subnets | `vpc_id`, `private_subnet_ids` (and `public_subnet_ids` for an internet-facing NLB) | Looks them up; creates no network resource |
| A PostgreSQL database | `database_url_secret_arn` (a secret holding the full URL), `edge_mode = "database"` | Sets `FERRUM_DB_URL_AWS`, `FERRUM_DB_TYPE`, `FERRUM_DB_TLS_MODE` and grants read on that secret only |
| A hosted zone | `route53_zone_id` or `route53_zone_name` with `dns_record_names` | Adds alias records only |
| Nothing | `vpc_id = null` | Creates a minimal VPC; set `create_database = true` for RDS |

To **adopt** resources instead of referencing them, use `import` blocks in a file next to the
blueprint (for example `imports.tf`; addresses come from `tofu plan`):

```hcl
import {
  to = module.fleet.aws_lb.this
  id = "arn:aws:elasticloadbalancing:eu-west-1:111122223333:loadbalancer/net/shop-prod-nlb/0123456789abcdef"
}
import {
  to = module.database[0].aws_db_instance.this
  id = "shop-prod-edge"
}
import {
  to = module.network.aws_vpc.this[0]
  id = "vpc-0123456789abcdef0"
}
```

## Database bootstrap (create_database = true)

RDS creates the master credential in Secrets Manager. The blueprint creates an **empty** URL
secret and points `FERRUM_DB_URL_AWS` at it; Terraform never writes a password. The secret needs a
value before Edge can start:

1. First apply with `min_size = 0` and `desired_capacity = 0` (and `cpu_target_utilization =
   null`). This creates the network, the database, the NLB and the launch template.
2. Create a dedicated Edge database user and store its URL in the secret. The rds-postgres README
   has the exact commands. `database_url_template` shows the shape.
3. Apply again with the normal sizes. The ASG launches instances that resolve the URL at startup.

Skip step 1 and instances crash-loop: the unit restarts Edge, and the ASG replaces instances that
never become healthy until the secret has a value.

DB TLS:
- `rds.force_ssl = 1` always.
- Default `FERRUM_DB_TLS_MODE=require`: encrypted, server not verified.
- Set `database_ca_bundle_secret_arn` (a secret holding the regional RDS CA bundle PEM) to get
  `verify-full` with `FERRUM_DB_TLS_CA_CERT_SOURCE=aws://<arn>` (ferrum-edge
  docs/configuration.md:372-374).

## Ansible

`ansible_inventory = { ferrum_edge = [...] }` (plus `ferrum_dp` in dp mode). With the default
`ansible_host_attribute = "instance_id"`, the hosts are instance IDs for the
`community.aws.aws_ssm` connection plugin: no SSH and no inbound port. That plugin also needs an
S3 bucket for file transfer, which the operator provides. The list is a snapshot from the last
refresh, because the ASG replaces instances. Run `tofu refresh` (or `apply -refresh-only`) before
using it.

## Inputs and outputs

| Name | Type | Default | Description |
|---|---|---|---|
| `stack_name` | `string` | required | Stack name (metadata.name). |
| `environment` | `string` | required | Environment name. |
| `target_name` | `string` | `null` | Bastion target name as a label (lowercase letters, digits, `-`), tagged `bastion-target` with the other ownership tags. Bastion always sets it; destroy requires it. |
| `region` | `string` | required | AWS region, e.g. eu-west-1. |
| `labels` | `map(string)` | `{}` | Extra tags. managed-by, bastion-stack, bastion-environment and (with `target_name`) bastion-target are always set by the blueprint and cannot be overridden. |
| `ferrum_edge_image` | `string` | `""` | Digest-pinned Edge image (common variable). Ignored: this blueprint installs the release binary. |
| `ferrum_edge_version` | `string` | required | Ferrum Edge version, e.g. 1.0.1. |
| `ferrum_edge_binary_sha256` | `map(string)` | required | arch (x86_64, aarch64) -> sha256 of ferrum-edge-linux-<arch> (from the lockfile). |
| `enable_http3` | `bool` | `false` | Open UDP on the HTTPS port end to end (NLB TCP_UDP listener, security groups, FERRUM_ENABLE_HTTP3). |
| `name` | `string` | `null` | Resource name prefix. Default <stack_name>-<environment>. |
| `vpc_id` | `string` | `null` | Existing VPC ID. null creates a minimal VPC. |
| `private_subnet_ids` | `list(string)` | `[]` | Existing private subnets (instances, database, internal NLB). Required with vpc_id. |
| `public_subnet_ids` | `list(string)` | `[]` | Existing public subnets (internet-facing NLB). |
| `vpc_cidr_block` | `string` | `"10.42.0.0/16"` | CIDR of a created VPC. |
| `az_count` | `number` | `3` | AZs of a created VPC. |
| `availability_zones` | `list(string)` | `[]` | AZ names of a created VPC (pins the set; overrides az_count). Empty: first az_count zones by name. |
| `nat_gateway_mode` | `string` | `"single"` | Created VPC egress: single, per_az or none. |
| `create_vpc_endpoints` | `bool` | `false` | Interface endpoints for Secrets Manager, SSM and KMS in a created VPC. |
| `flow_logs_enabled` | `bool` | `true` | VPC flow logs for a created VPC. |
| `lb_internal` | `bool` | `true` | Internal NLB (default). false = internet-facing in public subnets. |
| `proxy_ingress_cidrs` | `list(string)` | required | Client CIDRs allowed to the gateway (required; use ["0.0.0.0/0"] deliberately for a public gateway). |
| `admin_ingress_cidrs` | `list(string)` | `[]` | Operator CIDRs for the admin API. Empty (default) keeps admin on loopback; use Session Manager port forwarding. |
| `health_check_mode` | `string` | `"tcp"` | tcp (default, admin on loopback) or admin-http (GET /health on 9000 from the NLB subnets). |
| `http_port` | `number` | `80` | Public HTTP port; NLB listener, target group and Edge listener use the same port (no translation). |
| `https_port` | `number` | `443` | Public HTTPS (and HTTP/3 UDP) port; NLB listener, target group and Edge listener use the same port so Alt-Svc advertises a reachable port. |
| `enable_http_listener` | `bool` | `true` | NLB TCP http_port -> Edge on the same port. |
| `enable_https_listener` | `bool` | `true` | NLB https_port -> Edge on the same port, TLS passthrough (needs frontend TLS settings in edge_env/edge_secret_env). |
| `proxy_protocol_v2` | `bool` | `false` | PROXY protocol v2 from the NLB (not with HTTP/3). |
| `instance_type` | `string` | `"c7g.large"` | EC2 instance type (arm64 Graviton by default). |
| `ami_id` | `string` | `null` | AMI ID; null = latest Amazon Linux 2023 at plan time (pin in production). |
| `min_size` | `number` | `2` | ASG minimum. |
| `max_size` | `number` | `4` | ASG maximum. |
| `desired_capacity` | `number` | `2` | ASG desired capacity when cpu_target_utilization is null. |
| `cpu_target_utilization` | `number` | `65` | Target-tracking CPU % (null disables autoscaling). |
| `root_volume_size_gb` | `number` | `20` | Root volume GiB. |
| `ebs_kms_key_arn` | `string` | `null` | Optional CMK for root volumes. |
| `edge_mode` | `string` | `"file"` | Edge mode: file, database or dp. |
| `ferrum_namespace` | `string` | `"ferrum"` | FERRUM_NAMESPACE. |
| `binary_url_base` | `string` | `null` | Release asset mirror (null = GitHub release). |
| `edge_env` | `map(string)` | `{}` | Non-secret Edge settings (documented FERRUM_* names). |
| `edge_secret_env` | `map(string)` | `{}` | Native-suffix secret references, e.g. FERRUM_ADMIN_JWT_SECRET_AWS = <secret ARN>. |
| `secret_arns` | `list(string)` | `[]` | Secrets Manager ARNs Edge may read (the database URL and CA secrets are added automatically). |
| `secret_kms_key_arns` | `list(string)` | `[]` | CMKs encrypting those secrets. |
| `resources_yaml` | `string` | `""` | File-mode resources document (no credentials; travels in user data). |
| `lock_digest` | `string` | `""` | ferrum-stack.lock digest recorded on hosts. |
| `create_database` | `bool` | `false` | Create an RDS for PostgreSQL instance and an empty URL secret (edge_mode must be database). |
| `database_url_secret_arn` | `string` | `null` | Existing Secrets Manager secret holding the full database URL (brownfield; used when create_database = false). |
| `database_type` | `string` | `"postgres"` | FERRUM_DB_TYPE set when the blueprint wires a database URL secret (postgres for created RDS). |
| `database_ca_bundle_secret_arn` | `string` | `null` | Secret holding the RDS CA bundle PEM (https://truststore.pki.rds.amazonaws.com/<region>/<region>-bundle.pem). Set -> FERRUM_DB_TLS_MODE=verify-full with FERRUM_DB_TLS_CA_CERT_SOURCE=aws://<arn>; null -> require (encrypted, server not verified). |
| `database_instance_class` | `string` | `"db.t4g.medium"` | RDS instance class. |
| `database_engine_version` | `string` | `"16"` | PostgreSQL version. |
| `database_multi_az` | `bool` | `true` | RDS Multi-AZ. |
| `database_deletion_protection` | `bool` | `true` | RDS deletion protection. |
| `database_backup_retention_period` | `number` | `7` | RDS backup retention (days). |
| `database_performance_insights_enabled` | `bool` | `false` | RDS Performance Insights. |
| `route53_zone_id` | `string` | `null` | Existing hosted zone for alias records (or use route53_zone_name). |
| `route53_zone_name` | `string` | `null` | Existing hosted zone name (looked up). |
| `dns_record_names` | `list(string)` | `[]` | Record names to alias to the NLB. Empty = no DNS records. |
| `ansible_host_attribute` | `string` | `"instance_id"` | ansible_inventory hosts: instance_id (community.aws.aws_ssm connection) or private_ip (SSH). |

| Output | Description |
|---|---|
| `gateway_endpoints` | List of {name, address, port, protocol}. address is the first DNS record when dns_record_names is set, else the NLB DNS name. |
| `database_url_secret_ref` | Provider-native reference (Secrets Manager ARN) of the secret holding Edge's full database URL; use as FERRUM_DB_URL_AWS. Never the value. null without a database. |
| `ansible_inventory` | Group -> hosts (instance IDs for the community.aws.aws_ssm connection plugin, or private IPs). Snapshot at the last refresh: the Auto Scaling group changes membership. |
| `labels` | Tags applied to every resource that supports them (provider default_tags and launch template tag specifications). |
| `lb_dns_name` | NLB DNS name. |
| `autoscaling_group_name` | Auto Scaling group (start an instance refresh here to roll the fleet). |
| `instance_role_arn` | Instance role of the fleet. |
| `security_group_ids` | fleet, admin and lb security group IDs. |
| `vpc_id` | VPC used (created or referenced). |
| `network_created` | true when the blueprint created the VPC (ownership managed). |
| `database_master_user_secret_arn` | RDS-managed master credential secret (administration only). null without a created database. |
| `database_address` | RDS endpoint hostname. null without a created database. |
| `database_url_template` | Shape of the URL to write into the URL secret. null without a created database. |
| `edge_env` | Effective non-secret Edge settings on the hosts (references only). |

## Example

`terraform.tfvars.example` is a brownfield, database-mode example with HTTP/3 off. The
equivalent stack-file fragment (Bastion sets the common variables, and `edge_mode` from
`products.edge.mode`, here `database`):

```yaml
infrastructure:
  provider: aws
  blueprint: aws-vm-fleet
  ownership: managed
  variables:
    vpc_id: vpc-0123456789abcdef0
    private_subnet_ids: [subnet-0aaaaaaaaaaaaaaa1, subnet-0aaaaaaaaaaaaaaa2]
    proxy_ingress_cidrs: [10.0.0.0/8]
    database_url_secret_arn: arn:aws:secretsmanager:eu-west-1:111122223333:secret:shop/db-url-AbCdEf
    edge_env:
      FERRUM_FRONTEND_TLS_CERT_SOURCE: aws://arn:aws:secretsmanager:eu-west-1:111122223333:secret:shop/edge-tls-AbCdEf#cert
      FERRUM_FRONTEND_TLS_KEY_SOURCE: aws://arn:aws:secretsmanager:eu-west-1:111122223333:secret:shop/edge-tls-AbCdEf#key
    edge_secret_env:
      FERRUM_ADMIN_JWT_SECRET_AWS: arn:aws:secretsmanager:eu-west-1:111122223333:secret:shop/admin-jwt-AbCdEf
    secret_arns:
      - arn:aws:secretsmanager:eu-west-1:111122223333:secret:shop/edge-tls-AbCdEf
      - arn:aws:secretsmanager:eu-west-1:111122223333:secret:shop/admin-jwt-AbCdEf
```

The TLS sources are for the HTTPS listener, which is on by default. For an HTTP-only fleet, set
`enable_https_listener: false` and leave them and their ARN out.

## Cost drivers

| Item | Default | Driver |
|---|---|---|
| EC2 | 2 × c7g.large | `instance_type`, ASG size, detailed monitoring |
| NLB | 1 | Hourly charge plus NLCUs; cross-zone data transfer |
| NAT gateway | 1 (created VPC only) | `nat_gateway_mode = per_az` multiplies it; per-GB processing |
| VPC endpoints | off | 5 interface endpoints × AZs when `create_vpc_endpoints` |
| RDS | off | `create_database`: db.t4g.medium × 2 (Multi-AZ), gp3 storage, backups |
| Flow logs | on (created VPC) | CloudWatch Logs ingestion, 365-day retention |
| Secrets Manager | per secret | URL, master, JWT and TLS secrets |
| Route 53 | records only | Alias queries to the NLB are free |
