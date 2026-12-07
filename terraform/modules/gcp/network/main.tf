# GCP network for Ferrum Edge: brownfield first.
#
# Existing VPC/subnetwork self links are referenced and never modified. Missing pieces are
# created minimally: a custom-mode VPC, one regional subnetwork with Private Google Access
# (Secret Manager without NAT), and Cloud NAT so instances without external IPs can download
# the pinned release binary.

locals {
  create_network    = var.existing_network_self_link == null
  create_subnetwork = var.existing_subnetwork_self_link == null && var.create_subnetwork
  create_nat        = coalesce(var.create_cloud_nat, local.create_subnetwork)

  network_self_link    = local.create_network ? google_compute_network.this[0].self_link : var.existing_network_self_link
  subnetwork_self_link = local.create_subnetwork ? google_compute_subnetwork.this[0].self_link : var.existing_subnetwork_self_link

}

resource "google_compute_network" "this" {
  #checkov:skip=CKV2_GCP_18:A VPC created here has only GCP's implied rules (deny all ingress) and no default-allow rules; the fleet module defines its own service-account-scoped firewall rules on this network.
  count = local.create_network ? 1 : 0

  project                 = var.project_id
  name                    = "${var.name_prefix}-vpc"
  auto_create_subnetworks = false
  routing_mode            = "REGIONAL"
}

resource "google_compute_subnetwork" "this" {
  count = local.create_subnetwork ? 1 : 0

  project                  = var.project_id
  region                   = var.region
  name                     = "${var.name_prefix}-edge"
  network                  = local.network_self_link
  ip_cidr_range            = var.subnet_cidr
  private_ip_google_access = true

  dynamic "log_config" {
    for_each = var.flow_log_sampling > 0 ? [1] : []
    content {
      aggregation_interval = "INTERVAL_5_SEC"
      flow_sampling        = var.flow_log_sampling
      metadata             = "INCLUDE_ALL_METADATA"
    }
  }

  lifecycle {
    precondition {
      condition     = !(var.existing_network_self_link == null && var.existing_subnetwork_self_link != null)
      error_message = "existing_subnetwork_self_link needs existing_network_self_link."
    }
  }
}

resource "google_compute_router" "nat" {
  count = local.create_nat ? 1 : 0

  project = var.project_id
  region  = var.region
  name    = "${var.name_prefix}-nat"
  network = local.network_self_link
}

resource "google_compute_router_nat" "this" {
  count = local.create_nat ? 1 : 0

  project                            = var.project_id
  region                             = var.region
  name                               = "${var.name_prefix}-nat"
  router                             = google_compute_router.nat[0].name
  nat_ip_allocate_option             = "AUTO_ONLY"
  source_subnetwork_ip_ranges_to_nat = "LIST_OF_SUBNETWORKS"

  subnetwork {
    name                    = local.subnetwork_self_link
    source_ip_ranges_to_nat = ["ALL_IP_RANGES"]
  }

  log_config {
    enable = true
    filter = "ERRORS_ONLY"
  }

  lifecycle {
    precondition {
      condition     = local.subnetwork_self_link != null
      error_message = "Cloud NAT needs a subnetwork (existing_subnetwork_self_link or create_subnetwork = true)."
    }
  }
}
