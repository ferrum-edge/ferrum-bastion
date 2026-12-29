# ---------------------------------------------------------------------------------------------
# Placement and metadata
# ---------------------------------------------------------------------------------------------

variable "name_prefix" {
  description = "Name prefix of the identity, network security group, public IP, load balancer and scale set."
  type        = string

  validation {
    condition     = can(regex("^[a-zA-Z0-9][a-zA-Z0-9-]{0,40}$", var.name_prefix))
    error_message = "name_prefix must be 1-41 characters of letters, digits and hyphens."
  }
}

variable "resource_group_name" {
  description = "Existing resource group for the fleet."
  type        = string
}

variable "location" {
  description = "Azure region."
  type        = string
}

variable "tags" {
  description = "Tags applied to every resource that supports them (the blueprint passes the render-contract labels)."
  type        = map(string)
  default     = {}
}

variable "subnet_id" {
  description = "Subnet for the scale set NICs (existing or from the network module). It needs an egress path (NAT gateway, firewall or proxy) to download the release binary and reach Key Vault."
  type        = string
}

variable "stack_name" {
  description = "Bastion stack name (metadata.name); recorded on the hosts by the common cloud-init module."
  type        = string
}

variable "environment" {
  description = "Bastion environment name."
  type        = string
}

# ---------------------------------------------------------------------------------------------
# Ferrum Edge artifact and runtime
# ---------------------------------------------------------------------------------------------

variable "ferrum_edge_version" {
  description = "Ferrum Edge release version, for example 1.0.1 (catalog/products/edge.yaml)."
  type        = string

  validation {
    condition     = can(regex("^[0-9]+\\.[0-9]+\\.[0-9]+$", var.ferrum_edge_version))
    error_message = "ferrum_edge_version must look like 1.0.1."
  }
}

variable "ferrum_edge_binary_url_base" {
  description = "HTTPS directory URL of the release assets ending in /; {version} is substituted. Null uses https://github.com/ferrum-edge/ferrum-edge/releases/download/v<version>/ (catalog binaryReleaseUrl). Integrity comes from ferrum_edge_binary_sha256."
  type        = string
  default     = null
}

variable "ferrum_edge_binary_sha256" {
  description = "Release binary sha256 per architecture (keys x86_64 and aarch64), from the lockfile/catalog. Installation fails closed on mismatch."
  type        = map(string)

  validation {
    condition = alltrue([
      for k, v in var.ferrum_edge_binary_sha256 : contains(["x86_64", "aarch64"], k) && can(regex("^[0-9a-f]{64}$", v))
    ])
    error_message = "ferrum_edge_binary_sha256 keys must be x86_64/aarch64 and values 64 lowercase hex characters."
  }
}

variable "mode" {
  description = "Edge operating mode for the fleet: file, database or dp (cp is not a proxy fleet)."
  type        = string
  default     = "file"

  validation {
    condition     = contains(["file", "database", "dp"], var.mode)
    error_message = "mode must be file, database or dp."
  }
}

variable "namespace" {
  description = "Edge FERRUM_NAMESPACE."
  type        = string
  default     = "ferrum"
}

variable "resources_yaml" {
  description = "File-mode resources document (customer content; Bastion only delivers it). Empty uses the upstream chart's minimal document. It travels in custom data and state: never put credentials in it."
  type        = string
  default     = ""
}

variable "enable_http3" {
  description = "Open UDP on the HTTPS port end to end (LB rule, NSG rule) and enable FERRUM_ENABLE_HTTP3. Requires enable_https_listener and frontend TLS material."
  type        = bool
  default     = false
}

variable "edge_env" {
  description = "Additional non-secret FERRUM_* settings (documented upstream in docs/configuration.md). Secrets go in edge_secrets; listener ports and admin exposure are owned by this module's variables."
  type        = map(string)
  default     = {}

  validation {
    condition = alltrue([
      for k in keys(var.edge_env) : can(regex("^FERRUM_[A-Z0-9_]+$", k)) &&
      !can(regex("_(FILE|VAULT|AWS|AZURE|GCP)$", k)) &&
      !contains([
        "FERRUM_PROXY_HTTP_PORT", "FERRUM_PROXY_HTTPS_PORT", "FERRUM_ADMIN_BIND_ADDRESS", "FERRUM_ADMIN_ALLOWED_CIDRS",
        "FERRUM_ADMIN_JWT_SECRET", "FERRUM_CP_DP_GRPC_JWT_SECRET", "FERRUM_DB_URL", "FERRUM_BASIC_AUTH_HMAC_SECRET",
        "FERRUM_METRICS_BEARER_TOKEN", "FERRUM_MODE", "FERRUM_NAMESPACE", "FERRUM_ENABLE_HTTP3",
      ], k)
    ])
    error_message = "edge_env keys must be FERRUM_* names without secret-source suffixes, must not carry secrets, and must not set ports, admin exposure, mode, namespace or HTTP/3 (use the module variables)."
  }
}

