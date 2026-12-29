variable "project_id" {
  description = "Project for the instance and the Secret Manager secrets."
  type        = string
}

variable "region" {
  description = "Region of the Cloud SQL instance."
  type        = string
}

variable "name" {
  description = "Cloud SQL instance name (lowercase letters, digits, hyphens; names are reserved for a week after deletion)."
  type        = string

  validation {
    condition     = can(regex("^[a-z]([a-z0-9-]{0,82}[a-z0-9])?$", var.name))
    error_message = "name must start with a letter and use lowercase letters, digits and hyphens."
  }
}

variable "labels" {
  description = "Labels (sanitized to GCP rules) for the instance and the secrets."
  type        = map(string)
  default     = {}
}

# ---- Private access -------------------------------------------------------------------------

variable "network_self_link" {
  description = "VPC that reaches the instance over its private IP."
  type        = string
}

variable "create_private_service_access" {
  description = "Allocate a range and create the Private Service Access peering (servicenetworking). Set false when the VPC already has PSA; a second connection on the same VPC conflicts."
  type        = bool
  default     = true
}

variable "psa_prefix_length" {
  description = "Prefix length of the allocated PSA range created by this module."
  type        = number
  default     = 20
}

variable "allocated_ip_range" {
  description = "Name of an existing allocated PSA range the instance must use (null lets Cloud SQL pick from the VPC's PSA ranges)."
  type        = string
  default     = null
}

# ---- Instance -------------------------------------------------------------------------------

variable "database_version" {
  description = "Cloud SQL engine version (upstream CI uses PostgreSQL 16; no minimum is documented upstream)."
  type        = string
  default     = "POSTGRES_16"
}

variable "edition" {
  description = "ENTERPRISE or ENTERPRISE_PLUS."
  type        = string
  default     = "ENTERPRISE"
}

variable "tier" {
  description = "Machine tier."
  type        = string
  default     = "db-custom-2-7680"
}

variable "availability_type" {
  description = "ZONAL, or REGIONAL for high availability (standby in another zone)."
  type        = string
  default     = "ZONAL"

  validation {
    condition     = contains(["ZONAL", "REGIONAL"], var.availability_type)
    error_message = "availability_type must be ZONAL or REGIONAL."
  }
}

variable "disk_size_gb" {
  description = "Initial disk size in GiB (auto-resize is on)."
  type        = number
  default     = 20
}

variable "encryption_key_name" {
  description = "Cloud KMS key for CMEK (null = Google-managed encryption)."
  type        = string
  default     = null
}

variable "deletion_protection" {
  description = "Both the provider-level and the Cloud SQL API deletion protection. Disable explicitly before deleting data."
  type        = bool
  default     = true
}

variable "backup_start_time" {
  description = "Daily backup window start (HH:MM, UTC)."
  type        = string
  default     = "03:00"
}

variable "retained_backups" {
  description = "Number of automated backups kept."
  type        = number
  default     = 14
}

variable "transaction_log_retention_days" {
  description = "Days of write-ahead logs kept for point-in-time recovery (1-7 for ENTERPRISE)."
  type        = number
  default     = 7
}

variable "maintenance_window" {
  description = "Optional maintenance window {day (1=Monday..7), hour (0-23)}."
  type = object({
    day  = number
    hour = number
  })
  default = null
}

variable "iam_authentication" {
  description = "Set cloudsql.iam_authentication=on so people and tools can sign in with IAM. Ferrum Edge itself cannot (no IAM/token database auth upstream) and uses the built-in user below."
  type        = bool
  default     = true
}

variable "ssl_mode" {
  description = "Cloud SQL ssl_mode. ENCRYPTED_ONLY requires TLS for every connection. TRUSTED_CLIENT_CERTIFICATE_REQUIRED adds client-certificate mTLS: issue the client certificate out of band (gcloud sql ssl client-certs create), store certificate and key in Secret Manager and give them to the fleet as FERRUM_DB_TLS_CLIENT_CERT_SOURCE / FERRUM_DB_TLS_CLIENT_KEY_SOURCE (upstream docs/configuration.md:375-378)."
  type        = string
  default     = "ENCRYPTED_ONLY"

  validation {
    condition     = contains(["ENCRYPTED_ONLY", "TRUSTED_CLIENT_CERTIFICATE_REQUIRED"], var.ssl_mode)
    error_message = "ssl_mode must be ENCRYPTED_ONLY or TRUSTED_CLIENT_CERTIFICATE_REQUIRED (unencrypted connections are not offered)."
  }
}

variable "additional_database_flags" {
  description = "Extra Cloud SQL database flags (name => value), for example cloudsql.enable_pgaudit plus pgaudit.log, or log_statement. Statement-level logging can record credential-bearing statements such as ALTER ROLE ... PASSWORD in Cloud Logging; review before enabling."
  type        = map(string)
  default     = {}

  validation {
    condition = length(setintersection(keys(var.additional_database_flags), [
      "cloudsql.iam_authentication", "log_checkpoints", "log_connections", "log_disconnections", "log_error_verbosity",
      "log_lock_waits", "log_min_duration_statement", "log_min_error_statement", "log_min_messages", "log_temp_files",
    ])) == 0
    error_message = "additional_database_flags must not override the flags this module manages."
  }
}

# ---- Edge database, user and URL secret -----------------------------------------------------

variable "database_name" {
  description = "Database created for Ferrum Edge."
  type        = string
  default     = "ferrum"
}

variable "create_edge_user" {
  description = "Create the built-in PostgreSQL user Edge connects with and write FERRUM_DB_URL and the password to Secret Manager. The password is generated ephemerally and sent only through write-only arguments: it is never in state."
  type        = bool
  default     = true
}

variable "edge_user_name" {
  description = "Built-in user for Edge."
  type        = string
  default     = "ferrum_edge"
}

variable "edge_password_version" {
  description = "Bump to rotate the Edge user's password and write a new version of both secrets (restart Edge afterwards)."
  type        = number
  default     = 1
}

variable "database_url_secret_id" {
  description = "Secret Manager secret ID that holds FERRUM_DB_URL. A second secret, <database_url_secret_id>-password, holds the Edge user's password alone."
  type        = string
  default     = "ferrum-edge-db-url"
}

variable "secret_replica_locations" {
  description = "Secret Manager user-managed replica locations for both secrets; empty uses automatic replication."
  type        = list(string)
  default     = []
}
