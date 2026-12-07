output "created" {
  description = "true when this module created the VPC (ownership managed), false when it referenced an existing one."
  value       = local.create
}

output "vpc_id" {
  description = "VPC ID."
  value       = local.create ? aws_vpc.this[0].id : data.aws_vpc.existing[0].id
}

output "vpc_cidr_block" {
  description = "Primary IPv4 CIDR of the VPC."
  value       = local.create ? aws_vpc.this[0].cidr_block : data.aws_vpc.existing[0].cidr_block
}

output "private_subnet_ids" {
  description = "Private subnet IDs (instances, databases, internal load balancers)."
  value       = local.create ? aws_subnet.private[*].id : var.private_subnet_ids
}

output "private_subnet_cidrs" {
  description = "IPv4 CIDRs of the private subnets, in private_subnet_ids order."
  value       = local.create ? aws_subnet.private[*].cidr_block : [for s in var.private_subnet_ids : data.aws_subnet.private[s].cidr_block]
}

output "public_subnet_ids" {
  description = "Public subnet IDs (internet-facing load balancers). Empty when none exist or were given."
  value       = local.create ? aws_subnet.public[*].id : var.public_subnet_ids
}

output "public_subnet_cidrs" {
  description = "IPv4 CIDRs of the public subnets, in public_subnet_ids order."
  value       = local.create ? aws_subnet.public[*].cidr_block : [for s in var.public_subnet_ids : data.aws_subnet.public[s].cidr_block]
}