variable "database_type" {
  description = "FERRUM_DB_TYPE in database mode."
  type        = string
  default     = "postgres"

  validation {
    condition     = contains(["postgres", "mysql", "mongodb"], var.database_type)
    error_message = "database_type must be postgres, mysql or mongodb (sqlite is single-instance only and unsuitable for a fleet)."
  }
}

variable "database_tls_mode" {
  description = "FERRUM_DB_TLS_MODE in database mode. verify-full works with Azure Database for PostgreSQL (publicly trusted server certificate, FQDN in the URL)."
  type        = string
  default     = "verify-full"
}

# ---------------------------------------------------------------------------------------------
# Secrets (Key Vault references only; values never enter Terraform)
# ---------------------------------------------------------------------------------------------

variable "key_vault_id" {
  description = "Resource ID of the Key Vault (RBAC authorization model) holding the Edge secrets. Required when edge_secrets is not empty."
  type        = string
  default     = null
}

variable "edge_secrets" {
  description = "Map of Edge base variable name (for example FERRUM_ADMIN_JWT_SECRET, FERRUM_DB_URL, FERRUM_FRONTEND_TLS_KEY_SOURCE) to a Key Vault secret name, optionally '<name>/<version>' to pin a version. By default the fleet identity is granted read on exactly these secrets (key_vault_access_scope, create_role_assignments)."
  type        = map(string)
  default     = {}

  validation {
    condition = alltrue([
      for k, v in var.edge_secrets : can(regex("^FERRUM_[A-Z0-9_]+$", k)) &&
      !can(regex("_(FILE|VAULT|AWS|AZURE|GCP)$", k)) &&
      can(regex("^[0-9A-Za-z-]{1,127}(/[0-9a-f]{32})?$", v))
    ])
    error_message = "edge_secrets keys must be base FERRUM_* names (no suffix) and values Key Vault secret names, optionally followed by /<32-hex version>."
  }
}

variable "key_vault_access_scope" {
  description = "Scope of the 'Key Vault Secrets User' role assignment: 'secret' (one assignment per declared secret, least privilege) or 'vault'."
  type        = string
  default     = "secret"

  validation {
    condition     = contains(["secret", "vault"], var.key_vault_access_scope)
    error_message = "key_vault_access_scope must be secret or vault."
  }
}

variable "key_vault_token_resource" {
  description = "Entra ID resource for Key Vault tokens (https://vault.azure.net in Azure public cloud; differs in sovereign clouds)."
  type        = string
  default     = "https://vault.azure.net"
}

variable "existing_user_assigned_identity_id" {
  description = "Use an existing user-assigned managed identity instead of creating one."
  type        = string
  default     = null
}

variable "create_role_assignments" {
  description = "Create the Key Vault role assignments for the fleet identity. Set false only if they are managed elsewhere."
  type        = bool
  default     = true
}

# ---------------------------------------------------------------------------------------------
# Compute
# ---------------------------------------------------------------------------------------------

variable "vm_sku" {
  description = "VM size. The binary architecture is detected on the host (x86_64 or aarch64); pick a matching source_image."
  type        = string
  default     = "Standard_D2s_v5"
}

variable "instance_count" {
  description = "Number of scale set instances."
  type        = number
  default     = 2
}

variable "zones" {
  description = "Availability zones for instances and the load balancer frontend. Empty for regions without zones."
  type        = list(string)
  default     = ["1", "2", "3"]
}

variable "source_image" {
  description = "Marketplace image. Default: Ubuntu 24.04 LTS Gen2 (cloud-init and python3 are required on the image)."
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
  description = "Local admin user name (SSH key only; password authentication is disabled)."
  type        = string
  default     = "ferrumadmin"
}

variable "admin_ssh_public_key" {
  description = "OpenSSH public key for the admin user. Azure requires one credential on Linux VMs; port 22 stays closed unless ssh_ingress_cidrs is set."
  type        = string
}

variable "os_disk_storage_account_type" {
  description = "OS disk type."
  type        = string
  default     = "Premium_LRS"
}

variable "os_disk_size_gb" {
  description = "OS disk size in GiB."
  type        = number
  default     = 30
}

variable "encryption_at_host_enabled" {
  description = "Encrypt temp disk and caches at the host. Requires the EncryptionAtHost feature registered on the subscription."
  type        = bool
  default     = false
}

variable "disk_encryption_set_id" {
  description = "Disk encryption set for customer-managed keys. Null uses platform-managed keys (managed disks are always encrypted at rest)."
  type        = string
  default     = null
}

variable "secure_boot_enabled" {
  description = "Trusted Launch secure boot (Gen2 image required)."
  type        = bool
  default     = true
}

variable "vtpm_enabled" {
  description = "Trusted Launch vTPM (Gen2 image required)."
  type        = bool
  default     = true
}

variable "rolling_upgrade_policy" {
  description = "Rolling upgrade policy for model changes (new Edge version, cloud-init or image)."
  type = object({
    max_batch_instance_percent              = number
    max_unhealthy_instance_percent          = number
    max_unhealthy_upgraded_instance_percent = number
    pause_time_between_batches              = string
  })
  default = {
    max_batch_instance_percent              = 34
    max_unhealthy_instance_percent          = 34
    max_unhealthy_upgraded_instance_percent = 0
    pause_time_between_batches              = "PT30S"
  }
}

