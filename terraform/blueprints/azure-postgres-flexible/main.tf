# Blueprint: Azure Database for PostgreSQL Flexible Server for Ferrum Edge (experimental, ADR-0009).
# Composes terraform/modules/azure/{network,postgres-flexible}; brownfield inputs win.

locals {
  name_prefix = "${var.stack_name}-${var.environment}"
  server_name = coalesce(var.server_name, "${var.stack_name}-${var.environment}-ferrum")

  tags = merge(var.labels, {
    "managed-by"          = "ferrum-bastion"
    "bastion-stack"       = var.stack_name
    "bastion-environment" = var.environment
  }, var.target_name == null ? {} : { "bastion-target" = var.target_name })

  resource_group_name = var.create_resource_group ? azurerm_resource_group.this[0].name : var.resource_group_name
}

resource "azurerm_resource_group" "this" {
  count = var.create_resource_group ? 1 : 0

  name     = var.resource_group_name
  location = var.region
  tags     = local.tags
}

module "network" {
  source = "../../modules/azure/network"

  name_prefix                 = local.name_prefix
  resource_group_name         = local.resource_group_name
  location                    = var.region
  tags                        = local.tags
  create_edge_subnet          = false
  create_nat_gateway          = false
  create_postgres_subnet      = true
  existing_postgres_subnet_id = var.existing_postgres_subnet_id
  existing_vnet_id            = var.existing_vnet_id
  vnet_address_space          = var.vnet_address_space
  postgres_subnet_prefix      = var.postgres_subnet_prefix
}

module "postgres" {
  source = "../../modules/azure/postgres-flexible"

  name                         = local.server_name
  resource_group_name          = local.resource_group_name
  location                     = var.region
  tags                         = local.tags
  delegated_subnet_id          = module.network.postgres_subnet_id
  private_dns_zone_id          = var.private_dns_zone_id
  additional_dns_link_vnet_ids = var.additional_dns_link_vnet_ids

  postgres_version             = var.postgres_version
  sku_name                     = var.sku_name
  storage_mb                   = var.storage_mb
  zone                         = var.zone
  high_availability_mode       = var.high_availability_mode
  standby_availability_zone    = var.standby_availability_zone
  backup_retention_days        = var.backup_retention_days
  geo_redundant_backup_enabled = var.geo_redundant_backup_enabled
  deletion_protection          = var.deletion_protection

  entra_auth_enabled             = true
  entra_administrator            = var.entra_administrator
  password_auth_enabled          = var.password_auth_enabled
  administrator_login            = var.administrator_login
  administrator_password_version = var.administrator_password_version
  key_vault_id                   = var.key_vault_id
  database_url_secret_name       = var.database_url_secret_name
  write_database_url_secret      = var.write_database_url_secret
}
