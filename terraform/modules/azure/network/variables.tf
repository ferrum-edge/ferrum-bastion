variable "name_prefix" {
  description = "Prefix for every resource this module creates (letters, digits and hyphens)."
  type        = string

  validation {
    condition     = can(regex("^[a-zA-Z0-9][a-zA-Z0-9-]{0,40}$", var.name_prefix))
    error_message = "name_prefix must be 1-41 characters of letters, digits and hyphens."
  }
}

variable "resource_group_name" {
  description = "Existing resource group that receives any network resources this module creates."
  type        = string
}

variable "location" {
  description = "Azure region (for example westeurope)."
  type        = string
}

variable "tags" {
  description = "Tags applied to every resource this module creates that supports them."
  type        = map(string)
  default     = {}
}

# ---- Brownfield inputs: set these and the module creates nothing for them. ----

variable "existing_edge_subnet_id" {
  description = "Resource ID of an existing subnet for the Edge instances. When set, no Edge subnet or NAT gateway is created. A PostgreSQL subnet created by this module goes into a new virtual network unless existing_vnet_id is set."
  type        = string
  default     = null
}

variable "existing_postgres_subnet_id" {
  description = "Resource ID of an existing subnet delegated to Microsoft.DBforPostgreSQL/flexibleServers. When set, no PostgreSQL subnet is created."
  type        = string
  default     = null
}

variable "existing_vnet_id" {
  description = "Resource ID of an existing virtual network in which missing subnets are created. Ignored for a subnet whose existing ID is given."
  type        = string
  default     = null
}

# ---- Greenfield inputs: used only for what is missing. ----

variable "vnet_address_space" {
  description = "Address space of the virtual network created when neither existing_vnet_id nor existing subnets cover the need."
  type        = list(string)
  default     = ["10.60.0.0/16"]
}

variable "edge_subnet_prefix" {
  description = "Address prefix of the Edge subnet created when existing_edge_subnet_id is null."
  type        = string
  default     = "10.60.0.0/24"
}

variable "create_edge_subnet" {
  description = "Create an Edge subnet when existing_edge_subnet_id is null. Set false for a database-only deployment."
  type        = bool
  default     = true
}

variable "create_postgres_subnet" {
  description = "Create a subnet delegated to PostgreSQL Flexible Server when existing_postgres_subnet_id is null."
  type        = bool
  default     = false
}

variable "postgres_subnet_prefix" {
  description = "Address prefix of the delegated PostgreSQL subnet created when create_postgres_subnet is true."
  type        = string
  default     = "10.60.1.0/24"
}

variable "create_nat_gateway" {
  description = "Attach a new NAT gateway to the Edge subnet this module creates, so instances without public IPs can download the release binary and reach Key Vault. Never applied to an existing subnet."
  type        = bool
  default     = true
}
