# Blueprint: Ferrum Edge fleet on an Azure VM Scale Set (experimental, ADR-0009).
# Composes terraform/modules/azure/{network,edge-vmss-fleet,dns}; brownfield inputs win.

locals {
  name_prefix = coalesce(var.name_prefix, "${var.stack_name}-${var.environment}")

  tags = merge(var.labels, {
    "managed-by"          = "ferrum-bastion"
    "bastion-stack"       = var.stack_name
    "bastion-environment" = var.environment
  }, var.target_name == null ? {} : { "bastion-target" = var.target_name })

  resource_group_name = var.create_resource_group ? azurerm_resource_group.this[0].name : var.resource_group_name
}

resource "azurerm_resource_group" "this" {
  count = var.create_resource_group ? 1 : 0

  name     = var.resource_group_name
  location = var.region
  tags     = local.tags
}

module "network" {
  source = "../../modules/azure/network"

  name_prefix             = local.name_prefix
  resource_group_name     = local.resource_group_name
  location                = var.region
  tags                    = local.tags
  existing_edge_subnet_id = var.existing_edge_subnet_id
  existing_vnet_id        = var.existing_vnet_id
  vnet_address_space      = var.vnet_address_space
  edge_subnet_prefix      = var.edge_subnet_prefix
  create_nat_gateway      = var.create_nat_gateway
}

module "fleet" {
  source = "../../modules/azure/edge-vmss-fleet"

  name_prefix         = local.name_prefix
  resource_group_name = local.resource_group_name
  location            = var.region
  tags                = local.tags
  subnet_id           = module.network.edge_subnet_id
  stack_name          = var.stack_name
  environment         = var.environment

  ferrum_edge_version         = var.ferrum_edge_version
  ferrum_edge_binary_url_base = var.ferrum_edge_binary_url_base
  ferrum_edge_binary_sha256   = var.ferrum_edge_binary_sha256
  mode                        = var.mode
  namespace                   = var.namespace
  resources_yaml              = var.resources_yaml
  enable_http3                = var.enable_http3
  edge_env                    = var.edge_env
  database_tls_mode           = var.database_tls_mode

  key_vault_id                       = var.key_vault_id
  edge_secrets                       = var.edge_secrets
  key_vault_access_scope             = var.key_vault_access_scope
  existing_user_assigned_identity_id = var.existing_user_assigned_identity_id

  vm_sku                       = var.vm_sku
  instance_count               = var.instance_count
  zones                        = var.zones
  source_image                 = var.source_image
  admin_username               = var.admin_username
  admin_ssh_public_key         = var.admin_ssh_public_key
  os_disk_storage_account_type = var.os_disk_storage_account_type
  encryption_at_host_enabled   = var.encryption_at_host_enabled
  disk_encryption_set_id       = var.disk_encryption_set_id

  proxy_ingress_cidrs   = var.proxy_ingress_cidrs
  admin_ingress_cidrs   = var.admin_ingress_cidrs
  ssh_ingress_cidrs     = var.ssh_ingress_cidrs
  http_port             = var.http_port
  https_port            = var.https_port
  enable_http_listener  = var.enable_http_listener
  enable_https_listener = var.enable_https_listener
  load_balancer_type    = var.load_balancer_type
  internal_frontend_ip  = var.internal_frontend_ip
}

module "dns" {
  source = "../../modules/azure/dns"
  count  = var.dns_zone_name == null ? 0 : 1

  zone_name                = var.dns_zone_name
  zone_resource_group_name = coalesce(var.dns_zone_resource_group_name, local.resource_group_name)
  private_zone             = var.dns_private_zone
  record_name              = coalesce(var.dns_record_name, var.stack_name)
  addresses                = [module.fleet.load_balancer_address]
  tags                     = local.tags
}
