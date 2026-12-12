# Static tests for terraform/modules/azure/{network,postgres-flexible} and the Azure blueprints
# (mocked azurerm; no cloud, no credentials).

mock_provider "azurerm" {
  mock_resource "azurerm_virtual_network" {
    defaults = {
      id = "/subscriptions/00000000-0000-0000-0000-000000000000/resourceGroups/rg-ferrum/providers/Microsoft.Network/virtualNetworks/vnet"
    }
  }
  mock_resource "azurerm_subnet" {
    defaults = {
      id = "/subscriptions/00000000-0000-0000-0000-000000000000/resourceGroups/rg-ferrum/providers/Microsoft.Network/virtualNetworks/vnet/subnets/snet"
    }
  }
  mock_resource "azurerm_public_ip" {
    defaults = {
      id         = "/subscriptions/00000000-0000-0000-0000-000000000000/resourceGroups/rg-ferrum/providers/Microsoft.Network/publicIPAddresses/pip"
      ip_address = "203.0.113.10"
    }
  }
  mock_resource "azurerm_nat_gateway" {
    defaults = {
      id = "/subscriptions/00000000-0000-0000-0000-000000000000/resourceGroups/rg-ferrum/providers/Microsoft.Network/natGateways/nat"
    }
  }
  mock_resource "azurerm_private_dns_zone" {
    defaults = {
      id = "/subscriptions/00000000-0000-0000-0000-000000000000/resourceGroups/rg-ferrum/providers/Microsoft.Network/privateDnsZones/demo.private.postgres.database.azure.com"
    }
  }
  mock_resource "azurerm_postgresql_flexible_server" {
    defaults = {
      id   = "/subscriptions/00000000-0000-0000-0000-000000000000/resourceGroups/rg-ferrum/providers/Microsoft.DBforPostgreSQL/flexibleServers/demo-prod-ferrum"
      fqdn = "demo-prod-ferrum.postgres.database.azure.com"
    }
  }
  mock_resource "azurerm_lb" {
    defaults = {
      id = "/subscriptions/00000000-0000-0000-0000-000000000000/resourceGroups/rg-ferrum/providers/Microsoft.Network/loadBalancers/lb"
    }
  }
  mock_resource "azurerm_lb_backend_address_pool" {
    defaults = {
      id = "/subscriptions/00000000-0000-0000-0000-000000000000/resourceGroups/rg-ferrum/providers/Microsoft.Network/loadBalancers/lb/backendAddressPools/edge"
    }
  }
  mock_resource "azurerm_lb_probe" {
    defaults = {
      id = "/subscriptions/00000000-0000-0000-0000-000000000000/resourceGroups/rg-ferrum/providers/Microsoft.Network/loadBalancers/lb/probes/edge-proxy-tcp"
    }
  }
  mock_resource "azurerm_network_security_group" {
    defaults = {
      id = "/subscriptions/00000000-0000-0000-0000-000000000000/resourceGroups/rg-ferrum/providers/Microsoft.Network/networkSecurityGroups/nsg"
    }
  }
  mock_resource "azurerm_user_assigned_identity" {
    defaults = {
      id           = "/subscriptions/00000000-0000-0000-0000-000000000000/resourceGroups/rg-ferrum/providers/Microsoft.ManagedIdentity/userAssignedIdentities/edge"
      principal_id = "11111111-1111-1111-1111-111111111111"
      client_id    = "22222222-2222-2222-2222-222222222222"
    }
  }
  mock_data "azurerm_client_config" {
    defaults = {
      tenant_id = "33333333-3333-3333-3333-333333333333"
    }
  }
  mock_data "azurerm_key_vault" {
    defaults = {
      vault_uri                  = "https://kv-ferrum-test.vault.azure.net/"
      rbac_authorization_enabled = true
    }
  }
  mock_data "azurerm_virtual_machine_scale_set" {
    defaults = {
      instances = []
    }
  }
}

# ---- network module ---------------------------------------------------------------------------

