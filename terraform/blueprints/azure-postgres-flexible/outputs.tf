# Render-contract outputs (docs/architecture/render-contract.md section 5).

output "gateway_endpoints" {
  description = "None: this blueprint provisions no gateway."
  value       = []
}

output "database_url_secret_ref" {
  description = "Key Vault URL of the FERRUM_DB_URL secret (reference, never the value); null without key_vault_id."
  value       = module.postgres.database_url_secret_ref
}

output "ansible_inventory" {
  description = "None: a managed database has no hosts."
  value       = {}
}

# Additional outputs.

output "fqdn" {
  description = "Server FQDN (private DNS)."
  value       = module.postgres.fqdn
}

output "database_url_secret_name" {
  description = "Secret name to use as edge_secrets.FERRUM_DB_URL in azure-vmss-fleet."
  value       = module.postgres.database_url_secret_name
}

output "admin_password_secret_ref" {
  description = "Key Vault URL of the generated administrator password (null when not stored)."
  value       = module.postgres.admin_password_secret_ref
}

output "network_created" {
  description = "Which network resources this blueprint created."
  value       = module.network.created
}

output "tags" {
  description = "Tags applied to every resource that supports them (labels plus ownership tags)."
  value       = local.tags
}
