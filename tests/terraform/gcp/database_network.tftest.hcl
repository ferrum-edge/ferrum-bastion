# Static tests for terraform/modules/gcp/{network,cloudsql-postgres} and the GCP blueprints
# (mocked google; no cloud, no credentials).

mock_provider "google" {
  mock_resource "google_compute_network" {
    defaults = {
      self_link = "https://www.googleapis.com/compute/v1/projects/ferrum-test/global/networks/demo-prod-vpc"
    }
  }
  mock_resource "google_compute_subnetwork" {
    defaults = {
      self_link = "https://www.googleapis.com/compute/v1/projects/ferrum-test/regions/europe-west1/subnetworks/demo-prod-edge"
    }
  }
  mock_resource "google_sql_database_instance" {
    defaults = {
      private_ip_address = "10.30.0.5"
      connection_name    = "ferrum-test:europe-west1:demo-prod-ferrum"
    }
  }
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
    }
  }
  mock_data "google_compute_region_instance_group" {
    defaults = {
      instances = []
    }
  }
}

# ---- network module ---------------------------------------------------------------------------

run "network_existing_path_creates_nothing" {
  command = plan

  module {
    source = "../../../terraform/modules/gcp/network"
  }

  variables {
    project_id                    = "ferrum-test"
    region                        = "europe-west1"
    name_prefix                   = "demo-prod"
    existing_network_self_link    = "https://www.googleapis.com/compute/v1/projects/ferrum-test/global/networks/corp"
    existing_subnetwork_self_link = "https://www.googleapis.com/compute/v1/projects/ferrum-test/regions/europe-west1/subnetworks/edge"
  }

  assert {
    condition = (
      length(google_compute_network.this) == 0 && length(google_compute_subnetwork.this) == 0 &&
      length(google_compute_router.nat) == 0 && length(google_compute_router_nat.this) == 0
    )
    error_message = "an existing VPC and subnetwork must not create any network resource"
  }

  assert {
    condition     = output.subnetwork_self_link == var.existing_subnetwork_self_link && !output.created.network && !output.created.subnetwork && !output.created.cloud_nat
    error_message = "existing self links pass through unchanged"
  }
}

run "network_refuses_a_subnetwork_without_its_network" {
  command = plan

  module {
    source = "../../../terraform/modules/gcp/network"
  }

  variables {
    project_id                    = "ferrum-test"
    region                        = "europe-west1"
    name_prefix                   = "demo-prod"
    existing_subnetwork_self_link = "https://www.googleapis.com/compute/v1/projects/ferrum-test/regions/europe-west1/subnetworks/edge"
  }

  expect_failures = [var.existing_subnetwork_self_link]
}

run "network_existing_vpc_adds_subnet_and_nat" {
  command = plan

  module {
    source = "../../../terraform/modules/gcp/network"
  }

  variables {
    project_id                 = "ferrum-test"
    region                     = "europe-west1"
    name_prefix                = "demo-prod"
    existing_network_self_link = "https://www.googleapis.com/compute/v1/projects/ferrum-test/global/networks/corp"
  }

  assert {
    condition     = length(google_compute_network.this) == 0 && google_compute_subnetwork.this[0].network == var.existing_network_self_link && google_compute_subnetwork.this[0].private_ip_google_access
    error_message = "only the missing subnetwork is created, with Private Google Access"
  }

  assert {
    condition     = google_compute_router_nat.this[0].source_subnetwork_ip_ranges_to_nat == "LIST_OF_SUBNETWORKS" && length(google_compute_router_nat.this[0].subnetwork) == 1
    error_message = "Cloud NAT covers only the created subnetwork"
  }
}

run "network_greenfield" {
  command = plan

  module {
    source = "../../../terraform/modules/gcp/network"
  }

  variables {
    project_id  = "ferrum-test"
    region      = "europe-west1"
    name_prefix = "demo-prod"
  }

  assert {
    condition     = length(google_compute_network.this) == 1 && !google_compute_network.this[0].auto_create_subnetworks && length(google_compute_subnetwork.this) == 1 && length(google_compute_router_nat.this) == 1
    error_message = "greenfield creates a custom-mode VPC, one subnetwork and Cloud NAT"
  }
}

# ---- cloudsql-postgres module -----------------------------------------------------------------

