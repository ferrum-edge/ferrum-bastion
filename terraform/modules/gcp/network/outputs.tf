output "network_self_link" {
  description = "VPC self link (existing or created)."
  value       = local.network_self_link
}

output "subnetwork_self_link" {
  description = "Subnetwork self link (existing or created)."
  value       = local.subnetwork_self_link
}

output "created" {
  description = "Which network resources this module created."
  value = {
    network    = local.create_network
    subnetwork = local.create_subnetwork
    cloud_nat  = local.create_nat
  }
}
