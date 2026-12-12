# Static tests for terraform/modules/gcp/edge-mig-fleet (mocked google; no cloud, no credentials).
# Run with tests/terraform/gcp/run.sh. Env assertions decode the env file the common cloud-init
# module renders, so they check what an instance would actually receive.

mock_provider "google" {
  mock_resource "google_service_account" {
    defaults = {
      email = "demo-prod-edge@ferrum-test.iam.gserviceaccount.com"
    }
  }
  mock_resource "google_compute_address" {
    defaults = {
      address = "203.0.113.20"
    }
  }
  mock_resource "google_compute_region_instance_group_manager" {
    defaults = {
      instance_group = "https://www.googleapis.com/compute/v1/projects/ferrum-test/regions/europe-west1/instanceGroups/demo-prod-edge"
      self_link      = "https://www.googleapis.com/compute/v1/projects/ferrum-test/regions/europe-west1/instanceGroupManagers/demo-prod-edge"
    }
  }
  mock_data "google_compute_region_instance_group" {
    defaults = {
      instances = [
        { instance = "https://www.googleapis.com/compute/v1/projects/ferrum-test/zones/europe-west1-b/instances/demo-prod-edge-abcd", status = "RUNNING", named_ports = [] },
      ]
    }
  }
}

variables {
  project_id           = "ferrum-test"
  region               = "europe-west1"
  name_prefix          = "demo-prod"
  network_self_link    = "https://www.googleapis.com/compute/v1/projects/ferrum-test/global/networks/corp"
  subnetwork_self_link = "https://www.googleapis.com/compute/v1/projects/ferrum-test/regions/europe-west1/subnetworks/edge"
  stack_name           = "demo"
  environment          = "prod"
  ferrum_edge_version  = "1.0.1"
  ferrum_edge_binary_sha256 = {
    x86_64  = "42864952129a03bb56ad6310cac76f7bc4e7e9ededf16dae439c8ea86c318cd6"
    aarch64 = "cb30b6188962f6f6936fe9bd49be3105110a1d71189119b1ae09b8a5c2a29a28"
  }
  proxy_ingress_cidrs = ["0.0.0.0/0"]
  # Frontend TLS for the HTTPS listener (enable_https_listener defaults to true).
  edge_env = {
    FERRUM_FRONTEND_TLS_CERT_PATH = "/etc/ferrum/tls/edge.crt"
    FERRUM_FRONTEND_TLS_KEY_PATH  = "/etc/ferrum/tls/edge.key"
  }
  labels = {
    "managed-by"          = "ferrum-bastion"
    "bastion-stack"       = "demo"
    "bastion-environment" = "prod"
  }
}