run "network_existing_subnet_creates_nothing" {
  command = plan

  module {
    source = "../../../terraform/modules/azure/network"
  }

  variables {
    name_prefix             = "demo-prod"
    resource_group_name     = "rg-ferrum"
    location                = "westeurope"
    existing_edge_subnet_id = "/subscriptions/00000000-0000-0000-0000-000000000000/resourceGroups/rg-net/providers/Microsoft.Network/virtualNetworks/corp/subnets/edge"
  }

  assert {
    condition = (
      length(azurerm_virtual_network.this) == 0 && length(azurerm_subnet.edge) == 0 && length(azurerm_subnet.postgres) == 0 &&
      length(azurerm_nat_gateway.this) == 0 && length(azurerm_public_ip.nat) == 0 && length(azurerm_subnet_nat_gateway_association.edge) == 0
    )
    error_message = "an existing subnet must not create any network resource"
  }

  assert {
    condition     = output.edge_subnet_id == var.existing_edge_subnet_id
    error_message = "the existing subnet must be passed through unchanged"
  }
}

run "network_existing_vnet_adds_only_the_subnet" {
  command = plan

  module {
    source = "../../../terraform/modules/azure/network"
  }

  variables {
    name_prefix         = "demo-prod"
    resource_group_name = "rg-ferrum"
    location            = "westeurope"
    existing_vnet_id    = "/subscriptions/00000000-0000-0000-0000-000000000000/resourceGroups/rg-net/providers/Microsoft.Network/virtualNetworks/corp"
  }

  assert {
    condition     = length(azurerm_virtual_network.this) == 0 && length(azurerm_subnet.edge) == 1 && azurerm_subnet.edge[0].virtual_network_name == "corp" && azurerm_subnet.edge[0].resource_group_name == "rg-net"
    error_message = "only the missing subnet is created, inside the existing VNet"
  }

  assert {
    condition     = !azurerm_subnet.edge[0].default_outbound_access_enabled && length(azurerm_subnet_nat_gateway_association.edge) == 1
    error_message = "created subnets are private and get NAT egress"
  }
}

run "network_greenfield_is_minimal" {
  command = plan

  module {
    source = "../../../terraform/modules/azure/network"
  }

  variables {
    name_prefix         = "demo-prod"
    resource_group_name = "rg-ferrum"
    location            = "westeurope"
    tags                = { "managed-by" = "ferrum-bastion" }
  }

  assert {
    condition     = length(azurerm_virtual_network.this) == 1 && length(azurerm_subnet.edge) == 1 && length(azurerm_subnet.postgres) == 0
    error_message = "greenfield creates one VNet and one Edge subnet"
  }

  assert {
    condition     = azurerm_virtual_network.this[0].tags["managed-by"] == "ferrum-bastion" && azurerm_nat_gateway.this[0].tags["managed-by"] == "ferrum-bastion"
    error_message = "tags must be applied"
  }
}

# ---- postgres-flexible module -----------------------------------------------------------------

