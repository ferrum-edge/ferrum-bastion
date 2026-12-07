# Ferrum Edge fleet on a regional managed instance group behind a regional, backend-service-based
# external passthrough Network Load Balancer.
#
# Ferrum settings used here (upstream ferrum-edge v1.0.1, docs/configuration.md unless noted):
#   FERRUM_PROXY_HTTP_PORT (:127), FERRUM_PROXY_HTTPS_PORT (:128)     - listener ports
#   FERRUM_ADMIN_BIND_ADDRESS (:178, default 127.0.0.1)                - admin exposure
#   FERRUM_ADMIN_ALLOWED_CIDRS (:179; must include 127.0.0.1/32 for the local `ferrum-edge
#                               health` probe, facts: src/admin/mod.rs:1120-1131)
#   FERRUM_DB_TYPE (:240), FERRUM_DB_TLS_MODE (:372), FERRUM_DB_TLS_CA_CERT_PATH (:373)
#   <NAME>_GCP = projects/<project>/secrets/<secret>/versions/<version>
#       (FEATURES.md:356,400; resolved with Application Default Credentials, which on Compute
#        Engine come from the attached service account via the metadata server,
#        src/secrets/gcp.rs:1-6). Published binaries include the GCP backend
#        (cloud-secrets feature, .github/workflows/release.yml:259,273,441).
#   FERRUM_ENABLE_HTTP3 (:1021) is set by the common cloud-init module.

locals {
  # ---- Labels: GCP keys/values are lowercase [a-z0-9_-], at most 63 characters; keys start
  # with a letter. Values that sanitize to the same key collapse (last wins).
  labels = {
    for k, v in var.labels :
    substr(replace(replace(lower(k), "/[^a-z0-9_-]/", "_"), "/^([^a-z])/", "l$1"), 0, 63) =>
    substr(replace(lower(v), "/[^a-z0-9_-]/", "-"), 0, 63)
  }

  # ---- Secret references ----------------------------------------------------------------------
  secret_refs = {
    for env_name, s in var.edge_secrets : env_name => {
      project = coalesce(s.project, var.project_id)
      secret  = s.secret
      ref     = "projects/${coalesce(s.project, var.project_id)}/secrets/${s.secret}/versions/${s.version}"
    }
  }
  # One IAM binding per distinct secret, keyed "<project>/<secret>".
  secret_bindings = {
    for key in distinct([for r in values(local.secret_refs) : "${r.project}/${r.secret}"]) :
    key => { project = split("/", key)[0], secret = split("/", key)[1] }
  }
  secret_env = { for env_name, r in local.secret_refs : "${env_name}_GCP" => r.ref }

  # ---- Edge environment -----------------------------------------------------------------------
  admin_exposed = length(var.admin_ingress_cidrs) > 0
  db_ca_path    = "/etc/ferrum/db-ca.pem"

  edge_env = merge(
    var.edge_env,
    {
      # Port 0 disables a listener (docs/configuration.md:12-13).
      FERRUM_PROXY_HTTP_PORT  = var.enable_http_listener ? tostring(var.http_port) : "0"
      FERRUM_PROXY_HTTPS_PORT = var.enable_https_listener ? tostring(var.https_port) : "0"
    },
    local.admin_exposed ? {
      FERRUM_ADMIN_BIND_ADDRESS  = "0.0.0.0"
      FERRUM_ADMIN_ALLOWED_CIDRS = join(",", concat(["127.0.0.1/32"], var.admin_ingress_cidrs))
    } : {},
    var.mode == "database" ? {
      FERRUM_DB_TYPE     = var.database_type
      FERRUM_DB_TLS_MODE = var.database_tls_mode
    } : {},
    var.mode == "database" && var.database_ca_cert_pem != null ? {
      FERRUM_DB_TLS_CA_CERT_PATH = local.db_ca_path
    } : {},
  )

  all_setting_names = concat(keys(var.edge_env), keys(var.edge_secrets))
  has_frontend_tls = (
    length([for k in local.all_setting_names : k if can(regex("^FERRUM_FRONTEND_TLS_CERT_(PATH|SOURCE)$", k))]) > 0 &&
    length([for k in local.all_setting_names : k if can(regex("^FERRUM_FRONTEND_TLS_KEY_(PATH|SOURCE)$", k))]) > 0
  )

  # ---- Listeners: only enabled ones get a forwarding-rule port, a firewall port and an endpoint
  proxy_tcp_ports = concat(
    var.enable_http_listener ? [var.http_port] : [],
    var.enable_https_listener ? [var.https_port] : [],
  )
  http3_enabled = var.enable_http3 && var.enable_https_listener
  # Health checks connect to the HTTP listener, or to the HTTPS listener when HTTP is off.
  health_check_port = var.enable_http_listener ? var.http_port : var.https_port

  # ---- Host additions merged into the common cloud-init document ------------------------------
  low_port_floor = length(local.proxy_tcp_ports) > 0 ? min(local.proxy_tcp_ports...) : 1024
  needs_low_port = local.low_port_floor < 1024

  gcp_write_files = concat(
    local.needs_low_port ? [{
      path        = "/etc/sysctl.d/60-ferrum-edge-ports.conf"
      owner       = "root:root"
      permissions = "0644"
      content     = "# Lets the unprivileged ferrum user bind the public proxy ports directly (passthrough NLB).\nnet.ipv4.ip_unprivileged_port_start = ${local.low_port_floor}\n"
    }] : [],
    var.mode == "database" && var.database_ca_cert_pem != null ? [{
      path        = local.db_ca_path
      owner       = "root:root"
      permissions = "0644"
      content     = var.database_ca_cert_pem
    }] : [],
  )

  gcp_cloud_config = merge(
    local.needs_low_port ? {
      bootcmd = [["sysctl", "-w", "net.ipv4.ip_unprivileged_port_start=${local.low_port_floor}"]]
    } : {},
    length(local.gcp_write_files) > 0 ? { write_files = local.gcp_write_files } : {},
  )

  # Google health-check probe ranges (regional passthrough NLB and autohealing).
  health_check_ranges = ["35.191.0.0/16", "130.211.0.0/22", "209.85.152.0/22", "209.85.204.0/22"]
  iap_range           = "35.235.240.0/20"

  sa_email = var.existing_service_account_email != null ? var.existing_service_account_email : google_service_account.edge[0].email

  # Regional MIG proactive updates need surge >= number of zones (GCP default spreads over 3).
  zone_count = max(3, length(var.distribution_zones))
}