run "defaults_are_closed" {
  command = plan

  module {
    source = "../../../terraform/modules/gcp/edge-mig-fleet"
  }

  # HTTP/3 off: no UDP anywhere.
  assert {
    condition     = length(google_compute_forwarding_rule.udp) == 0 && length(google_compute_region_backend_service.udp) == 0
    error_message = "UDP forwarding rule/backend must not exist without enable_http3"
  }

  assert {
    condition     = length([for a in google_compute_firewall.proxy[0].allow : a if a.protocol == "udp"]) == 0
    error_message = "the proxy firewall must not allow UDP without enable_http3"
  }

  assert {
    condition     = google_compute_forwarding_rule.tcp[0].ip_protocol == "TCP" && toset(google_compute_forwarding_rule.tcp[0].ports) == toset(["80", "443"])
    error_message = "TCP 80/443 forwarding expected"
  }

  # Admin ingress closed.
  assert {
    condition     = length(google_compute_firewall.admin) == 0
    error_message = "no admin allow rule by default"
  }

  assert {
    condition     = toset(one(google_compute_firewall.deny_admin_ssh.deny).ports) == toset(["9000", "9443", "22"]) && google_compute_firewall.deny_admin_ssh.priority > google_compute_firewall.proxy[0].priority && google_compute_firewall.deny_admin_ssh.source_ranges == toset(["0.0.0.0/0"])
    error_message = "admin ports and SSH must be explicitly denied below the allow rules"
  }

  # Firewall rules target a fleet-specific network tag (never target_service_accounts) so reusing
  # an existing service account in a shared VPC cannot affect unrelated VMs.
  assert {
    condition     = toset(google_compute_instance_template.edge.tags) == toset(["demo-prod-edge"]) && toset(google_compute_firewall.proxy[0].target_tags) == toset(["demo-prod-edge"]) && length(coalesce(google_compute_firewall.proxy[0].target_service_accounts, [])) == 0 && toset(google_compute_firewall.health_checks.target_tags) == toset(["demo-prod-edge"]) && length(coalesce(google_compute_firewall.health_checks.target_service_accounts, [])) == 0 && toset(google_compute_firewall.deny_admin_ssh.target_tags) == toset(["demo-prod-edge"]) && length(coalesce(google_compute_firewall.deny_admin_ssh.target_service_accounts, [])) == 0
    error_message = "firewall rules must target the fleet-specific network tag, not target_service_accounts"
  }

  assert {
    condition     = !strcontains(base64decode(one([for f in yamldecode(module.cloud_init.user_data).write_files : f.content if f.path == "/etc/ferrum/ferrum-edge.env"])), "FERRUM_ADMIN_BIND_ADDRESS")
    error_message = "admin must keep its loopback default (FERRUM_ADMIN_BIND_ADDRESS unset)"
  }

  assert {
    condition     = length(google_compute_firewall.iap_ssh) == 0 && google_compute_instance_template.edge.metadata["enable-oslogin"] == "TRUE" && google_compute_instance_template.edge.metadata["block-project-ssh-keys"] == "true" && google_compute_instance_template.edge.metadata["serial-port-enable"] == "false"
    error_message = "no SSH path by default; OS Login only, no project keys, no serial port"
  }

  # Health checkers reach only the proxy HTTP port.
  assert {
    condition     = toset(one(google_compute_firewall.health_checks.allow).ports) == toset(["80"]) && contains(google_compute_firewall.health_checks.source_ranges, "35.191.0.0/16")
    error_message = "health-check firewall must be limited to the HTTP port"
  }

  # No public IPs on instances.
  assert {
    condition     = length(google_compute_instance_template.edge.network_interface[0].access_config) == 0 && length(google_compute_instance_template.edge.network_interface[0].ipv6_access_config) == 0
    error_message = "instances must not get external IPs"
  }

  assert {
    condition     = one(google_compute_instance_template.edge.shielded_instance_config).enable_secure_boot && one(google_compute_instance_template.edge.shielded_instance_config).enable_vtpm && !google_compute_instance_template.edge.can_ip_forward
    error_message = "Shielded VM on, IP forwarding off"
  }

  # No secrets declared: no Secret Manager access at all.
  assert {
    condition     = length(google_secret_manager_secret_iam_member.edge) == 0
    error_message = "no secret IAM without declared secrets"
  }

  # Labels applied.
  assert {
    condition     = google_compute_instance_template.edge.labels["managed-by"] == "ferrum-bastion" && google_compute_address.edge.labels["bastion-stack"] == "demo" && google_compute_forwarding_rule.tcp[0].labels["bastion-environment"] == "prod"
    error_message = "ownership labels must be applied"
  }

  # Edge binds the public ports directly (Alt-Svc must advertise the public port).
  assert {
    condition     = strcontains(base64decode(one([for f in yamldecode(module.cloud_init.user_data).write_files : f.content if f.path == "/etc/ferrum/ferrum-edge.env"])), "FERRUM_PROXY_HTTPS_PORT=\"443\"") && strcontains(data.cloudinit_config.edge.rendered, "net.ipv4.ip_unprivileged_port_start=80")
    error_message = "Edge must listen on the public HTTPS port"
  }

}

