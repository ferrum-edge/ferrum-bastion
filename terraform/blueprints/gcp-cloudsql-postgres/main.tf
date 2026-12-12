# Blueprint: Cloud SQL for PostgreSQL for Ferrum Edge (experimental, ADR-0009).
# Composes terraform/modules/gcp/{network,cloudsql-postgres}; brownfield inputs win.

locals {
  instance_name = coalesce(var.instance_name, "${var.stack_name}-${var.environment}-ferrum")

  labels = merge(var.labels, {
    "managed-by"          = "ferrum-bastion"
    "bastion-stack"       = var.stack_name
    "bastion-environment" = var.environment
  }, var.target_name == null ? {} : { "bastion-target" = var.target_name })
}

# Only the VPC can be missing here: Private Service Access needs no subnetwork.
module "network" {
  source = "../../modules/gcp/network"

  project_id                 = var.project_id
  region                     = var.region
  name_prefix                = trimsuffix(substr("${var.stack_name}-${var.environment}", 0, 40), "-")
  existing_network_self_link = var.existing_network_self_link
  create_subnetwork          = false
  create_cloud_nat           = false
}

module "cloudsql" {
  source = "../../modules/gcp/cloudsql-postgres"

  project_id                    = var.project_id
  region                        = var.region
  name                          = local.instance_name
  labels                        = local.labels
  network_self_link             = module.network.network_self_link
  create_private_service_access = var.create_private_service_access
  allocated_ip_range            = var.allocated_ip_range

  database_version               = var.database_version
  tier                           = var.tier
  edition                        = var.edition
  availability_type              = var.availability_type
  disk_size_gb                   = var.disk_size_gb
  encryption_key_name            = var.encryption_key_name
  deletion_protection            = var.deletion_protection
  retained_backups               = var.retained_backups
  transaction_log_retention_days = var.transaction_log_retention_days
  iam_authentication             = var.iam_authentication
  additional_database_flags      = var.additional_database_flags
  ssl_mode                       = var.ssl_mode

  create_edge_user         = var.create_edge_user
  edge_user_name           = var.edge_user_name
  edge_password_version    = var.edge_password_version
  database_url_secret_id   = var.database_url_secret_id
  secret_replica_locations = var.secret_replica_locations
}
