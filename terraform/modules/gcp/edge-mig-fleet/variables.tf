# ---------------------------------------------------------------------------------------------
# Placement and metadata
# ---------------------------------------------------------------------------------------------

variable "project_id" {
  description = "Project for the fleet."
  type        = string
}

variable "region" {
  description = "Region of the regional MIG and the regional passthrough Network Load Balancer."
  type        = string
}

variable "name_prefix" {
  description = "Prefix for every resource this module creates (lowercase letters, digits, hyphens)."
  type        = string

  validation {
    condition     = can(regex("^[a-z]([a-z0-9-]{0,22}[a-z0-9])?$", var.name_prefix))
    error_message = "name_prefix must start with a letter and use 1-24 lowercase letters, digits and hyphens (service account IDs are limited to 30 characters)."
  }
}

variable "labels" {
  description = "Labels for labelable resources. Keys and values are sanitized to GCP rules (lowercase [a-z0-9_-], 63 characters)."
  type        = map(string)
  default     = {}
}

variable "network_self_link" {
  description = "VPC self link (existing or from the network module)."
  type        = string
}

variable "subnetwork_self_link" {
  description = "Subnetwork self link in var.region. Instances need egress (Cloud NAT or equivalent) to download the release binary; Private Google Access is enough for Secret Manager."
  type        = string
}

variable "stack_name" {
  description = "Bastion stack name (DNS label); recorded on the hosts by the common cloud-init module."
  type        = string
}

variable "environment" {
  description = "Bastion environment name (DNS label)."
  type        = string
}

# ---------------------------------------------------------------------------------------------
# Ferrum Edge artifact and runtime
# ---------------------------------------------------------------------------------------------

variable "ferrum_edge_version" {
  description = "Ferrum Edge release version, for example 1.0.1."
  type        = string
}

variable "ferrum_edge_binary_url_base" {
  description = "HTTPS directory URL of the release assets ending in /; {version} is substituted. Null uses the GitHub release (catalog binaryReleaseUrl). Integrity comes from ferrum_edge_binary_sha256."
  type        = string
  default     = null
}

variable "ferrum_edge_binary_sha256" {
  description = "Release binary sha256 per architecture (keys x86_64 and aarch64). Installation fails closed on mismatch."
  type        = map(string)
}

variable "mode" {
  description = "Edge operating mode for the fleet: file, database or dp."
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
  description = "File-mode resources document (customer content). Empty uses the upstream chart's minimal document. It travels in instance metadata and state: never put credentials in it."
  type        = string
  default     = ""
}

variable "enable_http3" {
  description = "Add a UDP forwarding rule on the HTTPS port (same IP), a UDP backend service and a UDP firewall rule, and enable FERRUM_ENABLE_HTTP3. Requires enable_https_listener and frontend TLS material."
  type        = bool
  default     = false
}

variable "edge_env" {
  description = "Additional non-secret FERRUM_* settings (docs/configuration.md). Secrets go in edge_secrets; ports and admin exposure are owned by this module's variables."
  type        = map(string)
  default     = {}

  validation {
    condition = alltrue([
      for k in keys(var.edge_env) : can(regex("^FERRUM_[A-Z0-9_]+$", k)) &&
      !can(regex("_(FILE|VAULT|AWS|AZURE|GCP)$", k)) &&
      !contains(["FERRUM_PROXY_HTTP_PORT", "FERRUM_PROXY_HTTPS_PORT", "FERRUM_ADMIN_BIND_ADDRESS", "FERRUM_ADMIN_ALLOWED_CIDRS"], k)
    ])
    error_message = "edge_env keys must be FERRUM_* names without secret-source suffixes and must not set ports or admin exposure (use the module variables)."
  }
}

variable "database_type" {
  description = "FERRUM_DB_TYPE in database mode."
  type        = string
  default     = "postgres"

  validation {
    condition     = contains(["postgres", "mysql", "mongodb"], var.database_type)
    error_message = "database_type must be postgres, mysql or mongodb."
  }
}

variable "database_tls_mode" {
  description = "FERRUM_DB_TLS_MODE in database mode. Cloud SQL private IP URLs carry an IP, so use require, or verify-ca with database_ca_cert_pem (the Cloud SQL server CA)."
  type        = string
  default     = "require"

  validation {
    condition     = contains(["disable", "allow", "prefer", "require", "verify-ca", "verify-full"], var.database_tls_mode)
    error_message = "database_tls_mode must be a documented FERRUM_DB_TLS_MODE value."
  }
}

variable "database_ca_cert_pem" {
  description = "PEM CA for FERRUM_DB_TLS_CA_CERT_PATH (public certificate, written to /etc/ferrum/db-ca.pem). Required for verify-ca."
  type        = string
  default     = null
}

# ---------------------------------------------------------------------------------------------
# Secrets (Secret Manager references only)
# ---------------------------------------------------------------------------------------------

variable "edge_secrets" {
  description = "Map of Edge base variable name (FERRUM_ADMIN_JWT_SECRET, FERRUM_DB_URL, ...) to a Secret Manager secret {secret, project (default project_id), version (default latest)}. Edge resolves them natively as <NAME>_GCP = projects/<p>/secrets/<s>/versions/<v>, and the fleet service account gets roles/secretmanager.secretAccessor on exactly these secrets."
  type = map(object({
    secret  = string
    project = optional(string)
    version = optional(string, "latest")
  }))
  default = {}

  validation {
    condition = alltrue([
      for k, v in var.edge_secrets : can(regex("^FERRUM_[A-Z0-9_]+$", k)) &&
      !can(regex("_(FILE|VAULT|AWS|AZURE|GCP)$", k)) &&
      can(regex("^[A-Za-z0-9_-]{1,255}$", v.secret)) &&
      can(regex("^(latest|[0-9]+)$", v.version))
    ])
    error_message = "edge_secrets keys must be base FERRUM_* names (no suffix); secret must be a Secret Manager secret ID and version 'latest' or a number."
  }
}

