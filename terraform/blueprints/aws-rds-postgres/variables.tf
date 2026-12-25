# Common variables (render contract section 5) -------------------------------------------------

variable "stack_name" {
  description = "Stack name (metadata.name)."
  type        = string

  validation {
    condition     = can(regex("^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$", var.stack_name))
    error_message = "stack_name must be a DNS label."
  }
}

variable "environment" {
  description = "Environment name."
  type        = string

  validation {
    condition     = can(regex("^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$", var.environment))
    error_message = "environment must be a DNS label."
  }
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
  description = "AWS region. Bastion sets it from the target's region in the stack file."
  type        = string
}

variable "labels" {
  description = "Extra tags (ownership tags are always set)."
  type        = map(string)
  default     = {}
}

variable "ferrum_edge_image" {
  description = "Common variable; ignored (no compute in this blueprint)."
  type        = string
  default     = ""
}

variable "ferrum_edge_version" {
  description = "Common variable; ignored."
  type        = string
  default     = ""
}

variable "ferrum_edge_binary_sha256" {
  description = "Common variable; ignored."
  type        = map(string)
  default     = {}
}

variable "enable_http3" {
  description = "Common variable; ignored."
  type        = bool
  default     = false
}

# Placement (existing network of the EKS cluster) ---------------------------------------------

variable "name" {
  description = "DB identifier (default <stack_name>-<environment>-edge)."
  type        = string
  default     = null
}

variable "vpc_id" {
  description = "Existing VPC of the EKS cluster."
  type        = string

  validation {
    condition     = can(regex("^vpc-[0-9a-f]{8,17}$", var.vpc_id))
    error_message = "vpc_id must be an existing VPC ID (this blueprint never creates networks)."
  }
}

variable "private_subnet_ids" {
  description = "Existing private subnets (two or more AZs) for the DB subnet group."
  type        = list(string)
  default     = []
}

variable "db_subnet_group_name" {
  description = "Existing DB subnet group (instead of private_subnet_ids)."
  type        = string
  default     = null
}

variable "allowed_security_group_ids" {
  description = "Security groups allowed to connect: the EKS cluster security group, node group security groups, or security groups for pods."
  type        = list(string)
  default     = []
}

variable "allowed_cidr_blocks" {
  description = "IPv4 CIDRs allowed to connect (e.g. the pod CIDR when security groups cannot be referenced)."
  type        = list(string)
  default     = []
}

# Database --------------------------------------------------------------------------------------

variable "engine_version" {
  description = "PostgreSQL version."
  type        = string
  default     = "16"
}

variable "instance_class" {
  description = "RDS instance class."
  type        = string
  default     = "db.t4g.medium"
}

variable "allocated_storage" {
  description = "Initial storage GiB."
  type        = number
  default     = 20
}

variable "max_allocated_storage" {
  description = "Storage autoscaling ceiling GiB."
  type        = number
  default     = 100
}

variable "multi_az" {
  description = "Multi-AZ standby."
  type        = bool
  default     = true
}

variable "deletion_protection" {
  description = "Deletion protection."
  type        = bool
  default     = true
}

variable "backup_retention_period" {
  description = "Backup retention days."
  type        = number
  default     = 7
}

variable "performance_insights_enabled" {
  description = "Performance Insights."
  type        = bool
  default     = false
}

variable "storage_kms_key_arn" {
  description = "Optional CMK for storage."
  type        = string
  default     = null
}

variable "url_secret_kms_key_arn" {
  description = "Optional CMK for the URL secret."
  type        = string
  default     = null
}