# ---------------------------------------------------------------------------------------------
# Identity: dedicated service account, Secret Manager access only on declared secrets
# ---------------------------------------------------------------------------------------------

resource "google_service_account" "edge" {
  count = var.existing_service_account_email == null ? 1 : 0

  project      = var.project_id
  account_id   = "${var.name_prefix}-edge"
  display_name = "Ferrum Edge fleet ${var.name_prefix}"
  description  = "Ferrum Bastion: reads only the Secret Manager secrets declared for this fleet."
}

# IAM on each secret resource, never project-wide.
resource "google_secret_manager_secret_iam_member" "edge" {
  for_each = local.secret_bindings

  project   = each.value.project
  secret_id = each.value.secret
  role      = "roles/secretmanager.secretAccessor"
  member    = "serviceAccount:${local.sa_email}"
}

# ---------------------------------------------------------------------------------------------
# Cloud-init: common Edge install (shared with AWS/Azure) + GCP host additions
# ---------------------------------------------------------------------------------------------

module "cloud_init" {
  source = "../../common/edge-cloud-init"

  ferrum_edge_version = var.ferrum_edge_version
  binary_url_base     = var.ferrum_edge_binary_url_base
  binary_sha256       = var.ferrum_edge_binary_sha256
  mode                = var.mode
  namespace           = var.namespace
  env                 = local.edge_env
  secret_env          = local.secret_env
  resources_yaml      = var.resources_yaml
  enable_http3        = local.http3_enabled
  stack_name          = var.stack_name
  environment         = var.environment
}

data "cloudinit_config" "edge" {
  gzip          = false
  base64_encode = false

  part {
    filename     = "ferrum-edge.cfg"
    content_type = "text/cloud-config"
    content      = module.cloud_init.user_data
  }

  dynamic "part" {
    for_each = length(local.gcp_cloud_config) > 0 ? [1] : []
    content {
      filename     = "ferrum-edge-gcp.cfg"
      content_type = "text/cloud-config"
      merge_type   = "list(append)+dict(no_replace,recurse_list)+str()"
      content      = "#cloud-config\n${yamlencode(local.gcp_cloud_config)}"
    }
  }
}

# ---------------------------------------------------------------------------------------------
# Instance template and regional MIG
# ---------------------------------------------------------------------------------------------

