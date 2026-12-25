# =============================================================================================
# Common variables (docs/architecture/render-contract.md section 5). Written by ferrum-bastion into
# bastion.auto.tfvars.json; every blueprint accepts them.
# =============================================================================================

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
  description = "AWS region, e.g. eu-west-1. Bastion sets it from the target's region in the stack file."
  type        = string

  validation {
    condition     = can(regex("^[a-z]{2}(-[a-z]+)+-[0-9]$", var.region))
    error_message = "region must be an AWS region name such as eu-west-1."
  }
}

variable "labels" {
  description = "Extra tags. managed-by, bastion-stack and bastion-environment are always set by the blueprint and cannot be overridden."
  type        = map(string)
  default     = {}
}

variable "ferrum_edge_image" {
  description = "Digest-pinned Edge image (common variable). Ignored: this blueprint installs the release binary."
  type        = string
  default     = ""
}

variable "ferrum_edge_version" {
  description = "Ferrum Edge version, e.g. 1.0.1."
  type        = string
}

variable "ferrum_edge_binary_sha256" {
  description = "arch (x86_64, aarch64) -> sha256 of ferrum-edge-linux-<arch> (from the lockfile)."
  type        = map(string)
}

variable "enable_http3" {
  description = "Open UDP on the HTTPS port end to end (NLB TCP_UDP listener, security groups, FERRUM_ENABLE_HTTP3)."
  type        = bool
  default     = false
}

# =============================================================================================
# AWS-specific inputs (passed through from the stack file's infrastructure.variables)
# =============================================================================================

variable "name" {
  description = "Resource name prefix. Default <stack_name>-<environment>."
  type        = string
  default     = null
}

# --- Network (brownfield first) ---------------------------------------------------------------

variable "vpc_id" {
  description = "Existing VPC ID. null creates a minimal VPC."
  type        = string
  default     = null
}

variable "private_subnet_ids" {
  description = "Existing private subnets (instances, database, internal NLB). Required with vpc_id."
  type        = list(string)
  default     = []
}

variable "public_subnet_ids" {
  description = "Existing public subnets (internet-facing NLB)."
  type        = list(string)
  default     = []
}

variable "vpc_cidr_block" {
  description = "CIDR of a created VPC."
  type        = string
  default     = "10.42.0.0/16"
}

variable "az_count" {
  description = "AZs of a created VPC."
  type        = number
  default     = 3
}

variable "availability_zones" {
  description = "AZ names of a created VPC (pins the set; overrides az_count). Empty: first az_count zones by name."
  type        = list(string)
  default     = []
}

variable "nat_gateway_mode" {
  description = "Created VPC egress: single, per_az or none."
  type        = string
  default     = "single"
}

variable "create_vpc_endpoints" {
  description = "Interface endpoints for Secrets Manager, SSM and KMS in a created VPC."
  type        = bool
  default     = false
}

variable "flow_logs_enabled" {
  description = "VPC flow logs for a created VPC."
  type        = bool
  default     = true
}

# --- Exposure ---------------------------------------------------------------------------------

variable "lb_internal" {
  description = "Internal NLB (default). false = internet-facing in public subnets."
  type        = bool
  default     = true
}

variable "proxy_ingress_cidrs" {
  description = "Client CIDRs allowed to the gateway (required; use [\"0.0.0.0/0\"] deliberately for a public gateway)."
  type        = list(string)
}

variable "admin_ingress_cidrs" {
  description = "Operator CIDRs for the admin API. Empty (default) keeps admin on loopback; use Session Manager port forwarding."
  type        = list(string)
  default     = []
}

variable "health_check_mode" {
  description = "tcp (default, admin on loopback) or admin-http (GET /health on 9000 from the NLB subnets)."
  type        = string
  default     = "tcp"
}

variable "http_port" {
  description = "Public HTTP port; NLB listener, target group and Edge listener use the same port (no translation)."
  type        = number
  default     = 80
}

variable "https_port" {
  description = "Public HTTPS (and HTTP/3 UDP) port; NLB listener, target group and Edge listener use the same port so Alt-Svc advertises a reachable port."
  type        = number
  default     = 443
}

variable "enable_http_listener" {
  description = "NLB TCP http_port -> Edge on the same port."
  type        = bool
  default     = true
}

variable "enable_https_listener" {
  description = "NLB https_port -> Edge on the same port, TLS passthrough (needs frontend TLS settings in edge_env/edge_secret_env)."
  type        = bool
  default     = true
}

variable "proxy_protocol_v2" {
  description = "PROXY protocol v2 from the NLB (not with HTTP/3)."
  type        = bool
  default     = false
}

# --- Instances --------------------------------------------------------------------------------

variable "instance_type" {
  description = "EC2 instance type (arm64 Graviton by default)."
  type        = string
  default     = "c7g.large"
}