run "postgres_is_private_protected_and_stateless_on_secrets" {
  command = plan

  module {
    source = "../../../terraform/modules/azure/postgres-flexible"
  }

  variables {
    name                = "demo-prod-ferrum"
    resource_group_name = "rg-ferrum"
    location            = "westeurope"
    delegated_subnet_id = "/subscriptions/00000000-0000-0000-0000-000000000000/resourceGroups/rg-net/providers/Microsoft.Network/virtualNetworks/corp/subnets/postgres"
    key_vault_id        = "/subscriptions/00000000-0000-0000-0000-000000000000/resourceGroups/rg-sec/providers/Microsoft.KeyVault/vaults/kv-ferrum-test"
    tags                = { "bastion-stack" = "demo" }
  }

  assert {
    condition     = !azurerm_postgresql_flexible_server.this.public_network_access_enabled && azurerm_postgresql_flexible_server.this.delegated_subnet_id == var.delegated_subnet_id
    error_message = "the server must be private (VNet-integrated, no public access)"
  }

  assert {
    condition     = length(azurerm_private_dns_zone.postgres) == 1 && endswith(azurerm_private_dns_zone.postgres[0].name, ".postgres.database.azure.com")
    error_message = "a private DNS zone is created when none is given"
  }

  assert {
    condition     = [for l in azurerm_private_dns_zone_virtual_network_link.postgres : l.virtual_network_id] == ["/subscriptions/00000000-0000-0000-0000-000000000000/resourceGroups/rg-net/providers/Microsoft.Network/virtualNetworks/corp"]
    error_message = "the zone is linked to the delegated subnet's VNet"
  }

  assert {
    condition     = length(azurerm_management_lock.server) == 1 && azurerm_management_lock.server[0].lock_level == "CanNotDelete"
    error_message = "deletion protection (CanNotDelete lock) must be on by default"
  }

  assert {
    condition     = one(azurerm_postgresql_flexible_server.this.authentication).active_directory_auth_enabled && one(azurerm_postgresql_flexible_server.this.authentication).password_auth_enabled
    error_message = "Entra auth on; password auth on because Edge needs a password URL"
  }

  # Passwords travel only through write-only arguments: nothing sensitive in plan/state.
  assert {
    condition     = azurerm_postgresql_flexible_server.this.administrator_password == null && azurerm_key_vault_secret.admin_password[0].value == null
    error_message = "no password may be stored in state"
  }

  assert {
    condition     = length(azurerm_key_vault_secret.database_url) == 0 && output.database_url_secret_ref == "https://kv-ferrum-test.vault.azure.net/secrets/ferrum-edge-db-url"
    error_message = "the URL secret is not written by default, but its reference is exported"
  }

  assert {
    condition     = azurerm_postgresql_flexible_server_configuration.require_secure_transport.value == "on"
    error_message = "TLS must be required"
  }

  assert {
    condition     = azurerm_postgresql_flexible_server.this.tags["bastion-stack"] == "demo"
    error_message = "tags must be applied"
  }
}

run "postgres_without_admin_path_is_refused" {
  command = plan

  module {
    source = "../../../terraform/modules/azure/postgres-flexible"
  }

  variables {
    name                = "demo-prod-ferrum"
    resource_group_name = "rg-ferrum"
    location            = "westeurope"
    delegated_subnet_id = "/subscriptions/00000000-0000-0000-0000-000000000000/resourceGroups/rg-net/providers/Microsoft.Network/virtualNetworks/corp/subnets/postgres"
  }

  expect_failures = [azurerm_postgresql_flexible_server.this]
}

# Unprotected (deletion_protection = false): no lock, and the module applies and is destroyed by
# the test's own cleanup. The protected case, where destroy must fail, is
# tests/terraform/azure/deletion-guard (run by run.sh, which expects that suite to fail).
run "postgres_unprotected_has_no_lock_and_destroys" {
  command = apply

  module {
    source = "../../../terraform/modules/azure/postgres-flexible"
  }

  variables {
    name                = "demo-dev-ferrum"
    resource_group_name = "rg-ferrum"
    location            = "westeurope"
    delegated_subnet_id = "/subscriptions/00000000-0000-0000-0000-000000000000/resourceGroups/rg-net/providers/Microsoft.Network/virtualNetworks/corp/subnets/postgres"
    key_vault_id        = "/subscriptions/00000000-0000-0000-0000-000000000000/resourceGroups/rg-sec/providers/Microsoft.KeyVault/vaults/kv-ferrum-test"
    deletion_protection = false
  }

  assert {
    condition     = length(azurerm_management_lock.server) == 0
    error_message = "deletion_protection = false must not create the lock"
  }
}

# ---- blueprints -------------------------------------------------------------------------------

