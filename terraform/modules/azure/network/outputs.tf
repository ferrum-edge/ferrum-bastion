output "edge_subnet_id" {
  description = "Subnet ID for the Edge instances (existing or created); null when no Edge subnet is wanted."
  value       = local.edge_subnet_id
}

output "postgres_subnet_id" {
  description = "Delegated PostgreSQL subnet ID (existing or created); null when none is wanted."
  value       = local.postgres_subnet_id
}

output "vnet_id" {
  description = "Virtual network ID that holds created subnets (existing_vnet_id or the created VNet); null when only existing subnets are used."
  value       = local.vnet_id
}

output "created" {
  description = "Which network resources this module created (false means referenced or not wanted)."
  value = {
    vnet            = local.create_vnet
    edge_subnet     = local.need_edge_subnet
    postgres_subnet = local.need_pg_subnet
    nat_gateway     = local.need_edge_subnet && var.create_nat_gateway
  }
}

output "nat_public_ip" {
  description = "Egress public IP of the created NAT gateway (null when none was created)."
  value       = try(azurerm_public_ip.nat[0].ip_address, null)
}
