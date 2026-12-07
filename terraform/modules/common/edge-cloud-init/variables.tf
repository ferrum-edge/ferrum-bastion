# Interface consumed by terraform/modules/aws/*, terraform/modules/azure/* and terraform/modules/gcp/*.
# Keep names and types stable; additive optional variables only.

variable "ferrum_edge_version" {
  description = "Ferrum Edge release version without the leading v, e.g. 1.0.1 (catalog/products/edge.yaml)."
  type        = string

  validation {
    condition     = can(regex("^[0-9]+\\.[0-9]+\\.[0-9]+(-[0-9A-Za-z.]+)?$", var.ferrum_edge_version))
    error_message = "ferrum_edge_version must be a release version such as 1.0.1 (no leading v)."
  }
}

variable "binary_url_base" {
  description = <<-EOT
    HTTPS directory URL the release asset ferrum-edge-linux-<arch> is downloaded from, ending in "/".
    The token {version} is replaced with ferrum_edge_version. null or "" selects the default
    https://github.com/ferrum-edge/ferrum-edge/releases/download/v<version>/ (catalog binaryReleaseUrl).
    Point this at an internal mirror for air-gapped installs; integrity comes from binary_sha256, not the URL.
  EOT
  type        = string
  default     = "https://github.com/ferrum-edge/ferrum-edge/releases/download/v{version}/"

  validation {
    condition = (
      var.binary_url_base == null ? true :
      var.binary_url_base == "" ? true :
      can(regex("^https://[^\\s'\"\\\\]+/$", var.binary_url_base))
    )
    error_message = "binary_url_base must be an https:// URL ending in \"/\" without whitespace or quotes."
  }
}

variable "binary_sha256" {
  description = "Map of architecture (x86_64, aarch64) to the lowercase hex sha256 of ferrum-edge-linux-<arch> (catalog/products/edge.yaml binaries[].sha256). Installation fails on mismatch."
  type        = map(string)

  validation {
    condition     = length(var.binary_sha256) > 0 && alltrue([for k in keys(var.binary_sha256) : contains(["x86_64", "aarch64"], k)])
    error_message = "binary_sha256 keys must be a non-empty subset of [x86_64, aarch64]."
  }

  validation {
    condition     = alltrue([for v in values(var.binary_sha256) : can(regex("^[0-9a-f]{64}$", v))])
    error_message = "binary_sha256 values must be 64 lowercase hex characters."
  }
}

variable "mode" {
  description = "Edge FERRUM_MODE for this fleet: file, database or dp (docs/configuration.md:78). cp has no proxy listener and is not a gateway fleet."
  type        = string

  validation {
    condition     = contains(["file", "database", "dp"], var.mode)
    error_message = "mode must be one of: file, database, dp."
  }
}

variable "namespace" {
  description = "Edge FERRUM_NAMESPACE (default ferrum, src/config/env_config.rs:4913)."
  type        = string
  default     = "ferrum"

  validation {
    condition     = can(regex("^[A-Za-z0-9][A-Za-z0-9_.-]{0,62}$", var.namespace))
    error_message = "namespace must be 1-63 characters of [A-Za-z0-9_.-] starting with an alphanumeric."
  }
}

variable "env" {
  description = <<-EOT
    Non-secret settings written to /etc/ferrum/ferrum-edge.env, normally documented FERRUM_* variables
    (docs/configuration.md). SDK variables read by Edge's secret backends (for example AWS_REGION,
    FEATURES.md "Backend Authentication") are also accepted. Secret base names (FERRUM_ADMIN_JWT_SECRET,
    FERRUM_DB_URL, ...) and native-suffix references are refused here: use secret_env.
    FERRUM_MODE, FERRUM_NAMESPACE and FERRUM_ENABLE_HTTP3 come from dedicated variables.
  EOT
  type        = map(string)
  default     = {}

  validation {
    condition     = alltrue([for k in keys(var.env) : can(regex("^[A-Z_][A-Z0-9_]*$", k))])
    error_message = "env keys must be upper-case environment variable names ([A-Z_][A-Z0-9_]*)."
  }

  validation {
    condition = alltrue([
      for k in ["FERRUM_PROXY_HTTP_PORT", "FERRUM_PROXY_HTTPS_PORT", "FERRUM_ADMIN_HTTP_PORT", "FERRUM_ADMIN_HTTPS_PORT"] :
      !contains(keys(var.env), k) || (can(regex("^[0-9]{1,5}$", lookup(var.env, k, ""))) && try(tonumber(lookup(var.env, k, "")) <= 65535, false))
    ])
    error_message = "FERRUM_PROXY_HTTP(S)_PORT and FERRUM_ADMIN_HTTP(S)_PORT in env must be integers 0-65535 (0 disables the listener)."
  }

  validation {
    condition     = alltrue([for v in values(var.env) : !can(regex("[\\r\\n\\x00]", v))])
    error_message = "env values must be single-line (no CR, LF or NUL)."
  }
}