run "blueprint_fleet_brownfield_and_contract_outputs" {
  command = apply

  module {
    source = "../../../terraform/blueprints/azure-vmss-fleet"
  }

  variables {
    stack_name          = "demo"
    environment         = "prod"
    region              = "westeurope"
    labels              = { team = "edge" }
    ferrum_edge_version = "1.0.1"
    ferrum_edge_binary_sha256 = {
      x86_64  = "42864952129a03bb56ad6310cac76f7bc4e7e9ededf16dae439c8ea86c318cd6"
      aarch64 = "cb30b6188962f6f6936fe9bd49be3105110a1d71189119b1ae09b8a5c2a29a28"
    }
    enable_http3            = false
    enable_https_listener   = false # no frontend TLS in this example
    resource_group_name     = "rg-ferrum"
    existing_edge_subnet_id = "/subscriptions/00000000-0000-0000-0000-000000000000/resourceGroups/rg-net/providers/Microsoft.Network/virtualNetworks/corp/subnets/edge"
    proxy_ingress_cidrs     = ["0.0.0.0/0"]
    admin_ssh_public_key    = "ssh-rsa AAAAB3NzaC1yc2EAAAADAQABAAABAQDFPtOFUDDjBIR0TnZ6eAj8lZdypjJV7fFw9LpGn6JmAnwvPnf0tiDNaK2Nm61LW6+Uu9iqpbnmWsmPfVnzNvx8lUC+OTeO8f8EVsY6Lco2P9zTOxXJVJS8tsGZ6zx8BhBYfeRSGrGz5aZ8JyX+cBxj5TQOKwNw9HQmy0rYJxsC9qSA0LeGutr3a+/GUFtgowHkuhq1+GvpS3mQ6IdWSKN3mhKj4NXX8nEFOxl1GeO97fdFwm7swaZSO81xUv0spEq18zl6ZILAQqF/xmDJcpGiLUDx18WSqhjf5rfmtbjZY8/yeE2X9VxxkNO9sWG/KrvHLE1sswMd+mDZaHnxjzNl test-only"
  }

  assert {
    condition     = !output.network_created.vnet && !output.network_created.edge_subnet && !output.network_created.nat_gateway
    error_message = "existing-network path must create no network"
  }

  assert {
    condition     = output.tags["managed-by"] == "ferrum-bastion" && output.tags["bastion-stack"] == "demo" && output.tags["bastion-environment"] == "prod" && output.tags["team"] == "edge"
    error_message = "labels plus ownership tags"
  }

  assert {
    condition     = [for e in output.gateway_endpoints : "${e.name} ${e.address}:${e.port}/${e.protocol}"] == ["http 203.0.113.10:80/TCP"]
    error_message = "gateway_endpoints: only the enabled HTTP listener (no HTTPS, no HTTP/3)"
  }

  assert {
    condition     = output.database_url_secret_ref == null && keys(output.ansible_inventory) == ["ferrum_edge"] && length(output.ansible_inventory.ferrum_edge) == 0
    error_message = "contract outputs present (file mode: no DB reference)"
  }
}

run "blueprint_postgres_contract_outputs" {
  command = plan

  module {
    source = "../../../terraform/blueprints/azure-postgres-flexible"
  }

  variables {
    stack_name                  = "demo"
    environment                 = "prod"
    region                      = "westeurope"
    resource_group_name         = "rg-ferrum"
    existing_postgres_subnet_id = "/subscriptions/00000000-0000-0000-0000-000000000000/resourceGroups/rg-net/providers/Microsoft.Network/virtualNetworks/corp/subnets/postgres"
    key_vault_id                = "/subscriptions/00000000-0000-0000-0000-000000000000/resourceGroups/rg-sec/providers/Microsoft.KeyVault/vaults/kv-ferrum-test"
  }

  assert {
    condition     = !output.network_created.vnet && !output.network_created.postgres_subnet && !output.network_created.edge_subnet
    error_message = "existing delegated subnet: no network resources"
  }

  assert {
    condition     = output.gateway_endpoints == [] && output.ansible_inventory == {} && output.database_url_secret_ref == "https://kv-ferrum-test.vault.azure.net/secrets/ferrum-edge-db-url"
    error_message = "render-contract outputs"
  }
}

run "blueprint_postgres_greenfield_plans_without_existing_subnet" {
  command = plan

  module {
    source = "../../../terraform/blueprints/azure-postgres-flexible"
  }

  variables {
    stack_name          = "demo"
    environment         = "prod"
    region              = "westeurope"
    resource_group_name = "rg-ferrum"
    key_vault_id        = "/subscriptions/00000000-0000-0000-0000-000000000000/resourceGroups/rg-sec/providers/Microsoft.KeyVault/vaults/kv-ferrum-test"
  }

  assert {
    condition     = output.network_created.vnet && output.network_created.postgres_subnet && !output.network_created.edge_subnet
    error_message = "greenfield postgres blueprint must plan VNet, delegated subnet and private DNS link"
  }
}
