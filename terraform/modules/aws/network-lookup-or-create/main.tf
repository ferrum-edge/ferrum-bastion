# Brownfield first (ADR-0008): with vpc_id set this module creates nothing and only looks up the
# VPC and subnets. With vpc_id null it creates a minimal VPC: private subnets (instances, RDS),
# optional public subnets + IGW (internet-facing NLB, NAT), NAT egress, optional VPC endpoints,
# flow logs, and a locked-down default security group. It deliberately does not wrap the community
# terraform-aws-modules/vpc module: that would add an unpinned-by-digest registry dependency and
# ~200 inputs for the handful of resources needed here (see README.md, "Why not terraform-aws-modules/vpc").

locals {
  create = var.vpc_id == null
  name   = var.name

  # Explicit availability_zones pin the set; otherwise the first az_count zones (sorted by name) are used.
  az_lookup = local.create && length(var.availability_zones) == 0
  az_count  = length(var.availability_zones) > 0 ? length(var.availability_zones) : var.az_count
  azs       = !local.create ? [] : local.az_lookup ? slice(sort(data.aws_availability_zones.available[0].names), 0, local.az_count) : var.availability_zones

  cidr_prefix   = tonumber(split("/", var.cidr_block)[1])
  subnet_slots  = pow(2, 20 - local.cidr_prefix)
  create_public = local.create && var.create_public_subnets

  private_cidrs = local.create && local.subnet_slots >= local.az_count ? [for i in range(local.az_count) : cidrsubnet(var.cidr_block, 20 - local.cidr_prefix, i)] : []
  public_cidrs  = local.create_public && local.subnet_slots >= local.az_count + 8 ? [for i in range(local.az_count) : cidrsubnet(var.cidr_block, 20 - local.cidr_prefix, i + 8)] : []

  nat_count = !local.create || !local.create_public ? 0 : var.nat_gateway_mode == "single" ? 1 : var.nat_gateway_mode == "per_az" ? local.az_count : 0

  endpoint_services = ["secretsmanager", "ssm", "ssmmessages", "ec2messages", "kms"]
}

data "aws_region" "current" {}

# ---------------------------------------------------------------------------------------------
# Existing network (ownership: referenced). Lookups only.
# ---------------------------------------------------------------------------------------------

data "aws_vpc" "existing" {
  count = local.create ? 0 : 1
  id    = var.vpc_id

  lifecycle {
    precondition {
      condition     = length(var.private_subnet_ids) > 0
      error_message = "private_subnet_ids is required when vpc_id is set (Bastion never creates subnets in an existing VPC)."
    }
  }
}

data "aws_subnet" "private" {
  for_each = local.create ? toset([]) : toset(var.private_subnet_ids)
  id       = each.value

  lifecycle {
    postcondition {
      condition     = self.vpc_id == var.vpc_id
      error_message = "Subnet ${each.value} is not in VPC ${var.vpc_id}."
    }
  }
}

data "aws_subnet" "public" {
  for_each = local.create ? toset([]) : toset(var.public_subnet_ids)
  id       = each.value

  lifecycle {
    postcondition {
      condition     = self.vpc_id == var.vpc_id
      error_message = "Subnet ${each.value} is not in VPC ${var.vpc_id}."
    }
  }
}

# ---------------------------------------------------------------------------------------------
# Minimal VPC (ownership: managed). Only when vpc_id is null.
# ---------------------------------------------------------------------------------------------

# No state filter: a temporarily impaired zone must not shift the slice and force subnet replacement.
data "aws_availability_zones" "available" {
  # checkov:skip=CKV_AWS_394: Read only when availability_zones is empty; the sorted first-N slice is stable when AWS adds a zone, and availability_zones pins the set explicitly.
  count = local.az_lookup ? 1 : 0

  filter {
    name   = "opt-in-status"
    values = ["opt-in-not-required"]
  }
}

