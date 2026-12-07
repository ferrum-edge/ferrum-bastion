# Amazon RDS for PostgreSQL for Ferrum Edge database / cp mode.
#
# No password ever enters Terraform state:
# - The master password is generated, stored and rotated by RDS in Secrets Manager
#   (manage_master_user_password = true). Only its secret ARN is an output.
# - Edge consumes the database as ONE URL (FERRUM_DB_URL / FERRUM_DB_URL_AWS,
#   docs/configuration.md:240-251; the chart rejects Secret-backed username/password and asks for a
#   fully percent-encoded URL). This module creates an EMPTY secret for that URL; the operator (or a
#   rotation Lambda of their own) writes the value. See README.md "Assembling the URL secret".

locals {
  major_version     = split(".", var.engine_version)[0]
  create_subnet_grp = var.db_subnet_group_name == null
  subnet_group_name = local.create_subnet_grp ? aws_db_subnet_group.this[0].name : var.db_subnet_group_name
  url_secret_name   = coalesce(var.url_secret_name, "${var.name}/ferrum-edge/db-url")
}

resource "aws_db_subnet_group" "this" {
  count       = local.create_subnet_grp ? 1 : 0
  name        = var.name
  description = "Ferrum Edge database ${var.name}"
  subnet_ids  = var.subnet_ids
  tags        = var.tags

  lifecycle {
    precondition {
      condition     = length(var.subnet_ids) >= 2
      error_message = "subnet_ids needs at least two subnets in different AZs (or pass db_subnet_group_name)."
    }
  }
}

resource "aws_security_group" "db" {
  name        = "${var.name}-db"
  description = "PostgreSQL for Ferrum Edge: only from allowed security groups/CIDRs"
  vpc_id      = var.vpc_id
  tags        = merge(var.tags, { Name = "${var.name}-db" })

  lifecycle {
    create_before_destroy = true
  }
}

resource "aws_vpc_security_group_ingress_rule" "from_sg" {
  # Index by position so callers can pass security group IDs created in the same plan (for example
  # aws-vm-fleet's fleet SG) without failing for_each with unknown set elements.
  for_each = { for i, sg in var.allowed_security_group_ids : tostring(i) => sg }

  security_group_id            = aws_security_group.db.id
  description                  = "PostgreSQL from ${each.value}"
  ip_protocol                  = "tcp"
  from_port                    = var.port
  to_port                      = var.port
  referenced_security_group_id = each.value
  tags                         = var.tags
}

resource "aws_vpc_security_group_ingress_rule" "from_cidr" {
  for_each = toset(var.allowed_cidr_blocks)

  security_group_id = aws_security_group.db.id
  description       = "PostgreSQL from ${each.value}"
  ip_protocol       = "tcp"
  from_port         = var.port
  to_port           = var.port
  cidr_ipv4         = each.value
  tags              = var.tags
}

resource "aws_db_parameter_group" "this" {
  name_prefix = "${var.name}-pg${local.major_version}-"
  family      = "postgres${local.major_version}"
  description = "Ferrum Edge PostgreSQL ${local.major_version}: TLS required"
  tags        = var.tags

  parameter {
    name  = "rds.force_ssl"
    value = "1"
  }

  dynamic "parameter" {
    for_each = { for k, v in var.parameters : k => v if k != "rds.force_ssl" }
    content {
      name  = parameter.key
      value = parameter.value
    }
  }

  lifecycle {
    create_before_destroy = true
  }
}

data "aws_iam_policy_document" "monitoring_assume" {
  count = var.monitoring_interval > 0 ? 1 : 0

  statement {
    actions = ["sts:AssumeRole"]
    principals {
      type        = "Service"
      identifiers = ["monitoring.rds.amazonaws.com"]
    }
  }
}

data "aws_partition" "current" {}

resource "aws_iam_role" "monitoring" {
  count              = var.monitoring_interval > 0 ? 1 : 0
  name_prefix        = "${substr(var.name, 0, 24)}-rdsmon-"
  assume_role_policy = data.aws_iam_policy_document.monitoring_assume[0].json
  tags               = var.tags
}