resource "google_compute_instance_template" "edge" {
  project      = var.project_id
  name_prefix  = "${var.name_prefix}-edge-"
  machine_type = var.machine_type
  region       = var.region
  labels       = local.labels

  can_ip_forward = false

  disk {
    boot         = true
    auto_delete  = true
    source_image = var.source_image
    disk_type    = var.boot_disk_type
    disk_size_gb = var.boot_disk_size_gb
    labels       = local.labels

    dynamic "disk_encryption_key" {
      for_each = var.boot_disk_kms_key_self_link == null ? [] : [var.boot_disk_kms_key_self_link]
      content {
        kms_key_self_link = disk_encryption_key.value
      }
    }
  }

  # No access_config block: instances get no external IP.
  network_interface {
    subnetwork = var.subnetwork_self_link
  }

  service_account {
    email  = local.sa_email
    scopes = ["cloud-platform"] # access is governed by IAM on the secrets, not by scopes
  }

  shielded_instance_config {
    enable_secure_boot          = true
    enable_vtpm                 = true
    enable_integrity_monitoring = true
  }

  metadata = {
    user-data              = data.cloudinit_config.edge.rendered
    block-project-ssh-keys = "true"
    enable-oslogin         = "TRUE"
    serial-port-enable     = "false"
  }

  lifecycle {
    create_before_destroy = true

    precondition {
      condition     = length(setintersection(keys(var.edge_env), keys(var.edge_secrets))) == 0
      error_message = "A setting cannot be both in edge_env and edge_secrets."
    }
    precondition {
      condition     = length(module.cloud_init.missing_required_settings) == 0
      error_message = "The selected mode is missing required settings: ${join(", ", module.cloud_init.missing_required_settings)}."
    }
    precondition {
      condition     = var.enable_http_listener || var.enable_https_listener
      error_message = "Enable at least one of enable_http_listener and enable_https_listener."
    }
    precondition {
      condition     = !var.enable_https_listener || var.mode == "dp" || local.has_frontend_tls
      error_message = "enable_https_listener needs frontend TLS: FERRUM_FRONTEND_TLS_CERT_(PATH|SOURCE) and FERRUM_FRONTEND_TLS_KEY_(PATH|SOURCE) in edge_secrets or edge_env (not checked in dp mode). Edge binds the HTTPS port only with a cert and key (docs/configuration.md:12-13); otherwise set enable_https_listener = false."
    }
    precondition {
      condition     = !var.enable_http3 || var.enable_https_listener
      error_message = "enable_http3 requires enable_https_listener (QUIC runs on the HTTPS port, docs/http3.md:32-50)."
    }
    precondition {
      condition     = !var.enable_http3 || local.has_frontend_tls
      error_message = "enable_http3 needs frontend TLS material: FERRUM_FRONTEND_TLS_CERT_(PATH|SOURCE) and FERRUM_FRONTEND_TLS_KEY_(PATH|SOURCE) in edge_secrets or edge_env (docs/http3.md:47-50)."
    }
    precondition {
      condition     = var.database_tls_mode != "verify-ca" || var.database_ca_cert_pem != null
      error_message = "verify-ca needs database_ca_cert_pem (Edge refuses verify-ca without a CA, docs/configuration.md:372)."
    }
    precondition {
      condition     = length(data.cloudinit_config.edge.rendered) <= 262144
      error_message = "user-data exceeds the 256 KiB metadata value limit; move the file-mode resources document out of cloud-init."
    }
  }
}

# The load balancer and the managed instance group cannot reach the loopback-only admin API, so
# both health checks open a TCP connection to a proxy listener (HTTP, or HTTPS when HTTP is off). Readiness semantics
# (/health returning 503 while draining or DP-stale) are therefore not visible to GCP; see
# docs/providers/gcp.md for the trade-off and the opt-in alternative.
resource "google_compute_region_health_check" "lb" {
  project             = var.project_id
  region              = var.region
  name                = "${var.name_prefix}-edge-lb"
  check_interval_sec  = 5
  timeout_sec         = 5
  healthy_threshold   = 2
  unhealthy_threshold = 2

  tcp_health_check {
    port = local.health_check_port
  }

  log_config {
    enable = true
  }
}

resource "google_compute_region_health_check" "autohealing" {
  project             = var.project_id
  region              = var.region
  name                = "${var.name_prefix}-edge-autoheal"
  check_interval_sec  = 10
  timeout_sec         = 5
  healthy_threshold   = 2
  unhealthy_threshold = 3

  tcp_health_check {
    port = local.health_check_port
  }

  log_config {
    enable = true
  }
}

