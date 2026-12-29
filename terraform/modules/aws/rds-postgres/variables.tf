variable "name" {
  description = "DB instance identifier and name prefix."
  type        = string

  validation {
    condition     = can(regex("^[a-z][a-z0-9-]{0,52}[a-z0-9]$", var.name)) && !strcontains(var.name, "--")
    error_message = "name must be 2-54 lower-case alphanumerics or '-', start with a letter, no '--', not end with '-'."
  }
}

variable "tags" {
  description = "Tags applied to every resource that supports them."
  type        = map(string)
  default     = {}
}

variable "vpc_id" {
  description = "VPC of the database."
  type        = string
}

variable "subnet_ids" {
  description = "Private subnets for a new DB subnet group (two or more AZs). Ignored when db_subnet_group_name is set."
  type        = list(string)
  default     = []
}

variable "db_subnet_group_name" {
  description = "Existing DB subnet group to use instead of creating one."
  type        = string
  default     = null
}

variable "allowed_security_group_ids" {
  description = "Security groups allowed to connect on the database port (the Edge fleet, EKS node or pod security groups)."
  type        = list(string)
  default     = []
}

variable "allowed_cidr_blocks" {
  description = "IPv4 CIDRs allowed to connect on the database port (prefer security groups)."
  type        = list(string)
  default     = []

  validation {
    condition     = alltrue([for c in var.allowed_cidr_blocks : can(cidrnetmask(c)) && !endswith(c, "/0")])
    error_message = "allowed_cidr_blocks must contain IPv4 CIDRs and no /0."
  }
}

variable "engine_version" {
  description = "PostgreSQL major (or major.minor) version. Edge documents no minimum; its CI uses 16 (catalog/products/edge.yaml)."
  type        = string
  default     = "16"

  validation {
    condition     = can(regex("^[0-9]{2}(\\.[0-9]+)?$", var.engine_version))
    error_message = "engine_version must look like 16 or 16.4."
  }
}

variable "instance_class" {
  description = "DB instance class."
  type        = string
  default     = "db.t4g.medium"
}

variable "allocated_storage" {
  description = "Initial storage in GiB."
  type        = number
  default     = 20
}

variable "max_allocated_storage" {
  description = "Storage autoscaling ceiling in GiB (0 disables autoscaling)."
  type        = number
  default     = 100
}

variable "storage_kms_key_arn" {
  description = "Optional customer-managed KMS key for storage. null uses aws/rds. Storage is encrypted either way."
  type        = string
  default     = null
}

variable "master_username" {
  description = "Master user name. The password is generated and stored by RDS in Secrets Manager (manage_master_user_password); it never enters Terraform state."
  type        = string
  default     = "ferrum_admin"

  validation {
    condition     = can(regex("^[a-z][a-z0-9_]{0,62}$", var.master_username)) && !contains(["admin", "postgres", "rdsadmin"], var.master_username)
    error_message = "master_username must be a lower-case identifier and not a reserved name."
  }
}

variable "master_user_secret_kms_key_arn" {
  description = "Optional customer-managed KMS key for the RDS-managed master user secret."
  type        = string
  default     = null
}

variable "db_name" {
  description = "Initial database created for Ferrum Edge."
  type        = string
  default     = "ferrum"

  validation {
    condition     = can(regex("^[a-z][a-z0-9_]{0,62}$", var.db_name))
    error_message = "db_name must be a lower-case identifier."
  }
}

variable "port" {
  description = "Database port."
  type        = number
  default     = 5432
}

variable "multi_az" {
  description = "Run a synchronous standby in a second AZ (doubles instance cost)."
  type        = bool
  default     = true
}

variable "deletion_protection" {
  description = "Refuse deletion of the instance. Turn off explicitly before destroying (ADR-0005: data is never deleted implicitly)."
  type        = bool
  default     = true
}

variable "skip_final_snapshot" {
  description = "Skip the final snapshot on deletion."
  type        = bool
  default     = false
}

variable "backup_retention_period" {
  description = "Days of automated backups (1-35)."
  type        = number
  default     = 7

  validation {
    condition     = var.backup_retention_period >= 1 && var.backup_retention_period <= 35
    error_message = "backup_retention_period must be between 1 and 35."
  }
}

variable "backup_window" {
  description = "Daily backup window (UTC, hh24:mi-hh24:mi); null lets RDS choose."
  type        = string
  default     = null
}

variable "maintenance_window" {
  description = "Weekly maintenance window (ddd:hh24:mi-ddd:hh24:mi); null lets RDS choose."
  type        = string
  default     = null
}

variable "performance_insights_enabled" {
  description = "Enable Performance Insights."
  type        = bool
  default     = false
}

variable "performance_insights_kms_key_arn" {
  description = "Optional KMS key for Performance Insights."
  type        = string
  default     = null
}

variable "monitoring_interval" {
  description = "Enhanced Monitoring interval in seconds (0 disables; 1, 5, 10, 15, 30, 60)."
  type        = number
  default     = 60

  validation {
    condition     = contains([0, 1, 5, 10, 15, 30, 60], var.monitoring_interval)
    error_message = "monitoring_interval must be one of 0, 1, 5, 10, 15, 30, 60."
  }
}

variable "cloudwatch_logs_exports" {
  description = "PostgreSQL logs exported to CloudWatch Logs."
  type        = list(string)
  default     = ["postgresql", "upgrade"]
}

variable "iam_database_authentication_enabled" {
  description = "Enable IAM database authentication. Ferrum Edge cannot use it (it takes a static FERRUM_DB_URL), but operators may."
  type        = bool
  default     = false
}

variable "ca_cert_identifier" {
  description = "RDS server certificate authority."
  type        = string
  default     = "rds-ca-rsa2048-g1"
}

variable "parameters" {
  description = "Extra DB parameter group parameters (name -> value). rds.force_ssl=1 is always set."
  type        = map(string)
  default     = {}
}

variable "apply_immediately" {
  description = "Apply modifications immediately instead of in the maintenance window."
  type        = bool
  default     = false
}

variable "create_url_secret" {
  description = "Create an empty Secrets Manager secret to hold Edge's full postgres:// URL (FERRUM_DB_URL_AWS). Terraform never writes its value."
  type        = bool
  default     = true
}

variable "url_secret_name" {
  description = "Name of the URL secret (default <name>/ferrum-edge/db-url)."
  type        = string
  default     = null
}

variable "url_secret_kms_key_arn" {
  description = "Optional customer-managed KMS key for the URL secret (also grant it to the Edge role via secret_kms_key_arns)."
  type        = string
  default     = null
}

variable "url_secret_recovery_window_days" {
  description = "Recovery window of the URL secret when deleted (0 forces immediate deletion)."
  type        = number
  default     = 7
}
