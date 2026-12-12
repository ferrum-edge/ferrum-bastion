# Render-contract outputs (docs/architecture/render-contract.md section 5).

output "gateway_endpoints" {
  description = "None: this blueprint provisions no gateway."
  value       = []
}

output "database_url_secret_ref" {
  description = "Secret Manager reference of FERRUM_DB_URL (projects/<p>/secrets/<s>/versions/latest); a reference, never the value."
  value       = module.cloudsql.database_url_secret_ref
}

output "ansible_inventory" {
  description = "None: a managed database has no hosts."
  value       = {}
}

# Additional outputs.

output "database_url_secret" {
  description = "{project, secret} to use as edge_secrets.FERRUM_DB_URL in gcp-mig-fleet."
  value       = module.cloudsql.database_url_secret
}

output "private_ip_address" {
  description = "Private IP of the instance."
  value       = module.cloudsql.private_ip_address
}

output "connection_name" {
  description = "Instance connection name."
  value       = module.cloudsql.connection_name
}

output "server_ca_cert_pem" {
  description = "Server CA (public certificate) for the fleet's database_ca_cert_pem (verify-ca)."
  value       = module.cloudsql.server_ca_cert_pem
  sensitive   = true
}

output "network_self_link" {
  description = "VPC the instance is reachable from."
  value       = module.network.network_self_link
}

output "network_created" {
  description = "Which network resources this blueprint created."
  value       = module.network.created
}

output "labels" {
  description = "Labels before GCP sanitization (labels plus ownership labels)."
  value       = local.labels
}
