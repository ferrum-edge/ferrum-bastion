# Azure Database for PostgreSQL Flexible Server for Ferrum Edge database mode.
#
# Private access only: VNet integration through a delegated subnet plus a private DNS zone;
# public_network_access_enabled = false. Entra ID authentication is enabled for people and
# tooling. Edge itself (FERRUM_DB_URL, upstream docs/configuration.md:241) connects with a
# postgres:// URL that carries a password; upstream documents no Entra token authentication
# for the database connection, so password authentication stays enabled for the Edge role.
#
# No password is ever written to Terraform state: the administrator password comes from an
# ephemeral random_password and is sent only through write-only arguments
# (administrator_password_wo on the server, value_wo on the Key Vault secret).

data "azurerm_client_config" "current" {}

locals {
  create_dns_zone = var.private_dns_zone_id == null
  # Flexible Server requires a zone name ending in .postgres.database.azure.com.
  dns_zone_name = "${var.name}.private.postgres.database.azure.com"
  # The delegated subnet's virtual network: strip "/subnets/<name>".
  # Key the DNS link map by static keys (not VNet IDs) so greenfield plans succeed when
  # delegated_subnet_id is not yet known at plan time.
  subnet_vnet_id = regex("^(.*)/subnets/[^/]+$", var.delegated_subnet_id)[0]
  dns_link_vnets = local.create_dns_zone ? merge(
    { delegated = local.subnet_vnet_id },
    { for i, vnet_id in var.additional_dns_link_vnet_ids : "extra-${i}" => vnet_id },
  ) : {}

  key_vault_parts = var.key_vault_id == null ? [] : split("/", var.key_vault_id)
  key_vault_name  = length(local.key_vault_parts) == 9 ? local.key_vault_parts[8] : null
  key_vault_rg    = length(local.key_vault_parts) == 9 ? local.key_vault_parts[4] : null
  key_vault_uri   = try(trimsuffix(data.azurerm_key_vault.this[0].vault_uri, "/"), null)

  admin_password_secret_name = coalesce(var.admin_password_secret_name, "${var.name}-admin-password")
  write_admin_secret         = var.password_auth_enabled && var.key_vault_id != null
  write_url_secret           = var.password_auth_enabled && var.key_vault_id != null && var.write_database_url_secret
}

data "azurerm_key_vault" "this" {
  count = var.key_vault_id == null ? 0 : 1

  name                = local.key_vault_name
  resource_group_name = local.key_vault_rg
}

ephemeral "random_password" "admin" {
  length  = 40
  special = false
}

resource "azurerm_private_dns_zone" "postgres" {
  count = local.create_dns_zone ? 1 : 0

  name                = local.dns_zone_name
  resource_group_name = var.resource_group_name
  tags                = var.tags
}

resource "azurerm_private_dns_zone_virtual_network_link" "postgres" {
  for_each = local.dns_link_vnets

  name                  = "${var.name}-${each.key}"
  private_dns_zone_name = azurerm_private_dns_zone.postgres[0].name
  resource_group_name   = var.resource_group_name
  virtual_network_id    = each.value
  registration_enabled  = false
  tags                  = var.tags
}

# AZU-0021 checks the Single Server "connection_throttling" parameter. The Flexible Server
# parameter reference (learn.microsoft.com/azure/postgresql/parameters/concepts-parameters,
# Connections and Authentication) lists no connection-throttling parameter, so there is nothing
# valid to set; the server has no public endpoint, which removes internet brute-force exposure.
#trivy:ignore:AZU-0021
resource "azurerm_postgresql_flexible_server" "this" {
  #checkov:skip=CKV_AZURE_136:Geo-redundant backup is a per-customer DR/cost choice, immutable after creation and unavailable in regions without a pair; exposed as geo_redundant_backup_enabled (local backups with 14-day PITR stay on).
  #checkov:skip=CKV2_AZURE_57:Private access uses VNet integration (delegated subnet, public_network_access_enabled = false); Flexible Server does not allow a private endpoint on a VNet-integrated server, and both give a private-only server.
  name                = var.name
  resource_group_name = var.resource_group_name
  location            = var.location
  version             = var.postgres_version
  sku_name            = var.sku_name
  storage_mb          = var.storage_mb
  auto_grow_enabled   = var.auto_grow_enabled
  zone                = var.zone
  tags                = var.tags

  delegated_subnet_id           = var.delegated_subnet_id
  private_dns_zone_id           = local.create_dns_zone ? azurerm_private_dns_zone.postgres[0].id : var.private_dns_zone_id
  public_network_access_enabled = false

  backup_retention_days        = var.backup_retention_days
  geo_redundant_backup_enabled = var.geo_redundant_backup_enabled

  authentication {
    active_directory_auth_enabled = var.entra_auth_enabled
    password_auth_enabled         = var.password_auth_enabled
    tenant_id                     = var.entra_auth_enabled ? data.azurerm_client_config.current.tenant_id : null
  }

  administrator_login               = var.password_auth_enabled ? var.administrator_login : null
  administrator_password_wo         = var.password_auth_enabled ? (local.write_admin_secret ? ephemeral.azurerm_key_vault_secret.admin_password[0].value : ephemeral.random_password.admin.result) : null
  administrator_password_wo_version = var.password_auth_enabled ? var.administrator_password_version : null

  dynamic "high_availability" {
    for_each = var.high_availability_mode == null ? [] : [var.high_availability_mode]
    content {
      mode                      = high_availability.value
      standby_availability_zone = high_availability.value == "ZoneRedundant" ? var.standby_availability_zone : null
    }
  }

  dynamic "maintenance_window" {
    for_each = var.maintenance_window == null ? [] : [var.maintenance_window]
    content {
      day_of_week  = maintenance_window.value.day_of_week
      start_hour   = maintenance_window.value.start_hour
      start_minute = maintenance_window.value.start_minute
    }
  }

  depends_on = [azurerm_private_dns_zone_virtual_network_link.postgres]

  lifecycle {
    # Azure moves the primary between zones on HA failover.
    ignore_changes = [zone, high_availability[0].standby_availability_zone]

    precondition {
      condition     = var.high_availability_mode == null || !startswith(var.sku_name, "B_")
      error_message = "High availability is not available on Burstable (B_) SKUs."
    }
    precondition {
      condition     = var.password_auth_enabled || var.entra_auth_enabled
      error_message = "At least one authentication method must be enabled."
    }
    precondition {
      condition     = !var.entra_auth_enabled || var.entra_administrator != null || var.key_vault_id != null
      error_message = "Set entra_administrator or key_vault_id: otherwise nobody can administer the server (the generated password is discarded without a vault)."
    }
    precondition {
      condition     = !var.write_database_url_secret || (var.key_vault_id != null && var.password_auth_enabled)
      error_message = "write_database_url_secret needs key_vault_id and password_auth_enabled."
    }
  }
}