run "cloudsql_is_private_protected_and_stateless_on_secrets" {
  command = plan

  module {
    source = "../../../terraform/modules/gcp/cloudsql-postgres"
  }

  variables {
    project_id        = "ferrum-test"
    region            = "europe-west1"
    name              = "demo-prod-ferrum"
    network_self_link = "https://www.googleapis.com/compute/v1/projects/ferrum-test/global/networks/corp"
    labels            = { "managed-by" = "ferrum-bastion" }
  }

  assert {
    condition     = !one(one(google_sql_database_instance.this.settings).ip_configuration).ipv4_enabled && one(one(google_sql_database_instance.this.settings).ip_configuration).private_network == var.network_self_link
    error_message = "private IP only"
  }

  assert {
    condition     = one(one(google_sql_database_instance.this.settings).ip_configuration).ssl_mode == "ENCRYPTED_ONLY"
    error_message = "TLS must be required"
  }

  assert {
    condition     = google_sql_database_instance.this.deletion_protection && one(google_sql_database_instance.this.settings).deletion_protection_enabled
    error_message = "deletion protection on both layers by default"
  }

  assert {
    condition     = one(one(google_sql_database_instance.this.settings).backup_configuration).enabled && one(one(google_sql_database_instance.this.settings).backup_configuration).point_in_time_recovery_enabled
    error_message = "backups with PITR"
  }

  assert {
    condition     = contains([for f in one(google_sql_database_instance.this.settings).database_flags : "${f.name}=${f.value}"], "cloudsql.iam_authentication=on") && contains([for f in one(google_sql_database_instance.this.settings).database_flags : "${f.name}=${f.value}"], "log_min_duration_statement=-1")
    error_message = "IAM auth flag on; statement logging off"
  }

  assert {
    condition     = length(google_compute_global_address.psa) == 1 && google_compute_global_address.psa[0].purpose == "VPC_PEERING"
    error_message = "Private Service Access range is created by default"
  }

  # Passwords travel only through write-only arguments: nothing sensitive in plan/state.
  assert {
    condition     = google_sql_user.edge[0].password == null && google_secret_manager_secret_version.database_url[0].secret_data == null
    error_message = "no password may be stored in state"
  }

  assert {
    condition     = output.database_url_secret_ref == "projects/ferrum-test/secrets/ferrum-edge-db-url/versions/latest"
    error_message = "Edge _GCP reference exported"
  }

  assert {
    condition     = one(google_sql_database_instance.this.settings).user_labels["managed-by"] == "ferrum-bastion" && google_secret_manager_secret.database_url[0].labels["managed-by"] == "ferrum-bastion"
    error_message = "labels must be applied"
  }
}

# ---- blueprints -------------------------------------------------------------------------------

run "blueprint_fleet_brownfield_and_contract_outputs" {
  command = apply

  module {
    source = "../../../terraform/blueprints/gcp-mig-fleet"
  }

  variables {
    stack_name          = "demo"
    environment         = "prod"
    region              = "europe-west1"
    project_id          = "ferrum-test"
    labels              = { team = "edge" }
    ferrum_edge_version = "1.4.0"
    ferrum_edge_binary_sha256 = {
      x86_64  = "44d03cea153ec9db9d6274de3eb87940c986a3940b72a7656a98f44ed33ac557"
      aarch64 = "577d334ae9dce3418ef204944203804f5521399c424ba6697c18de7b1a1c512f"
    }
    enable_http3                  = false
    enable_https_listener         = false # no frontend TLS in this example
    existing_network_self_link    = "https://www.googleapis.com/compute/v1/projects/ferrum-test/global/networks/corp"
    existing_subnetwork_self_link = "https://www.googleapis.com/compute/v1/projects/ferrum-test/regions/europe-west1/subnetworks/edge"
    proxy_ingress_cidrs           = ["0.0.0.0/0"]
  }

  assert {
    condition     = !output.network_created.network && !output.network_created.subnetwork && !output.network_created.cloud_nat
    error_message = "existing-network path must create no network"
  }

  assert {
    condition     = output.labels["managed-by"] == "ferrum-bastion" && output.labels["bastion-stack"] == "demo" && output.labels["bastion-environment"] == "prod" && output.labels["team"] == "edge"
    error_message = "labels plus ownership labels"
  }

  assert {
    condition     = [for e in output.gateway_endpoints : "${e.name} ${e.address}:${e.port}/${e.protocol}"] == ["http 203.0.113.20:80/TCP"]
    error_message = "gateway_endpoints: only the enabled HTTP listener (no HTTPS, no HTTP/3)"
  }

  assert {
    condition     = output.database_url_secret_ref == null && keys(output.ansible_inventory) == ["ferrum_edge"]
    error_message = "contract outputs present (file mode: no DB reference)"
  }
}

