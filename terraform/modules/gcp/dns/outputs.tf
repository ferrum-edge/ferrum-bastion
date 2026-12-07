output "fqdn" {
  description = "Record name without the trailing dot."
  value       = trimsuffix(google_dns_record_set.edge.name, ".")
}
