# Blueprint: Ferrum Edge fleet on a GCP regional MIG (experimental, ADR-0009).
# Composes terraform/modules/gcp/{network,edge-mig-fleet,dns}; brownfield inputs win.

locals {
  name_prefix = coalesce(var.name_prefix, trimsuffix(substr("${var.stack_name}-${var.environment}", 0, 24), "-"))

  labels = merge(var.labels, {
    "managed-by"          = "ferrum-bastion"
    "bastion-stack"       = var.stack_name
    "bastion-environment" = var.environment
  }, var.target_name == null ? {} : { "bastion-target" = var.target_name })
}

module "network" {
  source = "../../modules/gcp/network"

  project_id                    = var.project_id
  region                        = var.region
  name_prefix                   = local.name_prefix
  existing_network_self_link    = var.existing_network_self_link
  existing_subnetwork_self_link = var.existing_subnetwork_self_link
  subnet_cidr                   = var.subnet_cidr
  create_cloud_nat              = var.create_cloud_nat
}

module "fleet" {
  source = "../../modules/gcp/edge-mig-fleet"

  project_id           = var.project_id
  region               = var.region
  name_prefix          = local.name_prefix
  labels               = local.labels
  network_self_link    = module.network.network_self_link
  subnetwork_self_link = module.network.subnetwork_self_link
  stack_name           = var.stack_name
  environment          = var.environment

  ferrum_edge_version         = var.ferrum_edge_version
  ferrum_edge_binary_url_base = var.ferrum_edge_binary_url_base
  ferrum_edge_binary_sha256   = var.ferrum_edge_binary_sha256
  mode                        = var.mode
  namespace                   = var.namespace
  resources_yaml              = var.resources_yaml
  enable_http3                = var.enable_http3
  edge_env                    = var.edge_env
  edge_secrets                = var.edge_secrets
  database_tls_mode           = var.database_tls_mode
  database_ca_cert_pem        = var.database_ca_cert_pem

  existing_service_account_email = var.existing_service_account_email
  machine_type                   = var.machine_type
  source_image                   = var.source_image
  boot_disk_kms_key_self_link    = var.boot_disk_kms_key_self_link
  target_size                    = var.target_size
  distribution_zones             = var.distribution_zones
  wait_for_instances             = var.wait_for_instances

  proxy_ingress_cidrs   = var.proxy_ingress_cidrs
  admin_ingress_cidrs   = var.admin_ingress_cidrs
  enable_iap_ssh        = var.enable_iap_ssh
  http_port             = var.http_port
  https_port            = var.https_port
  enable_http_listener  = var.enable_http_listener
  enable_https_listener = var.enable_https_listener
}

module "dns" {
  source = "../../modules/gcp/dns"
  count  = var.dns_managed_zone == null ? 0 : 1

  project_id   = coalesce(var.dns_project_id, var.project_id)
  managed_zone = var.dns_managed_zone
  record_name  = var.dns_record_name == null ? "" : var.dns_record_name
  addresses    = [module.fleet.load_balancer_address]

  replaces_existing = var.dns_record_replaces_existing
}
