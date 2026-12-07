# Optional A record for the Edge load balancer in an existing Cloud DNS managed zone. The zone is
# referenced, never created or modified (ownership: referenced).

resource "google_dns_record_set" "edge" {
  project      = var.project_id
  managed_zone = var.managed_zone
  name         = var.record_name
  type         = "A"
  ttl          = var.ttl
  rrdatas      = var.addresses
}