resource "aws_iam_role_policy_attachment" "monitoring" {
  count      = var.monitoring_interval > 0 ? 1 : 0
  role       = aws_iam_role.monitoring[0].name
  policy_arn = "arn:${data.aws_partition.current.partition}:iam::aws:policy/service-role/AmazonRDSEnhancedMonitoringRole"
}

# AWS-0133: Performance Insights is opt-in (performance_insights_enabled); enhanced monitoring is on by default.
# AWS-0176: Edge authenticates with the password in FERRUM_DB_URL; Ferrum documents no IAM-token database
# auth, so IAM database authentication is opt-in (iam_database_authentication_enabled) for other clients.
#trivy:ignore:AWS-0133
#trivy:ignore:AWS-0176
resource "aws_db_instance" "this" {
  identifier     = var.name
  engine         = "postgres"
  engine_version = var.engine_version
  instance_class = var.instance_class
  db_name        = var.db_name
  port           = var.port

  username                      = var.master_username
  manage_master_user_password   = true
  master_user_secret_kms_key_id = var.master_user_secret_kms_key_arn

  allocated_storage     = var.allocated_storage
  max_allocated_storage = var.max_allocated_storage > 0 ? var.max_allocated_storage : null
  storage_type          = "gp3"
  storage_encrypted     = true
  kms_key_id            = var.storage_kms_key_arn

  db_subnet_group_name   = local.subnet_group_name
  vpc_security_group_ids = [aws_security_group.db.id]
  publicly_accessible    = false
  network_type           = "IPV4"
  ca_cert_identifier     = var.ca_cert_identifier
  parameter_group_name   = aws_db_parameter_group.this.name
  multi_az               = var.multi_az

  backup_retention_period   = var.backup_retention_period
  backup_window             = var.backup_window
  maintenance_window        = var.maintenance_window
  copy_tags_to_snapshot     = true
  delete_automated_backups  = false
  deletion_protection       = var.deletion_protection
  skip_final_snapshot       = var.skip_final_snapshot
  final_snapshot_identifier = var.skip_final_snapshot ? null : "${var.name}-final"

  auto_minor_version_upgrade  = true
  allow_major_version_upgrade = false
  apply_immediately           = var.apply_immediately

  # checkov:skip=CKV_AWS_161: Ferrum Edge takes a static FERRUM_DB_URL and cannot mint IAM auth tokens; IAM auth is opt-in for operators (iam_database_authentication_enabled).
  iam_database_authentication_enabled = var.iam_database_authentication_enabled
  enabled_cloudwatch_logs_exports     = var.cloudwatch_logs_exports
  # checkov:skip=CKV_AWS_353: Performance Insights is a cost option (performance_insights_enabled); Enhanced Monitoring is on by default.
  performance_insights_enabled          = var.performance_insights_enabled
  performance_insights_kms_key_id       = var.performance_insights_enabled ? var.performance_insights_kms_key_arn : null
  performance_insights_retention_period = var.performance_insights_enabled ? 7 : null
  monitoring_interval                   = var.monitoring_interval
  monitoring_role_arn                   = var.monitoring_interval > 0 ? aws_iam_role.monitoring[0].arn : null

  tags = var.tags

  lifecycle {
    precondition {
      condition     = length(var.allowed_security_group_ids) + length(var.allowed_cidr_blocks) > 0
      error_message = "Set allowed_security_group_ids (preferred) or allowed_cidr_blocks; a database nobody can reach is a misconfiguration."
    }
  }
}

# Holder for Edge's full database URL. Created EMPTY: no aws_secretsmanager_secret_version is
# managed here, so the URL (which embeds a password) never enters Terraform state.
resource "aws_secretsmanager_secret" "url" {
  count = var.create_url_secret ? 1 : 0

  name        = local.url_secret_name
  description = "Ferrum Edge FERRUM_DB_URL for ${var.name} (postgres://... full URL; written by the operator, never by Terraform)"
  # checkov:skip=CKV_AWS_149: A customer-managed key is opt-in (url_secret_kms_key_arn); the default aws/secretsmanager key encrypts at rest.
  kms_key_id = var.url_secret_kms_key_arn
  # checkov:skip=CKV2_AWS_57: The URL embeds a dedicated Edge database user whose rotation must rewrite the whole URL; Bastion ships no rotation Lambda (README.md, rotation).
  recovery_window_in_days = var.url_secret_recovery_window_days
  tags                    = var.tags
}