resource "aws_vpc" "this" {
  count = local.create ? 1 : 0

  cidr_block           = var.cidr_block
  enable_dns_support   = true
  enable_dns_hostnames = true

  tags = merge(var.tags, { Name = local.name })

  lifecycle {
    precondition {
      condition     = length(var.private_subnet_ids) == 0 && length(var.public_subnet_ids) == 0
      error_message = "Subnet IDs were given without vpc_id; set vpc_id to use an existing network."
    }
    precondition {
      condition     = local.create_public ? local.subnet_slots >= local.az_count + 8 : local.subnet_slots >= local.az_count
      error_message = local.create_public ? "cidr_block (${var.cidr_block}, ${local.subnet_slots} /20 slots) cannot fit ${local.az_count} public /20 subnets starting at offset 8; use a /16 or larger CIDR when create_public_subnets is true." : "cidr_block (${var.cidr_block}, ${local.subnet_slots} /20 slots) cannot fit ${local.az_count} private /20 subnets; use a larger CIDR (at least /19 for 2 AZs, /18 for 3-4 AZs, /17 for 5-6 AZs)."
    }
  }
}

# Remove every rule from the default security group so nothing can accidentally rely on it.
resource "aws_default_security_group" "this" {
  count  = local.create ? 1 : 0
  vpc_id = aws_vpc.this[0].id
  tags   = merge(var.tags, { Name = "${local.name}-default-deny" })
}

resource "aws_subnet" "private" {
  count = local.create ? local.az_count : 0

  vpc_id                  = aws_vpc.this[0].id
  cidr_block              = try(local.private_cidrs[count.index], null)
  availability_zone       = local.azs[count.index]
  map_public_ip_on_launch = false

  tags = merge(var.tags, { Name = "${local.name}-private-${local.azs[count.index]}", "bastion-subnet-tier" = "private" })
}

resource "aws_subnet" "public" {
  count = local.create_public ? local.az_count : 0

  vpc_id                  = aws_vpc.this[0].id
  cidr_block              = try(local.public_cidrs[count.index], null)
  availability_zone       = local.azs[count.index]
  map_public_ip_on_launch = false # NLB and NAT use their own addresses; instances never get public IPs

  tags = merge(var.tags, { Name = "${local.name}-public-${local.azs[count.index]}", "bastion-subnet-tier" = "public" })
}

resource "aws_internet_gateway" "this" {
  count  = local.create_public ? 1 : 0
  vpc_id = aws_vpc.this[0].id
  tags   = merge(var.tags, { Name = local.name })
}

resource "aws_route_table" "public" {
  count  = local.create_public ? 1 : 0
  vpc_id = aws_vpc.this[0].id
  tags   = merge(var.tags, { Name = "${local.name}-public" })
}

resource "aws_route" "public_internet" {
  count                  = local.create_public ? 1 : 0
  route_table_id         = aws_route_table.public[0].id
  destination_cidr_block = "0.0.0.0/0"
  gateway_id             = aws_internet_gateway.this[0].id
}

resource "aws_route_table_association" "public" {
  count          = local.create_public ? local.az_count : 0
  subnet_id      = aws_subnet.public[count.index].id
  route_table_id = aws_route_table.public[0].id
}

resource "aws_eip" "nat" {
  count  = local.nat_count
  domain = "vpc"
  tags   = merge(var.tags, { Name = "${local.name}-nat-${count.index}" })
}

resource "aws_nat_gateway" "this" {
  count         = local.nat_count
  allocation_id = aws_eip.nat[count.index].id
  subnet_id     = aws_subnet.public[count.index].id
  tags          = merge(var.tags, { Name = "${local.name}-nat-${count.index}" })

  depends_on = [aws_internet_gateway.this]
}

resource "aws_route_table" "private" {
  count  = local.create ? local.az_count : 0
  vpc_id = aws_vpc.this[0].id
  tags   = merge(var.tags, { Name = "${local.name}-private-${local.azs[count.index]}" })
}

resource "aws_route" "private_nat" {
  count                  = local.nat_count > 0 ? local.az_count : 0
  route_table_id         = aws_route_table.private[count.index].id
  destination_cidr_block = "0.0.0.0/0"
  nat_gateway_id         = aws_nat_gateway.this[local.nat_count == 1 ? 0 : count.index].id
}

resource "aws_route_table_association" "private" {
  count          = local.create ? local.az_count : 0
  subnet_id      = aws_subnet.private[count.index].id
  route_table_id = aws_route_table.private[count.index].id
}

# --- VPC endpoints (optional) ----------------------------------------------------------------

