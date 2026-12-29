output "gateway_endpoints" {
  description = "Not applicable (no gateway in this blueprint); always empty."
  value       = []
}

output "database_url_secret_ref" {
  description = "Secrets Manager ARN of the secret that must hold Edge's full database URL (reference, never the value)."
  value       = module.database.database_url_secret_arn
}

output "ansible_inventory" {
  description = "Not applicable (no hosts); always empty."
  value       = {}
}

output "labels" {
  description = "Tags applied to every resource that supports them."
  value       = local.labels
}

output "database_address" {
  description = "RDS endpoint hostname."
  value       = module.database.address
}

output "database_port" {
  description = "Database port."
  value       = module.database.port
}

output "database_name" {
  description = "Database name."
  value       = module.database.db_name
}

output "database_master_user_secret_arn" {
  description = "RDS-managed master credential secret (administration only)."
  value       = module.database.master_user_secret_arn
}

output "database_security_group_id" {
  description = "Security group of the database."
  value       = module.database.security_group_id
}

output "database_url_template" {
  description = "Shape of the URL to write into the URL secret."
  value       = module.database.database_url_template
}

output "url_secret_read_policy_json" {
  description = "Least-privilege IAM policy for the role that reads the URL secret (External Secrets Operator or Edge's IRSA/Pod Identity role)."
  value       = data.aws_iam_policy_document.read_url_secret.json
}
