# Provider-less root used only by cloud-native/gcp/render.sh (`tofu console`, never plan/apply).
# It renders the same cloud-init document as terraform/modules/gcp/edge-mig-fleet for a single
# VM: the shared edge-cloud-init install plus the low-port sysctl (Edge listens on 80/443 itself,
# so HTTP/3 Alt-Svc advertises the real port; docs/configuration.md:127-128).
# Secrets stay native references: <NAME>_GCP = projects/<p>/secrets/<s>/versions/<v>
# (upstream FEATURES.md), resolved by Edge with the VM's service account.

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

variable "secret_env" {
  description = "<SETTING>_GCP = projects/<p>/secrets/<s>/versions/<v> references."
  type        = map(string)
  default     = {}

  validation {
    condition = alltrue([
      for k, v in var.secret_env : endswith(k, "_GCP") &&
      can(regex("^projects/[^/]+/secrets/[A-Za-z0-9_-]+/versions/(latest|[0-9]+)$", v))
    ])
    error_message = "secret_env keys must end in _GCP and values must be projects/<p>/secrets/<s>/versions/<latest|n>."
  }
}

variable "resources_yaml" {
  type    = string
  default = ""
}

locals {
  common = yamldecode(module.edge.user_data)
  merged = merge(local.common, {
    bootcmd = concat(try(local.common.bootcmd, []), [["sysctl", "-w", "net.ipv4.ip_unprivileged_port_start=80"]])
    write_files = concat(local.common.write_files, [{
      path        = "/etc/sysctl.d/60-ferrum-edge-ports.conf"
      owner       = "root:root"
      permissions = "0644"
      content     = "# Lets the unprivileged ferrum user bind the public proxy ports directly.\nnet.ipv4.ip_unprivileged_port_start = 80\n"
    }])
  })

  user_data = "#cloud-config\n${yamlencode(local.merged)}"
}

module "edge" {
  source = "./edge-cloud-init"

  ferrum_edge_version = var.ferrum_edge_version
  binary_url_base     = var.binary_url_base
  binary_sha256       = var.binary_sha256
  mode                = var.mode
  namespace           = var.namespace
  env                 = merge(var.env, { FERRUM_PROXY_HTTP_PORT = "80", FERRUM_PROXY_HTTPS_PORT = "443" })
  secret_env          = var.secret_env
  resources_yaml      = var.resources_yaml
  enable_http3        = var.enable_http3
  stack_name          = var.stack_name
  environment         = var.environment
}
