# Optional A record for the Edge load balancer in an existing Cloud DNS managed zone. The zone is
# referenced, never created or modified (ownership: referenced). google_dns_record_set is
# authoritative for its name and type: Bastion does not check the zone first, an A record set
# already named record_name is replaced on apply, and destroy deletes the record set. So the
# record is created only with replaces_existing = true (fail closed).

resource "google_dns_record_set" "edge" {
  project      = var.project_id
  managed_zone = var.managed_zone
  name         = var.record_name
  type         = "A"
  ttl          = var.ttl
  rrdatas      = var.addresses
}
