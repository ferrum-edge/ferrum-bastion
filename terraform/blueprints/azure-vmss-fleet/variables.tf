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
  description = "Azure location, for example westeurope. Bastion sets it from the target's region in the stack file."
  type        = string
}

variable "labels" {
  description = "Tags for every resource that supports them; the ownership tags managed-by, bastion-stack and bastion-environment are always added."
  type        = map(string)
  default     = {}
}

variable "ferrum_edge_image" {
  description = "Digest-pinned image reference. Accepted for the common interface; this VM blueprint installs the release binary instead."
  type        = string
  default     = ""
}

variable "ferrum_edge_version" {
  description = "Ferrum Edge release version, for example 1.0.1."
  type        = string
}

variable "ferrum_edge_binary_sha256" {
  description = "Release binary sha256 per architecture (x86_64, aarch64) from the lockfile."
  type        = map(string)
}

variable "enable_http3" {
  description = "Open UDP on the HTTPS port end to end (LB rule, NSG rule, FERRUM_ENABLE_HTTP3). Needs enable_https_listener and frontend TLS."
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
  description = "Resource group for the fleet. Existing unless create_resource_group is true."
  type        = string
}

variable "create_resource_group" {
  description = "Create resource_group_name (greenfield). Default false: brownfield first."
  type        = bool
  default     = false
}

variable "name_prefix" {
  description = "Resource name prefix (null = <stack_name>-<environment>)."
  type        = string
  default     = null
}

# ---- Network (brownfield first) ---------------------------------------------------------------

variable "existing_edge_subnet_id" {
  description = "Existing subnet for the instances; when set no network resources are created."
  type        = string
  default     = null
}

variable "existing_vnet_id" {
  description = "Existing VNet in which to create the Edge subnet (when existing_edge_subnet_id is null)."
  type        = string
  default     = null
}

variable "vnet_address_space" {
  description = "Address space of a created VNet."
  type        = list(string)
  default     = ["10.60.0.0/16"]
}

variable "edge_subnet_prefix" {
  description = "Prefix of a created Edge subnet."
  type        = string
  default     = "10.60.0.0/24"
}

variable "create_nat_gateway" {
  description = "Attach a NAT gateway to a created Edge subnet (egress for instances without public IPs)."
  type        = bool
  default     = true
}

# ---- Ferrum Edge ------------------------------------------------------------------------------

variable "ferrum_edge_binary_url_base" {
  description = "Release asset base URL (null = GitHub release of ferrum_edge_version); point at a mirror for air-gapped installs."
  type        = string
  default     = null
}

variable "mode" {
  description = "Edge mode: file, database or dp."
  type        = string
  default     = "file"
}

variable "namespace" {
  description = "Edge FERRUM_NAMESPACE."
  type        = string
  default     = "ferrum"
}

variable "resources_yaml" {
  description = "File-mode resources document (customer content, never credentials)."
  type        = string
  default     = ""
}

variable "edge_env" {
  description = "Additional non-secret FERRUM_* settings."
  type        = map(string)
  default     = {}
}

variable "edge_secrets" {
  description = "Edge base variable -> Key Vault secret name (optionally name/version) in key_vault_id."
  type        = map(string)
  default     = {}
}

variable "key_vault_id" {
  description = "Key Vault (RBAC model) holding the Edge secrets."
  type        = string
  default     = null
}

variable "key_vault_access_scope" {
  description = "secret (per-secret role assignments, default) or vault."
  type        = string
  default     = "secret"
}

variable "existing_user_assigned_identity_id" {
  description = "Existing user-assigned identity for the fleet (null creates one)."
  type        = string
  default     = null
}

variable "database_tls_mode" {
  description = "FERRUM_DB_TLS_MODE in database mode."
  type        = string
  default     = "verify-full"
}

# ---- Compute ----------------------------------------------------------------------------------

variable "vm_sku" {
  description = "VM size."
  type        = string
  default     = "Standard_D2s_v5"
}

variable "instance_count" {
  description = "Number of instances."
  type        = number
  default     = 2
}

variable "zones" {
  description = "Availability zones (empty for regions without zones)."
  type        = list(string)
  default     = ["1", "2", "3"]
}

variable "source_image" {
  description = "Marketplace image (Ubuntu 24.04 LTS Gen2 by default)."
  type = object({
    publisher = string
    offer     = string
    sku       = string
    version   = string
  })
  default = {
    publisher = "Canonical"
    offer     = "ubuntu-24_04-lts"
    sku       = "server"
    version   = "latest"
  }
}

variable "admin_username" {
  description = "Local admin user (SSH key only)."
  type        = string
  default     = "ferrumadmin"
}

variable "admin_ssh_public_key" {
  description = "OpenSSH public key (required by Azure for Linux VMs; port 22 stays closed by default)."
  type        = string
}

variable "os_disk_storage_account_type" {
  description = "OS disk type."
  type        = string
  default     = "Premium_LRS"
}

variable "encryption_at_host_enabled" {
  description = "Encryption at host (requires the subscription feature)."
  type        = bool
  default     = false
}

variable "disk_encryption_set_id" {
  description = "Disk encryption set for customer-managed keys (null = platform-managed keys)."
  type        = string
  default     = null
}

# ---- Exposure ---------------------------------------------------------------------------------

variable "proxy_ingress_cidrs" {
  description = "Client CIDRs allowed to the proxy ports (required; no implicit 0.0.0.0/0)."
  type        = list(string)
}

variable "admin_ingress_cidrs" {
  description = "CIDRs allowed to the Edge admin API (empty = admin on loopback, ports denied)."
  type        = list(string)
  default     = []
}

variable "ssh_ingress_cidrs" {
  description = "CIDRs allowed to SSH (empty = denied)."
  type        = list(string)
  default     = []
}

variable "http_port" {
  description = "Public HTTP port (Edge listens on it directly)."
  type        = number
  default     = 80
}

variable "https_port" {
  description = "Public HTTPS (and HTTP/3) port (Edge listens on it directly)."
  type        = number
  default     = 443
}

variable "enable_http_listener" {
  description = "LB rule and NSG port for TCP http_port -> Edge on the same port. false sets FERRUM_PROXY_HTTP_PORT=0."
  type        = bool
  default     = true
}

variable "enable_https_listener" {
  description = "LB rule and NSG port for TCP https_port -> Edge on the same port, TLS passthrough (needs frontend TLS settings in edge_env/edge_secrets except in dp mode). false sets FERRUM_PROXY_HTTPS_PORT=0."
  type        = bool
  default     = true
}

variable "load_balancer_type" {
  description = "public or internal."
  type        = string
  default     = "public"
}

variable "internal_frontend_ip" {
  description = "Static private frontend IP for an internal load balancer."
  type        = string
  default     = null
}

# ---- Optional DNS -----------------------------------------------------------------------------

variable "dns_zone_name" {
  description = "Existing Azure DNS zone for an A record (null = no record)."
  type        = string
  default     = null
}

variable "dns_zone_resource_group_name" {
  description = "Resource group of dns_zone_name."
  type        = string
  default     = null
}

variable "dns_private_zone" {
  description = "dns_zone_name is a Private DNS zone."
  type        = bool
  default     = false
}

variable "dns_record_name" {
  description = "Relative record name (for example api)."
  type        = string
  default     = null
}
