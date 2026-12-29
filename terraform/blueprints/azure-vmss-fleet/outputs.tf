# Render-contract outputs (docs/architecture/render-contract.md section 5).

output "gateway_endpoints" {
  description = "List of {name, address, port, protocol} for the Edge load balancer."
  value       = module.fleet.gateway_endpoints
}

output "database_url_secret_ref" {
  description = "Key Vault reference of FERRUM_DB_URL used by the fleet (null outside database mode). A reference, never the value."
  value       = lookup(module.fleet.secret_references, "FERRUM_DB_URL", null)
}

output "ansible_inventory" {
  description = "Group -> host list (private IPs at apply time)."
  value       = module.fleet.ansible_inventory
}

# Additional outputs.

output "dns_fqdn" {
  description = "FQDN of the optional DNS record."
  value       = try(module.dns[0].fqdn, null)
}

output "identity" {
  description = "Fleet managed identity (principal and client IDs)."
  value       = module.fleet.identity
}

output "network_created" {
  description = "Which network resources this blueprint created."
  value       = module.network.created
}

output "scale_set_name" {
  description = "Scale set name."
  value       = module.fleet.scale_set_name
}

output "tags" {
  description = "Tags applied to every resource that supports them (labels plus ownership tags)."
  value       = local.tags
}