variable "automatic_instance_repair" {
  description = "Replace instances the Application Health extension reports unhealthy after the grace period."
  type        = bool
  default     = true
}

variable "health_grace_period" {
  description = "ISO 8601 grace period before automatic repair acts on a new instance (binary download, secret fetch, start)."
  type        = string
  default     = "PT10M"
}

variable "health_probe" {
  description = "In-guest Application Health extension probe. It runs inside each VM against localhost, so the Edge admin API can stay on loopback. Default: GET http://localhost:9000/health (readiness)."
  type = object({
    protocol = string
    port     = number
    path     = string
  })
  default = {
    protocol = "http"
    port     = 9000
    path     = "/health"
  }
}

# ---------------------------------------------------------------------------------------------
# Network exposure
# ---------------------------------------------------------------------------------------------

variable "proxy_ingress_cidrs" {
  description = "Client CIDRs allowed to reach the proxy ports (for a public gateway, [\"0.0.0.0/0\"] — set it explicitly)."
  type        = list(string)

  validation {
    condition     = length(var.proxy_ingress_cidrs) > 0 && alltrue([for c in var.proxy_ingress_cidrs : can(cidrhost(c, 0))])
    error_message = "proxy_ingress_cidrs must be a non-empty list of CIDRs."
  }
}

variable "admin_ingress_cidrs" {
  description = "CIDRs allowed to reach the Edge admin API directly on the instances. Empty (default) keeps the admin API on loopback and denies the admin ports in the NSG."
  type        = list(string)
  default     = []

  # Prefixes shorter than /8 (IPv4) or /32 (IPv6) are refused as a guard against accidental world
  # exposure (Edge also treats /0 as no allowlist, upstream src/config/env_config.rs:6701-6711).
  # Not a security boundary: private ranges such as 10.0.0.0/8 stay usable.
  validation {
    condition     = alltrue([for c in var.admin_ingress_cidrs : can(cidrhost(c, 0)) && try(tonumber(split("/", c)[1]), -1) >= (length(regexall(":", c)) > 0 ? 32 : 8)])
    error_message = "admin_ingress_cidrs must be CIDRs with a prefix of at least /8 (IPv4) or /32 (IPv6); a /0 catch-all is refused (Edge treats /0 as no allowlist, upstream src/config/env_config.rs:6701-6711)."
  }
}

variable "admin_ports" {
  description = "Edge admin listener ports covered by the admin NSG rules (admin-http 9000, admin-https 9443 per catalog)."
  type        = list(number)
  default     = [9000, 9443]
}

variable "ssh_ingress_cidrs" {
  description = "CIDRs allowed to SSH to the instances. Empty (default) denies port 22 in the NSG."
  type        = list(string)
  default     = []

  validation {
    condition     = alltrue([for c in var.ssh_ingress_cidrs : can(cidrhost(c, 0)) && try(tonumber(split("/", c)[1]), -1) >= (length(regexall(":", c)) > 0 ? 32 : 8)])
    error_message = "ssh_ingress_cidrs must be CIDRs with a prefix of at least /8 (IPv4) or /32 (IPv6) (guard against accidental world exposure)."
  }
}

variable "http_port" {
  description = "Public HTTP port. Edge listens on this port directly (no port translation) so Alt-Svc and redirects stay correct."
  type        = number
  default     = 80
}

variable "https_port" {
  description = "Public HTTPS port (TCP, and UDP for HTTP/3). Edge listens on it directly: HTTP/3 Alt-Svc advertises FERRUM_PROXY_HTTPS_PORT, so the public and listener ports must match."
  type        = number
  default     = 443
}

variable "enable_http_listener" {
  description = "LB rule and NSG port for TCP http_port -> Edge plaintext proxy on the same port. false sets FERRUM_PROXY_HTTP_PORT=0 (listener off)."
  type        = bool
  default     = true
}

variable "enable_https_listener" {
  description = "LB rule and NSG port for TCP https_port -> Edge TLS proxy on the same port (TLS passthrough: certificates live in Edge). Requires FERRUM_FRONTEND_TLS_CERT_*/KEY_* in edge_env or edge_secrets except in dp mode. false sets FERRUM_PROXY_HTTPS_PORT=0."
  type        = bool
  default     = true
}

variable "load_balancer_type" {
  description = "public (Standard public IP frontend) or internal (private frontend in subnet_id)."
  type        = string
  default     = "public"

  validation {
    condition     = contains(["public", "internal"], var.load_balancer_type)
    error_message = "load_balancer_type must be public or internal."
  }
}

variable "internal_frontend_ip" {
  description = "Static private frontend IP for an internal load balancer (null = dynamic)."
  type        = string
  default     = null
}

variable "nsg_priority_base" {
  description = "Lowest NSG priority this module uses; the allow rules occupy base..base+30, the explicit denies base+1000 (admin) and base+1010 (SSH)."
  type        = number
  default     = 200
}