run "http3_opens_udp_only_when_enabled" {
  command = apply

  module {
    source = "../../../terraform/modules/gcp/edge-mig-fleet"
  }

  variables {
    enable_http3 = true
    edge_env     = {}
    edge_secrets = {
      FERRUM_FRONTEND_TLS_CERT_SOURCE = { secret = "edge-tls-cert" }
      FERRUM_FRONTEND_TLS_KEY_SOURCE  = { secret = "edge-tls-key" }
    }
  }

  assert {
    condition     = length(google_compute_forwarding_rule.udp) == 1 && google_compute_forwarding_rule.udp[0].ip_protocol == "UDP" && toset(google_compute_forwarding_rule.udp[0].ports) == toset(["443"])
    error_message = "UDP 443 forwarding rule expected with enable_http3"
  }

  assert {
    condition     = google_compute_forwarding_rule.udp[0].ip_address == google_compute_forwarding_rule.tcp[0].ip_address && google_compute_forwarding_rule.tcp[0].ip_address == "203.0.113.20"
    error_message = "TCP and UDP must share one address (Alt-Svc same-origin)"
  }

  assert {
    condition     = google_compute_region_backend_service.udp[0].protocol == "UDP" && google_compute_region_backend_service.udp[0].session_affinity == "CLIENT_IP"
    error_message = "UDP backend service with client-IP affinity"
  }

  assert {
    condition     = toset(flatten([for a in google_compute_firewall.proxy[0].allow : a.ports if a.protocol == "udp"])) == toset(["443"])
    error_message = "firewall must allow UDP 443 with enable_http3"
  }

  assert {
    condition     = strcontains(base64decode(one([for f in yamldecode(module.cloud_init.user_data).write_files : f.content if f.path == "/etc/ferrum/ferrum-edge.env"])), "FERRUM_ENABLE_HTTP3=\"true\"")
    error_message = "FERRUM_ENABLE_HTTP3 must be set"
  }

  assert {
    condition     = [for e in output.gateway_endpoints : e.protocol if e.name == "http3"] == ["UDP"]
    error_message = "gateway_endpoints must include the UDP endpoint"
  }

  assert {
    condition     = output.ansible_inventory.ferrum_edge == tolist(["demo-prod-edge-abcd.europe-west1-b.c.ferrum-test.internal"])
    error_message = "inventory uses zonal internal DNS names"
  }
}

run "http3_without_tls_is_refused" {
  command = plan

  module {
    source = "../../../terraform/modules/gcp/edge-mig-fleet"
  }

  variables {
    enable_http3 = true
    edge_env     = {}
  }

  expect_failures = [google_compute_instance_template.edge]
}

# ---- listener toggles: only enabled listeners get forwarding-rule/firewall ports and endpoints

run "both_listeners_are_wired_by_default" {
  command = plan

  module {
    source = "../../../terraform/modules/gcp/edge-mig-fleet"
  }

  assert {
    condition     = toset(flatten([for a in google_compute_firewall.proxy[0].allow : a.ports if a.protocol == "tcp"])) == toset(["80", "443"]) && one(google_compute_region_health_check.lb.tcp_health_check).port == 80 && one(google_compute_region_health_check.autohealing.tcp_health_check).port == 80
    error_message = "defaults: firewall TCP 80 and 443, health checks on 80"
  }

  assert {
    condition     = [for e in output.gateway_endpoints : e.name] == ["http", "https"]
    error_message = "defaults: http and https endpoints"
  }
}

run "https_listener_without_tls_is_refused" {
  command = plan

  module {
    source = "../../../terraform/modules/gcp/edge-mig-fleet"
  }

  variables {
    edge_env = {}
  }

  expect_failures = [google_compute_instance_template.edge]
}

run "http_only_has_no_https_ports_or_endpoint" {
  command = apply

  module {
    source = "../../../terraform/modules/gcp/edge-mig-fleet"
  }

  variables {
    enable_https_listener = false
    edge_env              = {}
  }

  assert {
    condition     = toset(google_compute_forwarding_rule.tcp[0].ports) == toset(["80"]) && length(google_compute_forwarding_rule.udp) == 0
    error_message = "HTTP only: the TCP forwarding rule carries port 80 only"
  }

  assert {
    condition     = toset(flatten([for a in google_compute_firewall.proxy[0].allow : a.ports if a.protocol == "tcp"])) == toset(["80"]) && length([for a in google_compute_firewall.proxy[0].allow : a if a.protocol == "udp"]) == 0
    error_message = "HTTP only: the proxy firewall opens TCP 80 only"
  }

  assert {
    condition     = [for e in output.gateway_endpoints : "${e.name} ${e.address}:${e.port}/${e.protocol}"] == ["http 203.0.113.20:80/TCP"]
    error_message = "HTTP only: the https endpoint must not be published"
  }

  assert {
    condition     = strcontains(base64decode(one([for f in yamldecode(module.cloud_init.user_data).write_files : f.content if f.path == "/etc/ferrum/ferrum-edge.env"])), "FERRUM_PROXY_HTTPS_PORT=\"0\"")
    error_message = "HTTP only: the Edge HTTPS listener must be off (port 0)"
  }
}

