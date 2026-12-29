variable "project_id" {
  description = "Project that owns the network resources."
  type        = string
}

variable "region" {
  description = "Region of the subnetwork, Cloud Router and Cloud NAT."
  type        = string
}

variable "name_prefix" {
  description = "Prefix for every resource this module creates (lowercase letters, digits, hyphens)."
  type        = string

  validation {
    condition     = can(regex("^[a-z]([a-z0-9-]{0,40}[a-z0-9])?$", var.name_prefix))
    error_message = "name_prefix must start with a letter and use lowercase letters, digits and hyphens (max 42)."
  }
}

# ---- Brownfield inputs ----------------------------------------------------------------------

variable "existing_network_self_link" {
  description = "Self link (or projects/<p>/global/networks/<name>) of an existing VPC. When set, no VPC is created."
  type        = string
  default     = null
}

variable "existing_subnetwork_self_link" {
  description = "Self link of an existing subnetwork in var.region. When set, no subnetwork is created (existing_network_self_link is then required too)."
  type        = string
  default     = null

  # Here and not on the subnetwork resource, which has no instance when this input is set.
  validation {
    condition     = var.existing_subnetwork_self_link == null || var.existing_network_self_link != null
    error_message = "existing_subnetwork_self_link needs existing_network_self_link."
  }
}

# ---- Greenfield inputs ----------------------------------------------------------------------

variable "subnet_cidr" {
  description = "Primary range of the subnetwork created when existing_subnetwork_self_link is null."
  type        = string
  default     = "10.70.0.0/24"
}

variable "create_subnetwork" {
  description = "Create a subnetwork when existing_subnetwork_self_link is null. Set false for a database-only deployment (Private Service Access needs only the VPC)."
  type        = bool
  default     = true
}

variable "create_cloud_nat" {
  description = "Create a Cloud Router + Cloud NAT for egress (instances have no external IPs). null = only when this module creates the subnetwork; true also adds NAT to an existing network (skip it if the VPC already has NAT in this region)."
  type        = bool
  default     = null
}

variable "flow_log_sampling" {
  description = "VPC flow log sampling rate for a created subnetwork (0 disables flow logs)."
  type        = number
  default     = 0.5
}
