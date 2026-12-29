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
  description = "GCP region. Bastion sets it from the target's region in the stack file."
  type        = string
}

variable "labels" {
  description = "Labels (sanitized to GCP rules); ownership labels are always added."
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

# ---- GCP placement ----------------------------------------------------------------------------

variable "project_id" {
  description = "Project for every resource."
  type        = string
}

variable "instance_name" {
  description = "Cloud SQL instance name (null = <stack_name>-<environment>-ferrum)."
  type        = string
  default     = null
}

# ---- Network (brownfield first) ---------------------------------------------------------------

variable "existing_network_self_link" {
  description = "Existing VPC the Edge fleet uses (null creates a VPC without subnetworks)."
  type        = string
  default     = null
}

variable "create_private_service_access" {
  description = "Create the PSA range and peering. Set false when the VPC already has Private Service Access."
  type        = bool
  default     = true
}

variable "allocated_ip_range" {
  description = "Existing PSA range name for the instance (when create_private_service_access is false)."
  type        = string
  default     = null
}

# ---- Instance ---------------------------------------------------------------------------------

variable "database_version" {
  description = "Cloud SQL engine version."
  type        = string
  default     = "POSTGRES_16"
}

variable "tier" {
  description = "Machine tier."
  type        = string
  default     = "db-custom-2-7680"
}

variable "edition" {
  description = "ENTERPRISE or ENTERPRISE_PLUS."
  type        = string
  default     = "ENTERPRISE"
}

variable "availability_type" {
  description = "ZONAL or REGIONAL (HA)."
  type        = string
  default     = "ZONAL"
}

variable "disk_size_gb" {
  description = "Initial disk size (auto-resize on)."
  type        = number
  default     = 20
}

variable "encryption_key_name" {
  description = "Cloud KMS key for CMEK (null = Google-managed)."
  type        = string
  default     = null
}

variable "deletion_protection" {
  description = "Provider and API deletion protection."
  type        = bool
  default     = true
}

variable "retained_backups" {
  description = "Automated backups kept."
  type        = number
  default     = 14
}

variable "transaction_log_retention_days" {
  description = "PITR log retention (days)."
  type        = number
  default     = 7
}

variable "iam_authentication" {
  description = "cloudsql.iam_authentication flag (people and tools; Edge uses the built-in user)."
  type        = bool
  default     = true
}

variable "ssl_mode" {
  description = "ENCRYPTED_ONLY (default) or TRUSTED_CLIENT_CERTIFICATE_REQUIRED (client certificates issued out of band; see the module)."
  type        = string
  default     = "ENCRYPTED_ONLY"
}

variable "additional_database_flags" {
  description = "Extra Cloud SQL flags (for example pgAudit). Statement logging can record credential-bearing statements; review before enabling."
  type        = map(string)
  default     = {}
}

# ---- Edge user and URL secret -----------------------------------------------------------------

variable "create_edge_user" {
  description = "Create the Edge built-in user, the FERRUM_DB_URL secret and the password secret (password write-only, never in state)."
  type        = bool
  default     = true
}

variable "edge_user_name" {
  description = "Built-in user for Edge."
  type        = string
  default     = "ferrum_edge"
}

variable "edge_password_version" {
  description = "Bump to rotate the Edge password and write a new version of both secrets."
  type        = number
  default     = 1
}

variable "database_url_secret_id" {
  description = "Secret Manager secret ID for FERRUM_DB_URL. A second secret, <database_url_secret_id>-password, holds the Edge user's password alone."
  type        = string
  default     = "ferrum-edge-db-url"
}

variable "secret_replica_locations" {
  description = "User-managed replica locations for both secrets (empty = automatic)."
  type        = list(string)
  default     = []
}
