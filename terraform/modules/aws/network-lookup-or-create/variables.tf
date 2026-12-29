variable "name" {
  description = "Name prefix for created resources (Name tags)."
  type        = string

  validation {
    condition     = can(regex("^[a-z0-9][a-z0-9-]{0,47}$", var.name))
    error_message = "name must be 1-48 characters of lower-case alphanumerics and '-'."
  }
}

variable "tags" {
  description = "Tags applied to every resource that supports them (the blueprint also sets provider default_tags)."
  type        = map(string)
  default     = {}
}

# --- Brownfield: use what exists -------------------------------------------------------------

variable "vpc_id" {
  description = "Existing VPC ID. When set, nothing is created: the module only looks up the VPC and the subnets below (ownership: referenced)."
  type        = string
  default     = null

  validation {
    condition     = var.vpc_id == null || can(regex("^vpc-[0-9a-f]{8,17}$", var.vpc_id))
    error_message = "vpc_id must look like vpc-0123456789abcdef0."
  }
}

variable "private_subnet_ids" {
  description = "Existing private subnet IDs for instances and databases (required with vpc_id)."
  type        = list(string)
  default     = []

  validation {
    condition     = alltrue([for s in var.private_subnet_ids : can(regex("^subnet-[0-9a-f]{8,17}$", s))])
    error_message = "private_subnet_ids must contain subnet IDs (subnet-...)."
  }
}

variable "public_subnet_ids" {
  description = "Existing public subnet IDs for an internet-facing load balancer (optional with vpc_id)."
  type        = list(string)
  default     = []

  validation {
    condition     = alltrue([for s in var.public_subnet_ids : can(regex("^subnet-[0-9a-f]{8,17}$", s))])
    error_message = "public_subnet_ids must contain subnet IDs (subnet-...)."
  }
}

# --- Greenfield: minimal VPC, only when vpc_id is null ---------------------------------------

variable "cidr_block" {
  description = "IPv4 CIDR of a created VPC. Private subnets take /20s from the bottom, public subnets from offset 8 (needs /16 or larger when create_public_subnets is true; private-only needs at least /19 for 2 AZs, /18 for 3-4 AZs, /17 for 5-6 AZs)."
  type        = string
  default     = "10.42.0.0/16"

  validation {
    condition     = can(cidrnetmask(var.cidr_block)) && tonumber(split("/", var.cidr_block)[1]) <= 19
    error_message = "cidr_block must be a valid IPv4 CIDR of /19 or larger (and /16 or larger when create_public_subnets is true)."
  }
}

variable "az_count" {
  description = "Number of availability zones for a created VPC."
  type        = number
  default     = 3

  validation {
    condition     = var.az_count >= 2 && var.az_count <= 6
    error_message = "az_count must be between 2 and 6."
  }
}

variable "availability_zones" {
  description = "Availability zone names for a created VPC (pins the set; overrides az_count). Empty: the first az_count zones that need no opt-in, sorted by name."
  type        = list(string)
  default     = []

  validation {
    condition     = length(var.availability_zones) == 0 || (length(var.availability_zones) >= 2 && length(var.availability_zones) <= 6 && length(distinct(var.availability_zones)) == length(var.availability_zones))
    error_message = "availability_zones must be empty or 2-6 distinct zone names."
  }
}

variable "create_public_subnets" {
  description = "Create public subnets and an internet gateway (needed for an internet-facing load balancer and NAT)."
  type        = bool
  default     = true
}

variable "nat_gateway_mode" {
  description = "Outbound path for private subnets in a created VPC: single (one NAT gateway, cheapest), per_az (one per AZ, no cross-AZ dependency) or none (no internet egress; provide VPC endpoints and a binary mirror)."
  type        = string
  default     = "single"

  validation {
    condition     = contains(["single", "per_az", "none"], var.nat_gateway_mode)
    error_message = "nat_gateway_mode must be single, per_az or none."
  }
}

variable "create_vpc_endpoints" {
  description = "Create interface endpoints (secretsmanager, ssm, ssmmessages, ec2messages, kms) and an S3 gateway endpoint in a created VPC, so Edge secret resolution and Session Manager do not traverse NAT."
  type        = bool
  default     = false
}

variable "flow_logs_enabled" {
  description = "Send VPC flow logs of a created VPC to CloudWatch Logs."
  type        = bool
  default     = true
}

variable "flow_logs_retention_days" {
  description = "Retention of the flow log group."
  type        = number
  default     = 365
}

variable "flow_logs_kms_key_arn" {
  description = "Optional customer-managed KMS key ARN for the flow log group (the key policy must allow CloudWatch Logs)."
  type        = string
  default     = null
}