resource "azurerm_postgresql_flexible_server_active_directory_administrator" "this" {
  count = var.entra_auth_enabled && var.entra_administrator != null ? 1 : 0

  server_name         = azurerm_postgresql_flexible_server.this.name
  resource_group_name = var.resource_group_name
  tenant_id           = data.azurerm_client_config.current.tenant_id
  object_id           = var.entra_administrator.object_id
  principal_name      = var.entra_administrator.principal_name
  principal_type      = var.entra_administrator.principal_type
}

# TLS is mandatory for every client (Edge uses FERRUM_DB_TLS_MODE=verify-full by default).
resource "azurerm_postgresql_flexible_server_configuration" "require_secure_transport" {
  name      = "require_secure_transport"
  server_id = azurerm_postgresql_flexible_server.this.id
  value     = "on"
}

resource "azurerm_postgresql_flexible_server_configuration" "ssl_min_protocol_version" {
  name      = "ssl_min_protocol_version"
  server_id = azurerm_postgresql_flexible_server.this.id
  value     = "TLSv1.2"
}

resource "azurerm_postgresql_flexible_server_configuration" "log_connections" {
  name      = "log_connections"
  server_id = azurerm_postgresql_flexible_server.this.id
  value     = "on"
}

resource "azurerm_postgresql_flexible_server_configuration" "log_checkpoints" {
  name      = "log_checkpoints"
  server_id = azurerm_postgresql_flexible_server.this.id
  value     = "on"
}

resource "azurerm_postgresql_flexible_server_database" "ferrum" {
  name      = var.database_name
  server_id = azurerm_postgresql_flexible_server.this.id
  charset   = "UTF8"
  collation = "en_US.utf8"
}

# Deletion protection. The lock lives in the same state as the server, so a plain destroy would
# delete the lock first and then the server. prevent_destroy stops that: every plan that would
# delete the lock (a destroy, or deletion_protection = false) fails before anything changes.
# Removing protection is a separate, deliberate step outside Terraform (blueprint README,
# "Removing deletion protection").
resource "azurerm_management_lock" "server" {
  count = var.deletion_protection ? 1 : 0

  name       = "${var.name}-do-not-delete"
  scope      = azurerm_postgresql_flexible_server.this.id
  lock_level = "CanNotDelete"
  notes      = "Ferrum Bastion deletion protection: remove it on purpose (state rm, then az lock delete) before destroying data."

  lifecycle {
    prevent_destroy = true
  }
}

# ---- Key Vault: values sent write-only, never stored in state -------------------------------
# Persist admin_password once per administrator_password_version and read it back ephemerally so
# both the PostgreSQL server and database_url secret receive the exact same password even if an
# apply fails partway and is retried.

resource "azurerm_key_vault_secret" "admin_password" {
  count = local.write_admin_secret ? 1 : 0

  name             = local.admin_password_secret_name
  key_vault_id     = var.key_vault_id
  value_wo         = ephemeral.random_password.admin.result
  value_wo_version = var.administrator_password_version
  content_type     = "text/plain; postgres administrator password for ${var.name}"
  expiration_date  = var.secret_expiration_date
  tags             = var.tags
}

ephemeral "azurerm_key_vault_secret" "admin_password" {
  count = local.write_admin_secret ? 1 : 0

  name         = azurerm_key_vault_secret.admin_password[0].name
  key_vault_id = var.key_vault_id
  version      = azurerm_key_vault_secret.admin_password[0].version

  depends_on = [azurerm_key_vault_secret.admin_password]
}

resource "azurerm_key_vault_secret" "database_url" {
  count = local.write_url_secret ? 1 : 0

  name             = var.database_url_secret_name
  key_vault_id     = var.key_vault_id
  value_wo         = "postgres://${var.administrator_login}:${ephemeral.azurerm_key_vault_secret.admin_password[0].value}@${azurerm_postgresql_flexible_server.this.fqdn}:5432/${var.database_name}"
  value_wo_version = var.administrator_password_version
  content_type     = "text/plain; FERRUM_DB_URL"
  expiration_date  = var.secret_expiration_date
  tags             = var.tags
}
