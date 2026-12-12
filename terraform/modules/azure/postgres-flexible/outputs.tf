output "server_id" {
  description = "Flexible server resource ID."
  value       = azurerm_postgresql_flexible_server.this.id
}

output "fqdn" {
  description = "Server FQDN (resolves to the private IP through the private DNS zone)."
  value       = azurerm_postgresql_flexible_server.this.fqdn
}

output "database_name" {
  description = "Database created for Ferrum Edge."
  value       = azurerm_postgresql_flexible_server_database.ferrum.name
}

output "private_dns_zone_id" {
  description = "Private DNS zone used by the server (created or existing)."
  value       = local.create_dns_zone ? azurerm_private_dns_zone.postgres[0].id : var.private_dns_zone_id
}

output "database_url_secret_ref" {
  description = "Key Vault URL of the FERRUM_DB_URL secret (Edge _AZURE grammar https://<vault>/secrets/<name>). Written by this module only when write_database_url_secret is true; otherwise populate it out of band. Null without key_vault_id."
  value       = var.key_vault_id == null ? null : "${local.key_vault_uri}/secrets/${var.database_url_secret_name}"
}

output "database_url_secret_name" {
  description = "Key Vault secret name for FERRUM_DB_URL (use as edge_secrets.FERRUM_DB_URL in the fleet)."
  value       = var.database_url_secret_name
}

output "admin_password_secret_ref" {
  description = "Key Vault URL of the generated administrator password (null when not stored)."
  value       = local.write_admin_secret ? "${local.key_vault_uri}/secrets/${local.admin_password_secret_name}" : null
}
