# Blueprint: RDS for PostgreSQL for Ferrum Edge running on an EXISTING EKS cluster (kubernetes target,
# Helm). Creates the database, its security group and parameter group, and an EMPTY Secrets Manager
# secret for Edge's full database URL. No compute, no network creation.

locals {
  name = coalesce(var.name, "${var.stack_name}-${var.environment}-edge")

  labels = merge(var.labels, {
    "managed-by"          = "ferrum-bastion"
    "bastion-stack"       = var.stack_name
    "bastion-environment" = var.environment
  }, var.target_name == null ? {} : { "bastion-target" = var.target_name })
}

# Referenced network: looks up the VPC and verifies the subnets belong to it (creates nothing).
module "network" {
  source = "../../modules/aws/network-lookup-or-create"
  count  = length(var.private_subnet_ids) > 0 ? 1 : 0

  name               = local.name
  tags               = local.labels
  vpc_id             = var.vpc_id
  private_subnet_ids = var.private_subnet_ids
}

data "aws_partition" "current" {}

module "database" {
  source = "../../modules/aws/rds-postgres"

  name                         = local.name
  tags                         = local.labels
  vpc_id                       = var.vpc_id
  subnet_ids                   = length(var.private_subnet_ids) > 0 ? module.network[0].private_subnet_ids : []
  db_subnet_group_name         = var.db_subnet_group_name
  allowed_security_group_ids   = var.allowed_security_group_ids
  allowed_cidr_blocks          = var.allowed_cidr_blocks
  engine_version               = var.engine_version
  instance_class               = var.instance_class
  allocated_storage            = var.allocated_storage
  max_allocated_storage        = var.max_allocated_storage
  multi_az                     = var.multi_az
  deletion_protection          = var.deletion_protection
  backup_retention_period      = var.backup_retention_period
  performance_insights_enabled = var.performance_insights_enabled
  storage_kms_key_arn          = var.storage_kms_key_arn
  url_secret_kms_key_arn       = var.url_secret_kms_key_arn
}

# Least-privilege policy for the IAM role that reads the URL secret on the cluster: the
# External Secrets Operator role (syncs it into the ferrum-edge-db Secret, render contract 3.4) or
# Edge's own IRSA / EKS Pod Identity role. Bastion does not create or attach the role.
data "aws_iam_policy_document" "read_url_secret" {
  statement {
    sid       = "ReadFerrumEdgeDatabaseUrl"
    actions   = ["secretsmanager:GetSecretValue"]
    resources = [module.database.database_url_secret_arn]
  }

  dynamic "statement" {
    for_each = var.url_secret_kms_key_arn != null ? [1] : []
    content {
      sid       = "DecryptViaSecretsManager"
      actions   = ["kms:Decrypt"]
      resources = [var.url_secret_kms_key_arn]
      condition {
        test     = "StringEquals"
        variable = "kms:ViaService"
        values   = ["secretsmanager.${var.region}.${data.aws_partition.current.dns_suffix}"]
      }
    }
  }
}
