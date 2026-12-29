# ---- Render-contract common variables (docs/architecture/render-contract.md section 5) --------

variable "stack_name" {
  description = "Bastion stack name (metadata.name), a DNS label."
  type        = string
}

variable "environment" {
  description = "Bastion environment name, a DNS label."
  type        = string
}

variable "target_name" {
  description = "Bastion target name as a label (lowercase letters, digits and '-'), tagged bastion-target with the other ownership tags. Bastion always sets it, and destroy requires it on the state it removes."
  type        = string
  default     = null

  validation {
    condition     = var.target_name == null || can(regex("^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$", var.target_name))
    error_message = "target_name must be a DNS label."
  }
}

variable "region" {
  description = "Azure location. Bastion sets it from the target's region in the stack file."
  type        = string
}

variable "labels" {
  description = "Tags for every resource that supports them; ownership tags are always added."
  type        = map(string)
  default     = {}
}

variable "ferrum_edge_image" {
  description = "Accepted for the common interface; unused by this database blueprint."
  type        = string
  default     = ""
}

variable "ferrum_edge_version" {
  description = "Accepted for the common interface; unused by this database blueprint."
  type        = string
  default     = ""
}

variable "ferrum_edge_binary_sha256" {
  description = "Accepted for the common interface; unused by this database blueprint."
  type        = map(string)
  default     = {}
}

variable "enable_http3" {
  description = "Accepted for the common interface; unused by this database blueprint."
  type        = bool
  default     = false
}

# ---- Azure placement --------------------------------------------------------------------------

variable "subscription_id" {
  description = "Subscription ID (null uses ARM_SUBSCRIPTION_ID or the Azure CLI context)."
  type        = string
  default     = null
}

variable "resource_group_name" {
  description = "Resource group (existing unless create_resource_group)."
  type        = string
}

variable "create_resource_group" {
  description = "Create resource_group_name."
  type        = bool
  default     = false
}

variable "server_name" {
  description = "Globally unique server name (null = <stack_name>-<environment>-ferrum)."
  type        = string
  default     = null
}

# ---- Network (brownfield first) ---------------------------------------------------------------

variable "existing_postgres_subnet_id" {
  description = "Existing subnet delegated to Microsoft.DBforPostgreSQL/flexibleServers; when set no network resources are created."
  type        = string
  default     = null
}

variable "existing_vnet_id" {
  description = "Existing VNet (for example the Edge fleet VNet) in which to create the delegated subnet."
  type        = string
  default     = null
}

variable "vnet_address_space" {
  description = "Address space of a created VNet."
  type        = list(string)
  default     = ["10.60.0.0/16"]
}

variable "postgres_subnet_prefix" {
  description = "Prefix of a created delegated subnet."
  type        = string
  default     = "10.60.1.0/24"
}

variable "private_dns_zone_id" {
  description = "Existing private DNS zone (*.postgres.database.azure.com) already linked to the VNets (null creates one)."
  type        = string
  default     = null
}

variable "additional_dns_link_vnet_ids" {
  description = "Other VNets (for example the Edge VNet) to link to a created private DNS zone."
  type        = list(string)
  default     = []
}

# ---- Server -----------------------------------------------------------------------------------

variable "postgres_version" {
  description = "PostgreSQL major version."
  type        = string
  default     = "16"
}

variable "sku_name" {
  description = "Compute SKU (HA needs GP_ or MO_)."
  type        = string
  default     = "GP_Standard_D2ds_v5"
}

variable "storage_mb" {
  description = "Storage in MiB."
  type        = number
  default     = 32768
}

variable "zone" {
  description = "Primary availability zone (null lets Azure choose)."
  type        = string
  default     = null
}

variable "high_availability_mode" {
  description = "null, ZoneRedundant or SameZone."
  type        = string
  default     = null
}

variable "standby_availability_zone" {
  description = "Standby zone for ZoneRedundant HA."
  type        = string
  default     = null
}

variable "backup_retention_days" {
  description = "Point-in-time restore window (7-35 days)."
  type        = number
  default     = 14
}

variable "geo_redundant_backup_enabled" {
  description = "Geo-redundant backups (immutable after creation)."
  type        = bool
  default     = false
}

variable "deletion_protection" {
  description = "CanNotDelete management lock on the server, guarded by prevent_destroy: destroy fails until the lock is removed out of band (README, \"Removing deletion protection\"). false only skips creating it."
  type        = bool
  default     = true
}

# ---- Authentication and secrets ---------------------------------------------------------------

variable "entra_administrator" {
  description = "Entra principal {object_id, principal_name, principal_type} made server administrator."
  type = object({
    object_id      = string
    principal_name = string
    principal_type = string
  })
  default = null
}

variable "password_auth_enabled" {
  description = "Password authentication (required for Ferrum Edge, which has no Entra token support upstream)."
  type        = bool
  default     = true
}

variable "administrator_login" {
  description = "Password administrator login."
  type        = string
  default     = "ferrumadmin"
}

variable "administrator_password_version" {
  description = "Bump to rotate the generated administrator password (write-only, never in state)."
  type        = number
  default     = 1
}

variable "key_vault_id" {
  description = "Key Vault (RBAC model) that receives the administrator password and optionally FERRUM_DB_URL."
  type        = string
  default     = null
}

variable "database_url_secret_name" {
  description = "Key Vault secret name for FERRUM_DB_URL."
  type        = string
  default     = "ferrum-edge-db-url"
}

variable "write_database_url_secret" {
  description = "Write FERRUM_DB_URL with the administrator login (evaluation convenience; see README)."
  type        = bool
  default     = false
}
