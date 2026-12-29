# Render-contract outputs (docs/architecture/render-contract.md section 5): gateway_endpoints,
# database_url_secret_ref, ansible_inventory. ferrum-bastion reads gateway_endpoints and, for the
# owner check before an apply or destroy, labels. Everything else is for the operator.

output "gateway_endpoints" {
  description = "List of {name, address, port, protocol}. address is the first DNS record when dns_record_names is set, else the NLB DNS name."
  value = [
    for e in module.fleet.gateway_endpoints : merge(e, {
      address = length(var.dns_record_names) > 0 ? module.dns[0].fqdns[0] : e.address
    })
  ]
}

output "database_url_secret_ref" {
  description = "Provider-native reference (Secrets Manager ARN) of the secret holding Edge's full database URL; use as FERRUM_DB_URL_AWS. Never the value. null without a database."
  value       = local.database_url_secret_arn
}

output "ansible_inventory" {
  description = "Group -> hosts (instance IDs for the community.aws.aws_ssm connection plugin, or private IPs). Snapshot at the last refresh: the Auto Scaling group changes membership."
  value = merge(
    { ferrum_edge = var.ansible_host_attribute == "instance_id" ? module.fleet.instance_ids : module.fleet.instance_private_ips },
    var.edge_mode == "dp" ? { ferrum_dp = var.ansible_host_attribute == "instance_id" ? module.fleet.instance_ids : module.fleet.instance_private_ips } : {},
  )
}

output "labels" {
  description = "Tags applied to every resource that supports them (provider default_tags and launch template tag specifications)."
  value       = local.labels
}

output "lb_dns_name" {
  description = "NLB DNS name."
  value       = module.fleet.lb_dns_name
}

output "autoscaling_group_name" {
  description = "Auto Scaling group (start an instance refresh here to roll the fleet)."
  value       = module.fleet.autoscaling_group_name
}

output "instance_role_arn" {
  description = "Instance role of the fleet."
  value       = module.fleet.instance_role_arn
}

output "security_group_ids" {
  description = "fleet, admin and lb security group IDs."
  value       = module.fleet.security_group_ids
}

output "vpc_id" {
  description = "VPC used (created or referenced)."
  value       = module.network.vpc_id
}

output "network_created" {
  description = "true when the blueprint created the VPC (ownership managed)."
  value       = module.network.created
}

output "database_master_user_secret_arn" {
  description = "RDS-managed master credential secret (administration only). null without a created database."
  value       = var.create_database ? module.database[0].master_user_secret_arn : null
}

output "database_address" {
  description = "RDS endpoint hostname. null without a created database."
  value       = var.create_database ? module.database[0].address : null
}

output "database_url_template" {
  description = "Shape of the URL to write into the URL secret. null without a created database."
  value       = var.create_database ? module.database[0].database_url_template : null
}

output "edge_env" {
  description = "Effective non-secret Edge settings on the hosts (references only)."
  value       = module.fleet.edge_env
}
