output "load_balancer_address" {
  description = "Frontend IP of the load balancer (public or private)."
  value       = local.lb_address
}

output "gateway_endpoints" {
  description = "Render-contract gateway endpoints of the enabled listeners: list of {name, address, port, protocol}."
  value = concat(
    var.enable_http_listener ? [{ name = "http", address = local.lb_address, port = var.http_port, protocol = "TCP" }] : [],
    var.enable_https_listener ? [{ name = "https", address = local.lb_address, port = var.https_port, protocol = "TCP" }] : [],
    local.http3_enabled ? [{ name = "http3", address = local.lb_address, port = var.https_port, protocol = "UDP" }] : [],
  )
}

output "ansible_inventory" {
  description = "Group -> host list snapshot (private IPs at apply time)."
  value = merge(
    { ferrum_edge = sort([for i in data.azurerm_virtual_machine_scale_set.edge.instances : i.private_ip_address]) },
    var.mode == "dp" ? { ferrum_dp = sort([for i in data.azurerm_virtual_machine_scale_set.edge.instances : i.private_ip_address]) } : {},
  )
}

output "scale_set_id" {
  description = "Scale set resource ID."
  value       = azurerm_linux_virtual_machine_scale_set.edge.id
}

output "scale_set_name" {
  description = "Scale set name."
  value       = azurerm_linux_virtual_machine_scale_set.edge.name
}

output "identity" {
  description = "User-assigned managed identity of the fleet."
  value = {
    id           = local.identity_id
    principal_id = local.identity_principal_id
    client_id    = local.identity_client_id
  }
}

output "network_security_group_id" {
  description = "NSG attached to the scale set NICs."
  value       = azurerm_network_security_group.edge.id
}

output "secret_references" {
  description = "Edge base variable -> Key Vault secret URL (references, never values)."
  value       = local.secret_references
}