run "https_only_has_no_http_ports_or_endpoint" {
  command = apply

  module {
    source = "../../../terraform/modules/gcp/edge-mig-fleet"
  }

  variables {
    enable_http_listener = false
  }

  assert {
    condition     = toset(google_compute_forwarding_rule.tcp[0].ports) == toset(["443"]) && toset(flatten([for a in google_compute_firewall.proxy[0].allow : a.ports if a.protocol == "tcp"])) == toset(["443"])
    error_message = "HTTPS only: forwarding rule and firewall carry TCP 443 only"
  }

  assert {
    condition     = one(google_compute_region_health_check.lb.tcp_health_check).port == 443 && one(google_compute_region_health_check.autohealing.tcp_health_check).port == 443 && toset(one(google_compute_firewall.health_checks.allow).ports) == toset(["443"])
    error_message = "HTTPS only: health checks and their firewall move to 443"
  }

  assert {
    condition     = [for e in output.gateway_endpoints : e.name] == ["https"]
    error_message = "HTTPS only: the http endpoint must not be published"
  }

  assert {
    condition     = strcontains(base64decode(one([for f in yamldecode(module.cloud_init.user_data).write_files : f.content if f.path == "/etc/ferrum/ferrum-edge.env"])), "FERRUM_PROXY_HTTP_PORT=\"0\"") && strcontains(data.cloudinit_config.edge.rendered, "net.ipv4.ip_unprivileged_port_start=443")
    error_message = "HTTPS only: the Edge HTTP listener must be off (port 0) and the low-port floor follows 443"
  }
}

run "no_listener_is_refused" {
  command = plan

  module {
    source = "../../../terraform/modules/gcp/edge-mig-fleet"
  }

  variables {
    enable_http_listener  = false
    enable_https_listener = false
  }

  expect_failures = [google_compute_instance_template.edge]
}

run "http3_without_https_listener_is_refused" {
  command = plan

  module {
    source = "../../../terraform/modules/gcp/edge-mig-fleet"
  }

  variables {
    enable_http3          = true
    enable_https_listener = false
  }

  expect_failures = [google_compute_instance_template.edge]
}

run "secret_access_is_scoped_to_declared_secrets" {
  command = plan

  module {
    source = "../../../terraform/modules/gcp/edge-mig-fleet"
  }

  variables {
    mode = "database"
    edge_secrets = {
      FERRUM_DB_URL                = { secret = "ferrum-edge-db-url" }
      FERRUM_ADMIN_JWT_SECRET      = { secret = "ferrum-admin-jwt", version = "3" }
      FERRUM_DB_TLS_CA_CERT_SOURCE = { secret = "shared-ca", project = "ferrum-shared" }
    }
  }

  assert {
    condition     = toset(keys(google_secret_manager_secret_iam_member.edge)) == toset(["ferrum-test/ferrum-edge-db-url", "ferrum-test/ferrum-admin-jwt", "ferrum-shared/shared-ca"])
    error_message = "one binding per declared secret, nothing else"
  }

  assert {
    condition = alltrue([
      for b in google_secret_manager_secret_iam_member.edge :
      b.role == "roles/secretmanager.secretAccessor" && b.member == "serviceAccount:demo-prod-edge@ferrum-test.iam.gserviceaccount.com"
    ])
    error_message = "accessor role only, for the fleet service account only"
  }

  assert {
    condition     = google_secret_manager_secret_iam_member.edge["ferrum-shared/shared-ca"].project == "ferrum-shared"
    error_message = "cross-project secrets bind in their own project"
  }

  assert {
    condition = (
      output.secret_references["FERRUM_DB_URL_GCP"] == "projects/ferrum-test/secrets/ferrum-edge-db-url/versions/latest" &&
      output.secret_references["FERRUM_ADMIN_JWT_SECRET_GCP"] == "projects/ferrum-test/secrets/ferrum-admin-jwt/versions/3"
    )
    error_message = "Edge _GCP references must follow projects/<p>/secrets/<s>/versions/<v>"
  }

  assert {
    condition     = strcontains(base64decode(one([for f in yamldecode(module.cloud_init.user_data).write_files : f.content if f.path == "/etc/ferrum/ferrum-edge.env"])), "FERRUM_DB_URL_GCP=\"projects/ferrum-test/secrets/ferrum-edge-db-url/versions/latest\"")
    error_message = "the env file carries the reference"
  }

  assert {
    condition     = strcontains(base64decode(one([for f in yamldecode(module.cloud_init.user_data).write_files : f.content if f.path == "/etc/ferrum/ferrum-edge.env"])), "FERRUM_DB_TYPE=\"postgres\"") && strcontains(base64decode(one([for f in yamldecode(module.cloud_init.user_data).write_files : f.content if f.path == "/etc/ferrum/ferrum-edge.env"])), "FERRUM_DB_TLS_MODE=\"require\"")
    error_message = "database mode sets the DB type and TLS mode"
  }
}

