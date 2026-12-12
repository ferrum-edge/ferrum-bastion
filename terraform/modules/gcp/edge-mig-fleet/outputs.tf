output "load_balancer_address" {
  description = "External IP of the passthrough Network Load Balancer (shared by the TCP and UDP forwarding rules)."
  value       = google_compute_address.edge.address
}

output "gateway_endpoints" {
  description = "Render-contract gateway endpoints of the enabled listeners: list of {name, address, port, protocol}."
  value = concat(
    var.enable_http_listener ? [{ name = "http", address = google_compute_address.edge.address, port = var.http_port, protocol = "TCP" }] : [],
    var.enable_https_listener ? [{ name = "https", address = google_compute_address.edge.address, port = var.https_port, protocol = "TCP" }] : [],
    local.http3_enabled ? [{ name = "http3", address = google_compute_address.edge.address, port = var.https_port, protocol = "UDP" }] : [],
  )
}

locals {
  # https://www.googleapis.com/compute/v1/projects/<p>/zones/<z>/instances/<n> -> <n>.<z>.c.<p>.internal
  inventory_hosts = sort([
    for i in data.google_compute_region_instance_group.edge.instances :
    try(format("%s.%s.c.%s.internal",
      regex("/instances/([^/]+)$", i.instance)[0],
      regex("/zones/([^/]+)/", i.instance)[0],
      regex("/projects/([^/]+)/", i.instance)[0],
    ), i.instance)
  ])
}

output "ansible_inventory" {
  description = "Group -> host list snapshot (zonal internal DNS names at apply time)."
  value = merge(
    { ferrum_edge = local.inventory_hosts },
    var.mode == "dp" ? { ferrum_dp = local.inventory_hosts } : {},
  )
}

output "instance_group_manager" {
  description = "Regional MIG self link."
  value       = google_compute_region_instance_group_manager.edge.self_link
}

output "service_account_email" {
  description = "Service account attached to the fleet."
  value       = local.sa_email
}

output "secret_references" {
  description = "Edge <NAME>_GCP -> Secret Manager reference (references, never values)."
  value       = local.secret_env
}

output "labels" {
  description = "Sanitized labels applied to labelable resources."
  value       = local.labels
}