resource "google_compute_region_instance_group_manager" "edge" {
  project                   = var.project_id
  region                    = var.region
  name                      = "${var.name_prefix}-edge"
  base_instance_name        = "${var.name_prefix}-edge"
  target_size               = var.target_size
  distribution_policy_zones = length(var.distribution_zones) > 0 ? var.distribution_zones : null
  wait_for_instances        = var.wait_for_instances
  wait_for_instances_status = "STABLE"

  version {
    name              = "edge-${var.ferrum_edge_version}"
    instance_template = google_compute_instance_template.edge.id
  }

  dynamic "named_port" {
    for_each = var.enable_http_listener ? [var.http_port] : []
    content {
      name = "http"
      port = named_port.value
    }
  }

  dynamic "named_port" {
    for_each = var.enable_https_listener ? [var.https_port] : []
    content {
      name = "https"
      port = named_port.value
    }
  }

  auto_healing_policies {
    health_check      = google_compute_region_health_check.autohealing.id
    initial_delay_sec = var.autohealing_initial_delay_sec
  }

  # Rolling replacement: new instances come up before old ones are removed.
  update_policy {
    type                         = "PROACTIVE"
    minimal_action               = "REPLACE"
    replacement_method           = "SUBSTITUTE"
    instance_redistribution_type = "PROACTIVE"
    max_surge_fixed              = local.zone_count
    max_unavailable_fixed        = 0
  }

  depends_on = [google_secret_manager_secret_iam_member.edge]
}

# ---------------------------------------------------------------------------------------------
# Regional external passthrough Network Load Balancer (backend-service based)
# ---------------------------------------------------------------------------------------------

resource "google_compute_address" "edge" {
  project      = var.project_id
  region       = var.region
  name         = "${var.name_prefix}-edge"
  address_type = "EXTERNAL"
  network_tier = var.network_tier
  labels       = local.labels
}

resource "google_compute_region_backend_service" "tcp" {
  project                         = var.project_id
  region                          = var.region
  name                            = "${var.name_prefix}-edge-tcp"
  protocol                        = "TCP"
  load_balancing_scheme           = "EXTERNAL"
  health_checks                   = [google_compute_region_health_check.lb.id]
  session_affinity                = "NONE"
  connection_draining_timeout_sec = 110 # Edge drain budget (catalog shutdown.recommendedGraceSeconds)

  backend {
    group          = google_compute_region_instance_group_manager.edge.instance_group
    balancing_mode = "CONNECTION"
  }

  log_config {
    enable      = true
    sample_rate = 1.0
  }
}

# A UDP forwarding rule needs a UDP backend service. CLIENT_IP affinity keeps a client's QUIC
# flows on one instance across source-port rebinding; QUIC connection migration to a new client
# IP is not preserved across instances.
resource "google_compute_region_backend_service" "udp" {
  count = local.http3_enabled ? 1 : 0

  project                         = var.project_id
  region                          = var.region
  name                            = "${var.name_prefix}-edge-udp"
  protocol                        = "UDP"
  load_balancing_scheme           = "EXTERNAL"
  health_checks                   = [google_compute_region_health_check.lb.id]
  session_affinity                = "CLIENT_IP"
  connection_draining_timeout_sec = 110

  backend {
    group          = google_compute_region_instance_group_manager.edge.instance_group
    balancing_mode = "CONNECTION"
  }

  log_config {
    enable      = true
    sample_rate = 1.0
  }
}

resource "google_compute_forwarding_rule" "tcp" {
  count = length(local.proxy_tcp_ports) > 0 ? 1 : 0

  project               = var.project_id
  region                = var.region
  name                  = "${var.name_prefix}-edge-tcp"
  ip_address            = google_compute_address.edge.address
  ip_protocol           = "TCP"
  ports                 = [for p in local.proxy_tcp_ports : tostring(p)]
  backend_service       = google_compute_region_backend_service.tcp.id
  load_balancing_scheme = "EXTERNAL"
  network_tier          = var.network_tier
  labels                = local.labels
}

# The TCP forwarding rule and the proxy firewall gained count with enable_http_listener and
# enable_https_listener; keep existing state.
moved {
  from = google_compute_forwarding_rule.tcp
  to   = google_compute_forwarding_rule.tcp[0]
}

moved {
  from = google_compute_firewall.proxy
  to   = google_compute_firewall.proxy[0]
}