run "database_mode_without_secrets_is_refused" {
  command = plan

  module {
    source = "../../../terraform/modules/gcp/edge-mig-fleet"
  }

  variables {
    mode = "database"
  }

  expect_failures = [google_compute_instance_template.edge]
}

run "admin_cidrs_open_admin_only_to_them" {
  command = plan

  module {
    source = "../../../terraform/modules/gcp/edge-mig-fleet"
  }

  variables {
    admin_ingress_cidrs = ["10.20.0.0/24"]
    enable_iap_ssh      = true
  }

  assert {
    condition     = length(google_compute_firewall.admin) == 1 && google_compute_firewall.admin[0].source_ranges == toset(["10.20.0.0/24"]) && toset(one(google_compute_firewall.admin[0].allow).ports) == toset(["9000", "9443"])
    error_message = "admin allow rule limited to the declared CIDRs and admin ports"
  }

  assert {
    condition     = strcontains(base64decode(one([for f in yamldecode(module.cloud_init.user_data).write_files : f.content if f.path == "/etc/ferrum/ferrum-edge.env"])), "FERRUM_ADMIN_ALLOWED_CIDRS=\"127.0.0.1/32,10.20.0.0/24\"")
    error_message = "Edge allowlist keeps loopback for the local health probe"
  }

  assert {
    condition     = google_compute_firewall.iap_ssh[0].source_ranges == toset(["35.235.240.0/20"])
    error_message = "SSH only from IAP"
  }
}

run "admin_catch_all_is_rejected" {
  command = plan

  module {
    source = "../../../terraform/modules/gcp/edge-mig-fleet"
  }

  variables {
    admin_ingress_cidrs = ["0.0.0.0/0"]
  }

  expect_failures = [var.admin_ingress_cidrs]
}

run "rejects_admin_cidrs_wider_than_slash_8_or_slash_32" {
  command = plan

  module {
    source = "../../../terraform/modules/gcp/edge-mig-fleet"
  }

  variables {
    admin_ingress_cidrs = ["10.0.0.0/24", "0.0.0.0/1"]
  }

  expect_failures = [var.admin_ingress_cidrs]
}

run "rejects_default_compute_service_account" {
  command = plan

  module {
    source = "../../../terraform/modules/gcp/edge-mig-fleet"
  }

  variables {
    existing_service_account_email = "123456789012-compute@developer.gserviceaccount.com"
  }

  expect_failures = [var.existing_service_account_email]
}

run "labels_are_sanitized" {
  command = plan

  module {
    source = "../../../terraform/modules/gcp/edge-mig-fleet"
  }

  variables {
    labels = { "Cost.Center" = "R&D Team", "9lives" = "x" }
  }

  assert {
    condition     = length(output.labels) == 2 && output.labels["cost_center"] == "r-d-team" && output.labels["l9lives"] == "x"
    error_message = "labels must be sanitized to GCP rules"
  }
}
