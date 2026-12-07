# Optional A record for the Edge load balancer in an existing Azure DNS zone. The zone itself is
# referenced, never created or modified (ownership: referenced).

resource "azurerm_dns_a_record" "edge" {
  count = var.private_zone ? 0 : 1

  name                = var.record_name
  zone_name           = var.zone_name
  resource_group_name = var.zone_resource_group_name
  ttl                 = var.ttl
  records             = var.addresses
  tags                = var.tags
}

resource "azurerm_private_dns_a_record" "edge" {
  count = var.private_zone ? 1 : 0

  name                = var.record_name
  zone_name           = var.zone_name
  resource_group_name = var.zone_resource_group_name
  ttl                 = var.ttl
  records             = var.addresses
  tags                = var.tags
}