resource "google_compute_forwarding_rule" "udp" {
  count = local.http3_enabled ? 1 : 0

  project               = var.project_id
  region                = var.region
  name                  = "${var.name_prefix}-edge-udp"
  ip_address            = google_compute_address.edge.address
  ip_protocol           = "UDP"
  ports                 = [tostring(var.https_port)]
  backend_service       = google_compute_region_backend_service.udp[0].id
  load_balancing_scheme = "EXTERNAL"
  network_tier          = var.network_tier
  labels                = local.labels
}

# ---------------------------------------------------------------------------------------------
# Firewall (targets the fleet service account, not network tags)
# ---------------------------------------------------------------------------------------------

# Exists only with an enabled listener (a firewall rule needs an allow block, and a tcp allow
# without ports would open every port).
resource "google_compute_firewall" "proxy" {
  count = length(local.proxy_tcp_ports) > 0 ? 1 : 0

  project                 = var.project_id
  name                    = "${var.name_prefix}-edge-proxy"
  description             = "Clients to the enabled Edge proxy listeners (passthrough NLB keeps client source IPs)."
  network                 = var.network_self_link
  direction               = "INGRESS"
  priority                = var.firewall_priority
  source_ranges           = var.proxy_ingress_cidrs
  target_service_accounts = [local.sa_email]

  allow {
    protocol = "tcp"
    ports    = [for p in local.proxy_tcp_ports : tostring(p)]
  }

  dynamic "allow" {
    for_each = local.http3_enabled ? [1] : []
    content {
      protocol = "udp"
      ports    = [tostring(var.https_port)]
    }
  }

  log_config {
    metadata = "INCLUDE_ALL_METADATA"
  }
}

resource "google_compute_firewall" "health_checks" {
  project                 = var.project_id
  name                    = "${var.name_prefix}-edge-hc"
  description             = "Google health checkers to the health-checked proxy port only."
  network                 = var.network_self_link
  direction               = "INGRESS"
  priority                = var.firewall_priority
  source_ranges           = local.health_check_ranges
  target_service_accounts = [local.sa_email]

  allow {
    protocol = "tcp"
    ports    = [tostring(local.health_check_port)]
  }

  log_config {
    metadata = "INCLUDE_ALL_METADATA"
  }
}

resource "google_compute_firewall" "admin" {
  count = local.admin_exposed ? 1 : 0

  project                 = var.project_id
  name                    = "${var.name_prefix}-edge-admin"
  description             = "Operators to the Edge admin API (prefer admin TLS on 9443)."
  network                 = var.network_self_link
  direction               = "INGRESS"
  priority                = var.firewall_priority
  source_ranges           = var.admin_ingress_cidrs
  target_service_accounts = [local.sa_email]

  allow {
    protocol = "tcp"
    ports    = [for p in var.admin_ports : tostring(p)]
  }

  log_config {
    metadata = "INCLUDE_ALL_METADATA"
  }
}

resource "google_compute_firewall" "iap_ssh" {
  count = var.enable_iap_ssh ? 1 : 0

  project                 = var.project_id
  name                    = "${var.name_prefix}-edge-iap-ssh"
  description             = "SSH through Identity-Aware Proxy TCP forwarding only."
  network                 = var.network_self_link
  direction               = "INGRESS"
  priority                = var.firewall_priority
  source_ranges           = [local.iap_range]
  target_service_accounts = [local.sa_email]

  allow {
    protocol = "tcp"
    ports    = ["22"]
  }

  log_config {
    metadata = "INCLUDE_ALL_METADATA"
  }
}

# Explicit denies beat broad brownfield allows such as default-allow-internal (priority 65534).
resource "google_compute_firewall" "deny_admin_ssh" {
  project                 = var.project_id
  name                    = "${var.name_prefix}-edge-deny-admin-ssh"
  description             = "Deny the Edge admin ports and SSH unless an allow rule above matches."
  network                 = var.network_self_link
  direction               = "INGRESS"
  priority                = var.firewall_priority + 100
  source_ranges           = ["0.0.0.0/0"]
  target_service_accounts = [local.sa_email]

  deny {
    protocol = "tcp"
    ports    = concat([for p in var.admin_ports : tostring(p)], ["22"])
  }

  log_config {
    metadata = "INCLUDE_ALL_METADATA"
  }
}

# Snapshot of the instances for the Ansible verify/upgrade playbooks; autoscaled or long-lived
# fleets should use the google.cloud.gcp_compute dynamic inventory filtered by labels.
data "google_compute_region_instance_group" "edge" {
  self_link = google_compute_region_instance_group_manager.edge.instance_group
}