# google_dns_record_set replaces an existing record set of its name and type: the record is
# refused until dns_record_replaces_existing acknowledges that.
run "blueprint_fleet_dns_record_needs_acknowledgement" {
  command = plan

  module {
    source = "../../../terraform/blueprints/gcp-mig-fleet"
  }

  variables {
    stack_name          = "demo"
    environment         = "prod"
    region              = "europe-west1"
    project_id          = "ferrum-test"
    ferrum_edge_version = "1.4.0"
    ferrum_edge_binary_sha256 = {
      x86_64  = "44d03cea153ec9db9d6274de3eb87940c986a3940b72a7656a98f44ed33ac557"
      aarch64 = "577d334ae9dce3418ef204944203804f5521399c424ba6697c18de7b1a1c512f"
    }
    enable_https_listener         = false
    existing_network_self_link    = "https://www.googleapis.com/compute/v1/projects/ferrum-test/global/networks/corp"
    existing_subnetwork_self_link = "https://www.googleapis.com/compute/v1/projects/ferrum-test/regions/europe-west1/subnetworks/edge"
    proxy_ingress_cidrs           = ["0.0.0.0/0"]
    dns_managed_zone              = "shop-example-com"
    dns_record_name               = "api.shop.example.com."
  }

  expect_failures = [var.dns_record_replaces_existing]
}

run "blueprint_fleet_dns_record_with_acknowledgement" {
  command = apply

  module {
    source = "../../../terraform/blueprints/gcp-mig-fleet"
  }

  variables {
    stack_name          = "demo"
    environment         = "prod"
    region              = "europe-west1"
    project_id          = "ferrum-test"
    ferrum_edge_version = "1.4.0"
    ferrum_edge_binary_sha256 = {
      x86_64  = "44d03cea153ec9db9d6274de3eb87940c986a3940b72a7656a98f44ed33ac557"
      aarch64 = "577d334ae9dce3418ef204944203804f5521399c424ba6697c18de7b1a1c512f"
    }
    enable_https_listener         = false
    existing_network_self_link    = "https://www.googleapis.com/compute/v1/projects/ferrum-test/global/networks/corp"
    existing_subnetwork_self_link = "https://www.googleapis.com/compute/v1/projects/ferrum-test/regions/europe-west1/subnetworks/edge"
    proxy_ingress_cidrs           = ["0.0.0.0/0"]
    dns_managed_zone              = "shop-example-com"
    dns_record_name               = "api.shop.example.com."
    dns_record_replaces_existing  = true
  }

  assert {
    condition     = output.dns_fqdn == "api.shop.example.com"
    error_message = "the acknowledged record is created"
  }
}

run "blueprint_cloudsql_contract_outputs" {
  command = plan

  module {
    source = "../../../terraform/blueprints/gcp-cloudsql-postgres"
  }

  variables {
    stack_name                 = "demo"
    environment                = "prod"
    region                     = "europe-west1"
    project_id                 = "ferrum-test"
    existing_network_self_link = "https://www.googleapis.com/compute/v1/projects/ferrum-test/global/networks/corp"
  }

  assert {
    condition     = !output.network_created.network && !output.network_created.subnetwork && !output.network_created.cloud_nat
    error_message = "existing VPC: no network resources"
  }

  assert {
    condition     = length(output.gateway_endpoints) == 0 && length(output.ansible_inventory) == 0 && output.database_url_secret_ref == "projects/ferrum-test/secrets/ferrum-edge-db-url/versions/latest"
    error_message = "render-contract outputs"
  }

  assert {
    condition     = output.labels["managed-by"] == "ferrum-bastion" && output.labels["bastion-stack"] == "demo"
    error_message = "ownership labels"
  }
}
