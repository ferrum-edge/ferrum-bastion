# Provider-less root used only by cloud-native/azure/render.sh (`tofu console`, never plan/apply).
# It renders the same cloud-init document as terraform/modules/azure/edge-vmss-fleet for a single
# VM: the shared edge-cloud-init install plus the Azure host additions (low-port sysctl and the
# managed-identity Key Vault helper that feeds Edge's documented <NAME>_FILE settings).
#
# Edge resolves _AZURE references only with a client secret (src/secrets/azure.rs, v1.0.1 and v1.4.0),
# so secrets are fetched by the VM's managed identity into tmpfs instead; see
# terraform/modules/azure/edge-vmss-fleet/files/ferrum-edge-azure-secrets.py.

terraform {
  required_version = ">= 1.11.0"
}

variable "ferrum_edge_version" {
  type = string
}

variable "binary_sha256" {
  type = map(string)
}

variable "binary_url_base" {
  type    = string
  default = null
}

variable "stack_name" {
  type = string
}

variable "environment" {
  type = string
}

variable "mode" {
  type    = string
  default = "file"
}

variable "namespace" {
  type    = string
  default = "ferrum"
}

variable "enable_http3" {
  type    = bool
  default = false
}

variable "env" {
  description = "Non-secret FERRUM_* settings (upstream docs/configuration.md)."
  type        = map(string)
  default     = {}
}

variable "key_vault_uri" {
  description = "https://<vault>.vault.azure.net (the VM's identity reads only edge_secrets from it)."
  type        = string
  default     = ""

  # The VM sends its managed-identity access token to this host, so only Key Vault data-plane hosts
  # are accepted (DNS suffixes from Microsoft Learn, "Azure Key Vault keys, secrets, and
  # certificates overview": .vault.azure.net, .vault.azure.cn, .vault.usgovcloudapi.net).
  validation {
    condition     = var.key_vault_uri == "" || can(regex("^https://[a-z0-9-]{3,24}\\.vault\\.(azure\\.net|azure\\.cn|usgovcloudapi\\.net)/?$", lower(var.key_vault_uri)))
    error_message = "key_vault_uri must be a Key Vault URI: https://<vault-name>.vault.azure.net (or .vault.azure.cn / .vault.usgovcloudapi.net), without a path."
  }
}

variable "edge_secrets" {
  description = "Edge base setting name -> Key Vault secret name (optionally name/<32-hex version>)."
  type        = map(string)
  default     = {}
}

variable "resources_yaml" {
  type    = string
  default = ""
}

locals {
  # render.sh copies the fleet module's files/ and edge-cloud-init next to this file.
  helper_src = "${path.module}/files"
  secret_dir = "/run/ferrum-secrets"
  vault_uri  = trimsuffix(lower(var.key_vault_uri), "/")

  env = merge(
    var.env,
    # Single VM without a load balancer: Edge listens on the public ports itself, which keeps
    # HTTP/3 Alt-Svc (FERRUM_PROXY_HTTPS_PORT, docs/configuration.md:128) correct.
    { FERRUM_PROXY_HTTP_PORT = "80", FERRUM_PROXY_HTTPS_PORT = "443" },
    { for name in keys(var.edge_secrets) : "${name}_FILE" => "${local.secret_dir}/${name}" },
  )

  required = {
    file     = []
    database = ["FERRUM_ADMIN_JWT_SECRET", "FERRUM_DB_URL"]
    dp       = ["FERRUM_ADMIN_JWT_SECRET", "FERRUM_CP_DP_GRPC_JWT_SECRET"]
  }
  problems = concat(
    [for k in local.required[var.mode] : "${k} (edge_secrets)" if !contains(keys(var.edge_secrets), k)],
    var.mode == "database" && !contains(keys(var.env), "FERRUM_DB_TYPE") ? ["FERRUM_DB_TYPE (env)"] : [],
    var.mode == "dp" && !contains(keys(var.env), "FERRUM_DP_CP_GRPC_URLS") ? ["FERRUM_DP_CP_GRPC_URLS (env)"] : [],
    length(var.edge_secrets) > 0 && local.vault_uri == "" ? ["key_vault_uri (https://<vault>.vault.azure.net)"] : [],
    # The helper requests tokens for https://vault.azure.net (Azure public cloud) only.
    local.vault_uri != "" && !endswith(local.vault_uri, ".vault.azure.net") ? ["key_vault_uri: this render supports Azure public cloud vaults (*.vault.azure.net) only"] : [],
    [for k, v in var.edge_secrets : "${k}: invalid secret name" if !can(regex("^[0-9A-Za-z-]{1,127}(/[0-9a-f]{32})?$", v))],
  )

  helper_config = {
    # Omitted client_id: IMDS uses the VM's only user-assigned identity.
    identity_client_id = null
    resource           = "https://vault.azure.net"
    output_dir         = local.secret_dir
    group              = "ferrum"
    secrets            = [for name in sort(keys(var.edge_secrets)) : { env = name, url = "${local.vault_uri}/secrets/${var.edge_secrets[name]}" }]
  }

  azure_files = concat(
    [{
      path        = "/etc/sysctl.d/60-ferrum-edge-ports.conf"
      owner       = "root:root"
      permissions = "0644"
      content     = "# Lets the unprivileged ferrum user bind the public proxy ports directly.\nnet.ipv4.ip_unprivileged_port_start = 80\n"
    }],
    length(var.edge_secrets) == 0 ? [] : [
      { path = "/usr/local/libexec/ferrum-edge-azure-secrets", owner = "root:root", permissions = "0755", content = file("${local.helper_src}/ferrum-edge-azure-secrets.py") },
      { path = "/etc/ferrum/azure-secrets.json", owner = "root:root", permissions = "0644", content = jsonencode(local.helper_config) },
      { path = "/etc/systemd/system/ferrum-edge-azure-secrets.service", owner = "root:root", permissions = "0644", content = file("${local.helper_src}/ferrum-edge-azure-secrets.service") },
      { path = "/etc/systemd/system/ferrum-edge.service.d/10-azure-secrets.conf", owner = "root:root", permissions = "0644", content = file("${local.helper_src}/10-azure-secrets.conf") },
    ],
  )

  common = yamldecode(module.edge.user_data)
  merged = merge(local.common, {
    bootcmd     = concat(try(local.common.bootcmd, []), [["sysctl", "-w", "net.ipv4.ip_unprivileged_port_start=80"]])
    write_files = concat(local.common.write_files, local.azure_files)
  })

  custom_data_base64 = base64encode("#cloud-config\n${yamlencode(local.merged)}")
}

module "edge" {
  source = "./edge-cloud-init"

  ferrum_edge_version = var.ferrum_edge_version
  binary_url_base     = var.binary_url_base
  binary_sha256       = var.binary_sha256
  mode                = var.mode
  namespace           = var.namespace
  env                 = local.env
  secret_env          = {}
  resources_yaml      = var.resources_yaml
  enable_http3        = var.enable_http3
  stack_name          = var.stack_name
  environment         = var.environment
}
