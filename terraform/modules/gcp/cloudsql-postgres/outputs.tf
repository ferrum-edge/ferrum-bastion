output "instance_name" {
  description = "Cloud SQL instance name."
  value       = google_sql_database_instance.this.name
}

output "connection_name" {
  description = "Instance connection name (project:region:instance)."
  value       = google_sql_database_instance.this.connection_name
}

output "private_ip_address" {
  description = "Private IP of the instance."
  value       = google_sql_database_instance.this.private_ip_address
}

output "database_name" {
  description = "Database created for Ferrum Edge."
  value       = google_sql_database.ferrum.name
}

output "database_url_secret_ref" {
  description = "Secret Manager reference of FERRUM_DB_URL in Edge's _GCP grammar (projects/<p>/secrets/<s>/versions/latest). Null when create_edge_user is false (create the user and secret out of band)."
  value       = var.create_edge_user ? local.db_url_secret_ref : null
}

output "database_url_secret" {
  description = "Secret ID and project, for edge_secrets.FERRUM_DB_URL in the fleet (null when not created)."
  value       = var.create_edge_user ? { project = var.project_id, secret = var.database_url_secret_id } : null
}

output "server_ca_cert_pem" {
  description = "Cloud SQL server CA certificate (public; the provider marks it sensitive). Pass to the fleet's database_ca_cert_pem for FERRUM_DB_TLS_MODE=verify-ca."
  value       = try(google_sql_database_instance.this.server_ca_cert[0].cert, null)
  sensitive   = true
}
