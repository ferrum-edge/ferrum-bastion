output "fqdn" {
  description = "Fully qualified name of the record."
  value       = var.private_zone ? azurerm_private_dns_a_record.edge[0].fqdn : azurerm_dns_a_record.edge[0].fqdn
}
