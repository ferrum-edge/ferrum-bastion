# Azure network for Ferrum Edge: brownfield first.
#
# Precedence per subnet: an existing subnet ID wins; otherwise the subnet is created in the
# existing virtual network (existing_vnet_id) or, if none is given, in a new minimal VNet.
# A NAT gateway is attached only to an Edge subnet this module created, because instances
# have no public IPs by default and still need egress (release binary download, Key Vault).

locals {
  need_edge_subnet = var.existing_edge_subnet_id == null && var.create_edge_subnet
  need_pg_subnet   = var.existing_postgres_subnet_id == null && var.create_postgres_subnet
  create_vnet      = (local.need_edge_subnet || local.need_pg_subnet) && var.existing_vnet_id == null

  # /subscriptions/<sub>/resourceGroups/<rg>/providers/Microsoft.Network/virtualNetworks/<name>
  existing_vnet_parts = var.existing_vnet_id == null ? [] : split("/", var.existing_vnet_id)

  vnet_name = local.create_vnet ? azurerm_virtual_network.this[0].name : (
    length(local.existing_vnet_parts) == 9 ? local.existing_vnet_parts[8] : null
  )
  vnet_resource_group = local.create_vnet ? var.resource_group_name : (
    length(local.existing_vnet_parts) == 9 ? local.existing_vnet_parts[4] : null
  )
  vnet_id = local.create_vnet ? azurerm_virtual_network.this[0].id : var.existing_vnet_id

  edge_subnet_id     = var.existing_edge_subnet_id != null ? var.existing_edge_subnet_id : try(azurerm_subnet.edge[0].id, null)
  postgres_subnet_id = var.existing_postgres_subnet_id != null ? var.existing_postgres_subnet_id : try(azurerm_subnet.postgres[0].id, null)
}

resource "azurerm_virtual_network" "this" {
  count = local.create_vnet ? 1 : 0

  name                = "${var.name_prefix}-vnet"
  resource_group_name = var.resource_group_name
  location            = var.location
  address_space       = var.vnet_address_space
  tags                = var.tags
}

resource "azurerm_subnet" "edge" {
  count = local.need_edge_subnet ? 1 : 0

  name                 = "${var.name_prefix}-edge"
  resource_group_name  = local.vnet_resource_group
  virtual_network_name = local.vnet_name
  address_prefixes     = [var.edge_subnet_prefix]

  # Private subnet: no implicit outbound access; egress goes through the NAT gateway below
  # (or the customer's own egress path when the subnet already exists).
  default_outbound_access_enabled = false

  lifecycle {
    precondition {
      condition     = local.vnet_name != null && local.vnet_resource_group != null
      error_message = "existing_vnet_id must be a full virtual network resource ID (/subscriptions/<id>/resourceGroups/<rg>/providers/Microsoft.Network/virtualNetworks/<name>)."
    }
  }
}

resource "azurerm_subnet" "postgres" {
  count = local.need_pg_subnet ? 1 : 0

  name                            = "${var.name_prefix}-postgres"
  resource_group_name             = local.vnet_resource_group
  virtual_network_name            = local.vnet_name
  address_prefixes                = [var.postgres_subnet_prefix]
  default_outbound_access_enabled = false

  delegation {
    name = "postgres-flexible"

    service_delegation {
      name    = "Microsoft.DBforPostgreSQL/flexibleServers"
      actions = ["Microsoft.Network/virtualNetworks/subnets/join/action"]
    }
  }

  lifecycle {
    precondition {
      condition     = local.vnet_name != null && local.vnet_resource_group != null
      error_message = "existing_vnet_id must be a full virtual network resource ID."
    }
  }
}

resource "azurerm_public_ip" "nat" {
  count = local.need_edge_subnet && var.create_nat_gateway ? 1 : 0

  name                = "${var.name_prefix}-nat"
  resource_group_name = var.resource_group_name
  location            = var.location
  allocation_method   = "Static"
  sku                 = "Standard"
  tags                = var.tags
}

resource "azurerm_nat_gateway" "this" {
  count = local.need_edge_subnet && var.create_nat_gateway ? 1 : 0

  name                    = "${var.name_prefix}-nat"
  resource_group_name     = var.resource_group_name
  location                = var.location
  sku_name                = "Standard"
  idle_timeout_in_minutes = 4
  tags                    = var.tags
}

resource "azurerm_nat_gateway_public_ip_association" "this" {
  count = local.need_edge_subnet && var.create_nat_gateway ? 1 : 0

  nat_gateway_id       = azurerm_nat_gateway.this[0].id
  public_ip_address_id = azurerm_public_ip.nat[0].id
}

resource "azurerm_subnet_nat_gateway_association" "edge" {
  count = local.need_edge_subnet && var.create_nat_gateway ? 1 : 0

  subnet_id      = azurerm_subnet.edge[0].id
  nat_gateway_id = azurerm_nat_gateway.this[0].id
}