variable "secret_env" {
  description = <<-EOT
    Map of Edge native-suffix variable name -> provider secret REFERENCE (never a secret value), e.g.
    FERRUM_ADMIN_JWT_SECRET_AWS = "arn:aws:secretsmanager:eu-west-1:111122223333:secret:ferrum/admin-jwt-AbCdEf".
    Edge resolves the reference at startup (FEATURES.md "Secrets Management" and "Backend
    Authentication"; docs/configuration.md:8-9). Accepted formats and credentials:
      _AWS   <secret-name-or-arn>[#<json_key>]             host identity (instance profile, IRSA)
      _GCP   projects/<project>/secrets/<secret>/versions/<version>   host identity (ADC/metadata)
      _AZURE https://<vault>.vault.azure.net/secrets/<name>[/<version>]
             service principal only (AZURE_TENANT_ID, AZURE_CLIENT_ID, AZURE_CLIENT_SECRET;
             src/secrets/azure.rs:3-6); Edge v1.0.1 does not use managed identity
      _VAULT <mount>/data/<path>[#<json_key>]   (VAULT_ADDR/VAULT_TOKEN must be provided out of band)
    Credentials that are secrets (AZURE_CLIENT_SECRET, VAULT_TOKEN) go in the operator-managed
    /etc/ferrum/ferrum-edge.secrets.env, never in env.
  EOT
  type        = map(string)
  default     = {}

  validation {
    condition     = alltrue([for k in keys(var.secret_env) : can(regex("^FERRUM_[A-Z0-9_]+_(AWS|AZURE|GCP|VAULT)$", k))])
    error_message = "secret_env keys must be FERRUM_* names ending in a native suffix: _AWS, _AZURE, _GCP or _VAULT."
  }

  validation {
    condition = alltrue([
      for k, v in var.secret_env : (
        endswith(k, "_AWS") ? can(regex("^(arn:aws[a-z-]*:secretsmanager:[a-z0-9-]+:[0-9]{12}:secret:)?[A-Za-z0-9/_+=.@-]+(#[A-Za-z0-9_.@/-]+)?$", v)) :
        endswith(k, "_AZURE") ? can(regex("^https://[A-Za-z0-9.-]+/secrets/[A-Za-z0-9-]+(/[A-Za-z0-9]+)?$", v)) :
        endswith(k, "_GCP") ? can(regex("^projects/[^/\\s]+/secrets/[^/\\s]+/versions/[^/\\s]+$", v)) :
        can(regex("^[^\\s#]+/data/[^\\s#]+(#[^\\s#]+)?$", v))
      )
    ])
    error_message = "secret_env values must be provider references in the documented format for their suffix (see the variable description)."
  }
}

variable "resources_yaml" {
  description = <<-EOT
    File-mode resources document (customer content, ADR-0005), written to /etc/ferrum/config.yaml and
    selected with FERRUM_FILE_CONFIG_PATH. Ignored unless mode = "file". Empty selects the minimal valid
    document shipped as the upstream chart default (charts/ferrum-gateway/values.yaml file.inlineConfig).
    The document travels in instance user data and Terraform state: never place credentials in it.
  EOT
  type        = string
  default     = ""
}

variable "enable_http3" {
  description = "Set FERRUM_ENABLE_HTTP3=true (QUIC on UDP FERRUM_PROXY_HTTPS_PORT; needs frontend TLS, docs/http3.md:32-50). The caller must open UDP end to end."
  type        = bool
  default     = false
}

variable "stack_name" {
  description = "Bastion stack name (metadata.name), recorded in /etc/ferrum/bastion.json."
  type        = string

  validation {
    condition     = can(regex("^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$", var.stack_name))
    error_message = "stack_name must be a DNS label (lower-case alphanumerics and '-', 1-63 characters)."
  }
}

variable "environment" {
  description = "Bastion environment name, recorded in /etc/ferrum/bastion.json."
  type        = string

  validation {
    condition     = can(regex("^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$", var.environment))
    error_message = "environment must be a DNS label (lower-case alphanumerics and '-', 1-63 characters)."
  }
}

# Additive, optional (not part of the original interface; safe to omit).
variable "lock_digest" {
  description = "Optional sha256 of ferrum-stack.lock, recorded in /etc/ferrum/bastion.json (render contract section 7)."
  type        = string
  default     = ""

  validation {
    condition     = var.lock_digest == "" || can(regex("^(sha256:)?[0-9a-f]{64}$", var.lock_digest))
    error_message = "lock_digest must be empty or a sha256 hex digest (optionally prefixed sha256:)."
  }
}