resource "aws_security_group" "endpoints" {
  count       = local.create && var.create_vpc_endpoints ? 1 : 0
  name        = "${local.name}-vpc-endpoints"
  description = "HTTPS from inside the VPC to interface endpoints"
  vpc_id      = aws_vpc.this[0].id
  tags        = merge(var.tags, { Name = "${local.name}-vpc-endpoints" })
}

resource "aws_vpc_security_group_ingress_rule" "endpoints_https" {
  count             = local.create && var.create_vpc_endpoints ? 1 : 0
  security_group_id = aws_security_group.endpoints[0].id
  description       = "HTTPS from the VPC"
  ip_protocol       = "tcp"
  from_port         = 443
  to_port           = 443
  cidr_ipv4         = var.cidr_block
  tags              = var.tags
}

resource "aws_vpc_endpoint" "interface" {
  for_each = local.create && var.create_vpc_endpoints ? toset(local.endpoint_services) : toset([])

  vpc_id              = aws_vpc.this[0].id
  service_name        = "com.amazonaws.${data.aws_region.current.region}.${each.value}"
  vpc_endpoint_type   = "Interface"
  private_dns_enabled = true
  subnet_ids          = aws_subnet.private[*].id
  security_group_ids  = [aws_security_group.endpoints[0].id]
  tags                = merge(var.tags, { Name = "${local.name}-${each.value}" })
}

resource "aws_vpc_endpoint" "s3" {
  count             = local.create && var.create_vpc_endpoints ? 1 : 0
  vpc_id            = aws_vpc.this[0].id
  service_name      = "com.amazonaws.${data.aws_region.current.region}.s3"
  vpc_endpoint_type = "Gateway"
  route_table_ids   = aws_route_table.private[*].id
  tags              = merge(var.tags, { Name = "${local.name}-s3" })
}

# --- Flow logs --------------------------------------------------------------------------------

resource "aws_cloudwatch_log_group" "flow_logs" {
  count             = local.create && var.flow_logs_enabled ? 1 : 0
  name              = "/ferrum-bastion/${local.name}/vpc-flow-logs"
  retention_in_days = var.flow_logs_retention_days
  # checkov:skip=CKV_AWS_158: CloudWatch Logs encrypts at rest with a service key by default; a CMK is opt-in through flow_logs_kms_key_arn because its key policy must grant the logs service principal.
  kms_key_id = var.flow_logs_kms_key_arn
  tags       = var.tags
}

data "aws_iam_policy_document" "flow_logs_assume" {
  count = local.create && var.flow_logs_enabled ? 1 : 0

  statement {
    actions = ["sts:AssumeRole"]
    principals {
      type        = "Service"
      identifiers = ["vpc-flow-logs.amazonaws.com"]
    }
  }
}

resource "aws_iam_role" "flow_logs" {
  count              = local.create && var.flow_logs_enabled ? 1 : 0
  name_prefix        = "${substr(local.name, 0, 24)}-flowlogs-"
  assume_role_policy = data.aws_iam_policy_document.flow_logs_assume[0].json
  tags               = var.tags
}

data "aws_iam_policy_document" "flow_logs" {
  count = local.create && var.flow_logs_enabled ? 1 : 0

  statement {
    actions   = ["logs:CreateLogStream", "logs:PutLogEvents", "logs:DescribeLogStreams"]
    resources = [aws_cloudwatch_log_group.flow_logs[0].arn, "${aws_cloudwatch_log_group.flow_logs[0].arn}:*"]
  }
}

resource "aws_iam_role_policy" "flow_logs" {
  count  = local.create && var.flow_logs_enabled ? 1 : 0
  name   = "write-flow-logs"
  role   = aws_iam_role.flow_logs[0].id
  policy = data.aws_iam_policy_document.flow_logs[0].json
}

resource "aws_flow_log" "this" {
  count                    = local.create && var.flow_logs_enabled ? 1 : 0
  vpc_id                   = aws_vpc.this[0].id
  traffic_type             = "ALL"
  log_destination_type     = "cloud-watch-logs"
  log_destination          = aws_cloudwatch_log_group.flow_logs[0].arn
  iam_role_arn             = aws_iam_role.flow_logs[0].arn
  max_aggregation_interval = 600
  tags                     = var.tags
}
