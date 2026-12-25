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
  description = "GCP region, for example europe-west1. Bastion sets it from the target's region in the stack file."
  type        = string
}

variable "labels" {
  description = "Labels (sanitized to GCP rules); managed-by, bastion-stack and bastion-environment are always added."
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
  description = "Open UDP on the HTTPS port end to end (UDP forwarding rule on the same IP, firewall, FERRUM_ENABLE_HTTP3). Needs enable_https_listener and frontend TLS."
  type        = bool
  default     = false
}

# ---- GCP placement ----------------------------------------------------------------------------

variable "project_id" {
  description = "Project for every resource."
  type        = string
}

variable "name_prefix" {
  description = "Resource name prefix, 1-24 characters starting with a letter (null = <stack_name>-<environment>, truncated)."
  type        = string
  default     = null
}

# ---- Network (brownfield first) ---------------------------------------------------------------

variable "existing_network_self_link" {
  description = "Existing VPC (null creates one)."
  type        = string
  default     = null
}

variable "existing_subnetwork_self_link" {
  description = "Existing subnetwork in region (null creates one)."
  type        = string
  default     = null
}

variable "subnet_cidr" {
  description = "Range of a created subnetwork."
  type        = string
  default     = "10.70.0.0/24"
}

variable "create_cloud_nat" {
  description = "Cloud NAT for egress (null = only with a created subnetwork)."
  type        = bool
  default     = null
}

# ---- Ferrum Edge ------------------------------------------------------------------------------

variable "ferrum_edge_binary_url_base" {
  description = "Release asset base URL (null = GitHub release); point at a mirror for air-gapped installs."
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
  description = "Edge base variable -> {secret, project (default project_id), version (default latest)} in Secret Manager."
  type = map(object({
    secret  = string
    project = optional(string)
    version = optional(string, "latest")
  }))
  default = {}
}

variable "database_tls_mode" {
  description = "FERRUM_DB_TLS_MODE in database mode (require, or verify-ca with database_ca_cert_pem)."
  type        = string
  default     = "require"
}

variable "database_ca_cert_pem" {
  description = "Cloud SQL server CA (gcp-cloudsql-postgres output server_ca_cert_pem) for verify-ca."
  type        = string
  default     = null
}

variable "existing_service_account_email" {
  description = "Existing service account for the fleet (null creates a dedicated one)."
  type        = string
  default     = null
}

# ---- Compute ----------------------------------------------------------------------------------

variable "machine_type" {
  description = "Machine type."
  type        = string
  default     = "e2-standard-2"
}

variable "source_image" {
  description = "Boot image with cloud-init (Ubuntu 24.04 LTS by default)."
  type        = string
  default     = "projects/ubuntu-os-cloud/global/images/family/ubuntu-2404-lts-amd64"
}

variable "boot_disk_kms_key_self_link" {
  description = "Cloud KMS key for CMEK boot disks (null = Google-managed)."
  type        = string
  default     = null
}

variable "target_size" {
  description = "Number of instances."
  type        = number
  default     = 2
}

variable "distribution_zones" {
  description = "Zones for the regional MIG (empty lets GCP choose)."
  type        = list(string)
  default     = []
}

variable "wait_for_instances" {
  description = "Wait for a stable MIG before apply finishes."
  type        = bool
  default     = true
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

variable "enable_iap_ssh" {
  description = "Allow SSH from IAP TCP forwarding only."
  type        = bool
  default     = false
}

variable "http_port" {
  description = "Public HTTP port (Edge listens on it directly; passthrough NLB)."
  type        = number
  default     = 80
}

variable "https_port" {
  description = "Public HTTPS (and HTTP/3) port (Edge listens on it directly)."
  type        = number
  default     = 443
}

variable "enable_http_listener" {
  description = "Forwarding-rule and firewall port for TCP http_port -> Edge on the same port. false sets FERRUM_PROXY_HTTP_PORT=0; health checks then use https_port."
  type        = bool
  default     = true
}

variable "enable_https_listener" {
  description = "Forwarding-rule and firewall port for TCP https_port -> Edge on the same port, TLS passthrough (needs frontend TLS settings in edge_env/edge_secrets except in dp mode). false sets FERRUM_PROXY_HTTPS_PORT=0."
  type        = bool
  default     = true
}

# ---- Optional DNS -----------------------------------------------------------------------------

variable "dns_managed_zone" {
  description = "Existing Cloud DNS managed zone name for an A record (null = no record)."
  type        = string
  default     = null
}

variable "dns_project_id" {
  description = "Project of the managed zone (null = project_id)."
  type        = string
  default     = null
}

variable "dns_record_name" {
  description = "Fully qualified record name with trailing dot."
  type        = string
  default     = null
}

variable "dns_record_replaces_existing" {
  description = "Required true with dns_managed_zone: acknowledges that an existing A record set named dns_record_name in the zone is replaced on apply and deleted on destroy (google_dns_record_set is authoritative; Bastion does not check the zone first)."
  type        = bool
  default     = false

  validation {
    condition     = var.dns_managed_zone == null || var.dns_record_replaces_existing
    error_message = "dns_managed_zone is set: set dns_record_replaces_existing = true to acknowledge that an existing A record set named dns_record_name in that zone is replaced on apply and deleted on destroy. Use a name nothing else serves, or leave dns_managed_zone unset and manage the record outside Bastion."
  }
}