variable "existing_service_account_email" {
  description = "Use an existing service account instead of creating a dedicated one. The Compute Engine and App Engine default service accounts are refused: they may hold the project Editor role (automatic grant unless the iam.automaticIamGrantsForDefaultServiceAccounts organization policy is enforced)."
  type        = string
  default     = null

  # Default service accounts: PROJECT_NUMBER-compute@developer.gserviceaccount.com and
  # PROJECT_ID@appspot.gserviceaccount.com (Google Cloud IAM docs, "Service account types").
  # Depending on organization policy they are granted Editor on the project, which every Edge
  # instance would then hold through its metadata server.
  validation {
    condition = var.existing_service_account_email == null || try(
      !endswith(lower(var.existing_service_account_email), "-compute@developer.gserviceaccount.com") &&
      !endswith(lower(var.existing_service_account_email), "@appspot.gserviceaccount.com"),
      false
    )
    error_message = "existing_service_account_email must not be the Compute Engine (-compute@developer.gserviceaccount.com) or App Engine (@appspot.gserviceaccount.com) default service account: they may hold the project Editor role. Use a dedicated service account (or null to create one)."
  }
}

# ---------------------------------------------------------------------------------------------
# Compute
# ---------------------------------------------------------------------------------------------

variable "machine_type" {
  description = "Machine type. The binary architecture is detected on the host; pick a matching source_image (t2a/c4a need an arm64 image)."
  type        = string
  default     = "e2-standard-2"
}

variable "source_image" {
  description = "Boot image. It must include cloud-init (GCE Debian images do not); Ubuntu LTS does."
  type        = string
  default     = "projects/ubuntu-os-cloud/global/images/family/ubuntu-2404-lts-amd64"
}

variable "boot_disk_size_gb" {
  description = "Boot disk size in GiB."
  type        = number
  default     = 20
}

variable "boot_disk_type" {
  description = "Boot disk type."
  type        = string
  default     = "pd-balanced"
}

variable "boot_disk_kms_key_self_link" {
  description = "Cloud KMS key for CMEK boot disks. Null uses Google-managed encryption (disks are always encrypted at rest)."
  type        = string
  default     = null
}

variable "target_size" {
  description = "Number of instances in the regional MIG."
  type        = number
  default     = 2
}

variable "distribution_zones" {
  description = "Zones for the regional MIG (empty lets GCP choose)."
  type        = list(string)
  default     = []
}

variable "autohealing_initial_delay_sec" {
  description = "Seconds after boot before autohealing acts (binary download and start)."
  type        = number
  default     = 300
}

variable "wait_for_instances" {
  description = "Wait until the MIG is stable before finishing apply (also makes the inventory snapshot complete). A fleet that never becomes healthy then fails the apply instead of reporting success."
  type        = bool
  default     = true
}

# ---------------------------------------------------------------------------------------------
# Network exposure
# ---------------------------------------------------------------------------------------------

variable "proxy_ingress_cidrs" {
  description = "Client CIDRs allowed to reach the proxy ports (for a public gateway, [\"0.0.0.0/0\"] — set it explicitly). The passthrough NLB preserves client source IPs, so the firewall sees the client."
  type        = list(string)

  validation {
    condition     = length(var.proxy_ingress_cidrs) > 0 && alltrue([for c in var.proxy_ingress_cidrs : can(cidrhost(c, 0))])
    error_message = "proxy_ingress_cidrs must be a non-empty list of CIDRs."
  }
}

variable "admin_ingress_cidrs" {
  description = "CIDRs allowed to reach the Edge admin API on the instances. Empty (default) keeps admin on loopback and denies the admin ports."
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
  description = "Edge admin listener ports covered by the admin firewall rules (admin-http 9000, admin-https 9443 per catalog)."
  type        = list(number)
  default     = [9000, 9443]
}

variable "enable_iap_ssh" {
  description = "Allow SSH only from Identity-Aware Proxy TCP forwarding (35.235.240.0/20). Off by default; OS Login governs who may connect."
  type        = bool
  default     = false
}

variable "http_port" {
  description = "Public HTTP port. Passthrough NLBs do not translate ports, so Edge listens on it directly."
  type        = number
  default     = 80
}

variable "https_port" {
  description = "Public HTTPS port (TCP, and UDP for HTTP/3). Edge listens on it directly; HTTP/3 Alt-Svc advertises FERRUM_PROXY_HTTPS_PORT."
  type        = number
  default     = 443
}

variable "enable_http_listener" {
  description = "Forwarding-rule and firewall port for TCP http_port -> Edge plaintext proxy on the same port. false sets FERRUM_PROXY_HTTP_PORT=0 (listener off); health checks then use https_port."
  type        = bool
  default     = true
}

variable "enable_https_listener" {
  description = "Forwarding-rule and firewall port for TCP https_port -> Edge TLS proxy on the same port (TLS passthrough: certificates live in Edge). Requires FERRUM_FRONTEND_TLS_CERT_*/KEY_* in edge_env or edge_secrets except in dp mode. false sets FERRUM_PROXY_HTTPS_PORT=0."
  type        = bool
  default     = true
}

variable "network_tier" {
  description = "PREMIUM or STANDARD network tier for the external address and forwarding rules."
  type        = string
  default     = "PREMIUM"
}

variable "firewall_priority" {
  description = "Priority of the allow rules; the explicit admin/SSH deny rules use firewall_priority + 100."
  type        = number
  default     = 900
}
