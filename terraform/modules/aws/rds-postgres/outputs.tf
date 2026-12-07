output "identifier" {
  description = "DB instance identifier."
  value       = aws_db_instance.this.identifier
}

output "arn" {
  description = "DB instance ARN."
  value       = aws_db_instance.this.arn
}

output "address" {
  description = "Hostname of the DB instance (use it in the URL with sslmode verify-full)."
  value       = aws_db_instance.this.address
}

output "port" {
  description = "Database port."
  value       = aws_db_instance.this.port
}

output "db_name" {
  description = "Initial database name."
  value       = aws_db_instance.this.db_name
}

output "master_username" {
  description = "Master user name (administration only; create a dedicated user for Edge)."
  value       = aws_db_instance.this.username
}

output "master_user_secret_arn" {
  description = "ARN of the RDS-managed Secrets Manager secret holding the master credentials (JSON username/password; rotated by RDS)."
  value       = one(aws_db_instance.this.master_user_secret[*].secret_arn)
}

output "security_group_id" {
  description = "Database security group."
  value       = aws_security_group.db.id
}

output "database_url_secret_arn" {
  description = "ARN of the (initially empty) secret that must hold Edge's full postgres:// URL; use it as FERRUM_DB_URL_AWS. null when create_url_secret = false."
  value       = one(aws_secretsmanager_secret.url[*].arn)
}

output "url_secret_kms_key_arn" {
  description = "KMS key of the URL secret (null = aws/secretsmanager)."
  value       = var.url_secret_kms_key_arn
}

output "database_url_template" {
  description = "Shape of the URL to store in the URL secret (placeholders in <>; percent-encode the password)."
  value       = "postgres://<edge_user>:<percent-encoded-password>@${aws_db_instance.this.address}:${aws_db_instance.this.port}/${aws_db_instance.this.db_name}"
}
