# Render-contract outputs (docs/architecture/render-contract.md section 5).

output "gateway_endpoints" {
  description = "List of {name, address, port, protocol} for the passthrough Network Load Balancer."
  value       = module.fleet.gateway_endpoints
}

output "database_url_secret_ref" {
  description = "Secret Manager reference of FERRUM_DB_URL used by the fleet (null outside database mode). A reference, never the value."
  value       = lookup(module.fleet.secret_references, "FERRUM_DB_URL_GCP", null)
}

output "ansible_inventory" {
  description = "Group -> host list (zonal internal DNS names at apply time)."
  value       = module.fleet.ansible_inventory
}

# Additional outputs.

output "dns_fqdn" {
  description = "FQDN of the optional DNS record."
  value       = try(module.dns[0].fqdn, null)
}

output "service_account_email" {
  description = "Fleet service account."
  value       = module.fleet.service_account_email
}

output "network_created" {
  description = "Which network resources this blueprint created."
  value       = module.network.created
}

output "labels" {
  description = "Labels before GCP sanitization (labels plus ownership labels)."
  value       = local.labels
}