variable "ami_id" {
  description = "AMI ID; null = latest Amazon Linux 2023 at plan time (pin in production)."
  type        = string
  default     = null
}

variable "min_size" {
  description = "ASG minimum."
  type        = number
  default     = 2
}

variable "max_size" {
  description = "ASG maximum."
  type        = number
  default     = 4
}

variable "desired_capacity" {
  description = "ASG desired capacity when cpu_target_utilization is null."
  type        = number
  default     = 2
}

variable "cpu_target_utilization" {
  description = "Target-tracking CPU % (null disables autoscaling)."
  type        = number
  default     = 65
}

variable "root_volume_size_gb" {
  description = "Root volume GiB."
  type        = number
  default     = 20
}

variable "ebs_kms_key_arn" {
  description = "Optional CMK for root volumes."
  type        = string
  default     = null
}

# --- Ferrum Edge --------------------------------------------------------------------------------

variable "edge_mode" {
  description = "Edge mode: file, database or dp."
  type        = string
  default     = "file"
}

variable "ferrum_namespace" {
  description = "FERRUM_NAMESPACE."
  type        = string
  default     = "ferrum"
}

variable "binary_url_base" {
  description = "Release asset mirror (null = GitHub release)."
  type        = string
  default     = null
}

variable "edge_env" {
  description = "Non-secret Edge settings (documented FERRUM_* names)."
  type        = map(string)
  default     = {}
}

variable "edge_secret_env" {
  description = "Native-suffix secret references, e.g. FERRUM_ADMIN_JWT_SECRET_AWS = <secret ARN>."
  type        = map(string)
  default     = {}
}

variable "secret_arns" {
  description = "Secrets Manager ARNs Edge may read (the database URL and CA secrets are added automatically)."
  type        = list(string)
  default     = []
}

variable "secret_kms_key_arns" {
  description = "CMKs encrypting those secrets."
  type        = list(string)
  default     = []
}

variable "resources_yaml" {
  description = "File-mode resources document (no credentials; travels in user data)."
  type        = string
  default     = ""
}

variable "lock_digest" {
  description = "ferrum-stack.lock digest recorded on hosts."
  type        = string
  default     = ""
}

# --- Database (database mode) ----------------------------------------------------------------

variable "create_database" {
  description = "Create an RDS for PostgreSQL instance and an empty URL secret (edge_mode must be database)."
  type        = bool
  default     = false
}

variable "database_url_secret_arn" {
  description = "Existing Secrets Manager secret holding the full database URL (brownfield; used when create_database = false)."
  type        = string
  default     = null
}

variable "database_type" {
  description = "FERRUM_DB_TYPE set when the blueprint wires a database URL secret (postgres for created RDS)."
  type        = string
  default     = "postgres"
}

variable "database_ca_bundle_secret_arn" {
  description = "Secret holding the RDS CA bundle PEM (https://truststore.pki.rds.amazonaws.com/<region>/<region>-bundle.pem). Set -> FERRUM_DB_TLS_MODE=verify-full with FERRUM_DB_TLS_CA_CERT_SOURCE=aws://<arn>; null -> require (encrypted, server not verified)."
  type        = string
  default     = null
}

variable "database_instance_class" {
  description = "RDS instance class."
  type        = string
  default     = "db.t4g.medium"
}

variable "database_engine_version" {
  description = "PostgreSQL version."
  type        = string
  default     = "16"
}

variable "database_multi_az" {
  description = "RDS Multi-AZ."
  type        = bool
  default     = true
}

variable "database_deletion_protection" {
  description = "RDS deletion protection."
  type        = bool
  default     = true
}

variable "database_backup_retention_period" {
  description = "RDS backup retention (days)."
  type        = number
  default     = 7
}

variable "database_performance_insights_enabled" {
  description = "RDS Performance Insights."
  type        = bool
  default     = false
}

# --- DNS --------------------------------------------------------------------------------------

variable "route53_zone_id" {
  description = "Existing hosted zone for alias records (or use route53_zone_name)."
  type        = string
  default     = null
}

variable "route53_zone_name" {
  description = "Existing hosted zone name (looked up)."
  type        = string
  default     = null
}

variable "dns_record_names" {
  description = "Record names to alias to the NLB. Empty = no DNS records."
  type        = list(string)
  default     = []
}

# --- Outputs ----------------------------------------------------------------------------------

variable "ansible_host_attribute" {
  description = "ansible_inventory hosts: instance_id (community.aws.aws_ssm connection) or private_ip (SSH)."
  type        = string
  default     = "instance_id"

  validation {
    condition     = contains(["instance_id", "private_ip"], var.ansible_host_attribute)
    error_message = "ansible_host_attribute must be instance_id or private_ip."
  }
}
