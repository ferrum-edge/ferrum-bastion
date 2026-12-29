variable "name" {
  description = "Server name (globally unique, lowercase letters, digits and hyphens, 3-63 characters)."
  type        = string

  validation {
    condition     = can(regex("^[a-z0-9][a-z0-9-]{1,61}[a-z0-9]$", var.name))
    error_message = "name must be 3-63 lowercase letters, digits or hyphens."
  }
}

variable "resource_group_name" {
  description = "Existing resource group."
  type        = string
}

variable "location" {
  description = "Azure region."
  type        = string
}

variable "tags" {
  description = "Tags applied to every resource that supports them."
  type        = map(string)
  default     = {}
}

# ---- Private access -------------------------------------------------------------------------

variable "delegated_subnet_id" {
  description = "Subnet delegated to Microsoft.DBforPostgreSQL/flexibleServers (existing or from the network module). The server gets no public endpoint."
  type        = string
}

variable "private_dns_zone_id" {
  description = "Existing private DNS zone (name ending in .postgres.database.azure.com) already linked to the VNet. Null creates <name>.private.postgres.database.azure.com and links it."
  type        = string
  default     = null
}

variable "additional_dns_link_vnet_ids" {
  description = "Other virtual networks (for example the Edge VNet if it differs) to link to a created private DNS zone so they resolve the server FQDN."
  type        = list(string)
  default     = []
}

# ---- Server ---------------------------------------------------------------------------------

variable "postgres_version" {
  description = "PostgreSQL major version (upstream CI uses 16; no minimum is documented upstream)."
  type        = string
  default     = "16"
}

variable "sku_name" {
  description = "Compute SKU. High availability needs General Purpose (GP_) or Memory Optimized (MO_)."
  type        = string
  default     = "GP_Standard_D2ds_v5"
}

variable "storage_mb" {
  description = "Storage size in MiB."
  type        = number
  default     = 32768
}

variable "auto_grow_enabled" {
  description = "Grow storage automatically."
  type        = bool
  default     = true
}

variable "zone" {
  description = "Availability zone of the primary (null lets Azure choose)."
  type        = string
  default     = null
}

variable "high_availability_mode" {
  description = "Null (no HA), ZoneRedundant or SameZone."
  type        = string
  default     = null

  validation {
    condition     = var.high_availability_mode == null || contains(["ZoneRedundant", "SameZone"], coalesce(var.high_availability_mode, "x"))
    error_message = "high_availability_mode must be null, ZoneRedundant or SameZone."
  }
}

variable "standby_availability_zone" {
  description = "Standby zone for ZoneRedundant HA (null lets Azure choose)."
  type        = string
  default     = null
}

variable "backup_retention_days" {
  description = "Point-in-time restore window in days (7-35)."
  type        = number
  default     = 14

  validation {
    condition     = var.backup_retention_days >= 7 && var.backup_retention_days <= 35
    error_message = "backup_retention_days must be between 7 and 35."
  }
}

variable "geo_redundant_backup_enabled" {
  description = "Store backups in the paired region (cannot be changed after creation)."
  type        = bool
  default     = false
}

variable "maintenance_window" {
  description = "Optional maintenance window {day_of_week (0=Sunday), start_hour, start_minute}."
  type = object({
    day_of_week  = number
    start_hour   = number
    start_minute = number
  })
  default = null
}

variable "database_name" {
  description = "Database created for Ferrum Edge."
  type        = string
  default     = "ferrum"
}

variable "deletion_protection" {
  description = "Put a CanNotDelete management lock on the server (Azure's deletion protection). The lock has prevent_destroy: once created, no plan may delete it, so turning this off later needs the out-of-band removal in the blueprint README; false only skips creating it."
  type        = bool
  default     = true
}

# ---- Authentication -------------------------------------------------------------------------

variable "entra_auth_enabled" {
  description = "Enable Microsoft Entra ID authentication (preferred for people and tooling)."
  type        = bool
  default     = true
}

variable "entra_administrator" {
  description = "Entra principal made server administrator: {object_id, principal_name, principal_type = User|Group|ServicePrincipal}."
  type = object({
    object_id      = string
    principal_name = string
    principal_type = string
  })
  default = null
}

variable "password_auth_enabled" {
  description = "Enable PostgreSQL password authentication. Ferrum Edge connects only with a URL carrying a password (no Entra token support upstream), so disabling this leaves Edge unable to connect."
  type        = bool
  default     = true
}

variable "administrator_login" {
  description = "Password administrator login name (used only when password_auth_enabled)."
  type        = string
  default     = "ferrumadmin"
}

variable "administrator_password_version" {
  description = "Bump to generate and apply a new administrator password (write-only; never stored in state)."
  type        = number
  default     = 1
}

variable "key_vault_id" {
  description = "Key Vault (RBAC model) that receives the generated administrator password and, optionally, the Edge DB URL. The identity running OpenTofu must be able to read the vault's metadata and, with password_auth_enabled, also needs 'Key Vault Secrets Officer' and network access to the vault. Null discards the generated password (administer through Entra ID)."
  type        = string
  default     = null
}

variable "admin_password_secret_name" {
  description = "Key Vault secret name for the administrator password (null = <name>-admin-password)."
  type        = string
  default     = null
}

variable "database_url_secret_name" {
  description = "Key Vault secret name that holds Edge's FERRUM_DB_URL (referenced by the fleet as edge_secrets.FERRUM_DB_URL)."
  type        = string
  default     = "ferrum-edge-db-url"
}

variable "write_database_url_secret" {
  description = "Write FERRUM_DB_URL into Key Vault using the administrator login. Convenient for evaluation; production should create a dedicated role and write the URL out of band (see README)."
  type        = bool
  default     = false
}

variable "secret_expiration_date" {
  description = "Optional RFC 3339 expiry for the Key Vault secrets this module writes. An expired FERRUM_DB_URL secret makes Edge fail at startup, so set it only with a rotation process."
  type        = string
  default     = null
}
