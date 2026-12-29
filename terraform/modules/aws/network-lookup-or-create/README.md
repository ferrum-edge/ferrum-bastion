# network-lookup-or-create (AWS)

Brownfield first (ADR-0008). The module works in one of two ways:

- **`vpc_id` set** (ownership: referenced). It creates nothing. It looks up the VPC and the given
  subnets, checks that every subnet belongs to that VPC, and passes IDs and CIDRs through. It never
  adds subnets, routes, endpoints or flow logs to a network it does not own.
- **`vpc_id = null`** (ownership: managed). It creates a minimal VPC:
  - private /20 subnets in `az_count` AZs, or in the pinned `availability_zones`
  - optional public /20 subnets (from offset 8) with an internet gateway; no auto-assigned public IPs
  - NAT egress: `single`, `per_az` or `none`
  - optional interface endpoints (secretsmanager, ssm, ssmmessages, ec2messages, kms) plus an S3
    gateway endpoint
  - VPC flow logs to CloudWatch Logs, 365-day retention
  - a default security group with every rule removed

Status: **experimental** (mocked tests only; see `tests/terraform/aws/network.tftest.hcl`).

## Why not terraform-aws-modules/vpc

The community module is excellent, but here it would add:
- a registry dependency that cannot be pinned by digest the way Bastion pins every other artifact
  (ADR-0007)
- about 200 inputs, for the dozen resources a gateway VPC needs

Brownfield users bring their own VPC, which is the main path. Greenfield users who want more
should create the VPC with the community module and pass `vpc_id` and the subnet IDs here.

## Inputs and outputs

| Name | Type | Default | Description |
|---|---|---|---|
| `name` | `string` | required | Name prefix for created resources (Name tags). |
| `tags` | `map(string)` | `{}` | Tags applied to every resource that supports them (the blueprint also sets provider default_tags). |
| `vpc_id` | `string` | `null` | Existing VPC ID. When set, nothing is created: the module only looks up the VPC and the subnets below (ownership: referenced). |
| `private_subnet_ids` | `list(string)` | `[]` | Existing private subnet IDs for instances and databases (required with vpc_id). |
| `public_subnet_ids` | `list(string)` | `[]` | Existing public subnet IDs for an internet-facing load balancer (optional with vpc_id). |
| `cidr_block` | `string` | `"10.42.0.0/16"` | IPv4 CIDR of a created VPC. Private subnets take /20s from the bottom, public subnets from offset 8 (needs `/16` or larger when `create_public_subnets` is true; private-only needs at least `/19` for 2 AZs, `/18` for 3-4 AZs, `/17` for 5-6 AZs). |
| `az_count` | `number` | `3` | Number of availability zones for a created VPC. |
| `availability_zones` | `list(string)` | `[]` | Availability zone names for a created VPC (pins the set; overrides az_count). Empty: the first az_count zones that need no opt-in, sorted by name. |
| `create_public_subnets` | `bool` | `true` | Create public subnets and an internet gateway (needed for an internet-facing load balancer and NAT). |
| `nat_gateway_mode` | `string` | `"single"` | Outbound path for private subnets in a created VPC: single (one NAT gateway, cheapest), per_az (one per AZ, no cross-AZ dependency) or none (no internet egress; provide VPC endpoints and a binary mirror). |
| `create_vpc_endpoints` | `bool` | `false` | Create interface endpoints (secretsmanager, ssm, ssmmessages, ec2messages, kms) and an S3 gateway endpoint in a created VPC, so Edge secret resolution and Session Manager do not traverse NAT. |
| `flow_logs_enabled` | `bool` | `true` | Send VPC flow logs of a created VPC to CloudWatch Logs. |
| `flow_logs_retention_days` | `number` | `365` | Retention of the flow log group. |
| `flow_logs_kms_key_arn` | `string` | `null` | Optional customer-managed KMS key ARN for the flow log group (the key policy must allow CloudWatch Logs). |

| Output | Description |
|---|---|
| `created` | true when this module created the VPC (ownership managed), false when it referenced an existing one. |
| `vpc_id` | VPC ID. |
| `vpc_cidr_block` | Primary IPv4 CIDR of the VPC. |
| `private_subnet_ids` | Private subnet IDs (instances, databases, internal load balancers). |
| `private_subnet_cidrs` | IPv4 CIDRs of the private subnets, in private_subnet_ids order. |
| `public_subnet_ids` | Public subnet IDs (internet-facing load balancers). Empty when none exist or were given. |
| `public_subnet_cidrs` | IPv4 CIDRs of the public subnets, in public_subnet_ids order. |

## Usage

```hcl
# Existing network: nothing is created.
module "network" {
  source             = "../../modules/aws/network-lookup-or-create"
  name               = "shop-prod"
  vpc_id             = "vpc-0123456789abcdef0"
  private_subnet_ids = ["subnet-0aaaaaaaaaaaaaaa1", "subnet-0aaaaaaaaaaaaaaa2"]
  public_subnet_ids  = ["subnet-0bbbbbbbbbbbbbbb1", "subnet-0bbbbbbbbbbbbbbb2"]
}

# Greenfield: a minimal VPC in three pinned AZs, NAT per AZ, private endpoints.
module "network" {
  source               = "../../modules/aws/network-lookup-or-create"
  name                 = "shop-prod"
  availability_zones   = ["eu-west-1a", "eu-west-1b", "eu-west-1c"]
  nat_gateway_mode     = "per_az"
  create_vpc_endpoints = true
}
```

Without `availability_zones`, the first `az_count` zones (sorted by name, no opt-in zones) are
used, and the lookup has no state filter, so a temporarily impaired zone does not change the
plan. Pin `availability_zones` in production.

## Importing a hand-made VPC

To adopt resources rather than reference them, add `import` blocks in the root module and leave
`vpc_id = null`:

```hcl
import {
  to = module.network.aws_vpc.this[0]
  id = "vpc-0123456789abcdef0"
}
import {
  to = module.network.aws_subnet.private[0]
  id = "subnet-0aaaaaaaaaaaaaaa1"
}
```

The CIDR layout must match (`cidr_block`, a /20 per subnet, public subnets at offset 8), or the
plan will replace the subnets. Referencing (`vpc_id`) is almost always the better choice.

## Cost drivers

| Item | Driver |
|---|---|
| NAT gateways | Hourly charge per gateway (`per_az` multiplies it) plus per-GB processing |
| Interface endpoints | Hourly charge per endpoint per AZ (5 endpoints × AZs) plus per-GB processing. They pay off when NAT traffic to AWS APIs is large or when there is no NAT. |
| Flow logs | CloudWatch Logs ingestion and storage (365-day retention) |
| Public IPv4 | Each NAT gateway EIP is billed hourly |
