# Static tests for terraform/modules/azure/edge-vmss-fleet (mocked azurerm; no cloud, no credentials).
# Run with tests/terraform/azure/run.sh. Assertions decode the env file the common cloud-init
# module renders, so they check what an instance would actually receive.

mock_provider "azurerm" {
  # OpenTofu mocks computed attributes at plan time too, and azurerm validates resource IDs it
  # receives, so every ID that flows into another resource needs a well-formed default.
  mock_resource "azurerm_public_ip" {
    defaults = {
      id         = "/subscriptions/00000000-0000-0000-0000-000000000000/resourceGroups/rg-ferrum/providers/Microsoft.Network/publicIPAddresses/pip"
      ip_address = "203.0.113.10"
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

variables {
  name_prefix         = "demo-prod"
  resource_group_name = "rg-ferrum"
  location            = "westeurope"
  subnet_id           = "/subscriptions/00000000-0000-0000-0000-000000000000/resourceGroups/rg-net/providers/Microsoft.Network/virtualNetworks/vnet/subnets/edge"
  stack_name          = "demo"
  environment         = "prod"
  ferrum_edge_version = "1.0.1"
  ferrum_edge_binary_sha256 = {
    x86_64  = "42864952129a03bb56ad6310cac76f7bc4e7e9ededf16dae439c8ea86c318cd6"
    aarch64 = "cb30b6188962f6f6936fe9bd49be3105110a1d71189119b1ae09b8a5c2a29a28"
  }
  admin_ssh_public_key = "ssh-rsa AAAAB3NzaC1yc2EAAAADAQABAAABAQC9ETMDEkKHSLLrWhW4Mbrj7ZRDHVhQAxY5C3s0bTVwj/sXPXf9eAZSnq5+LwJXoykP9mNlBXoNwApqB6KeFH2ZjEpzqm9c9AQvGuLe1DAUsNn/lffCyWif7Gb2H/YC3Vw8oVgOA4l0dISPryHDf0wrtsWkG+aBcNuJIOz++UsYPaPsYb6vywUFSfaXP0+jtPeKTxpC/4jIuti1BBZKTgPF0+w0owX7NvlA69/ES5HdOWCfeiKxTTJdwB+fT0bB1XAQzmCbBLngKHBLao3e1/UuqUTC5vA5WTHr1fqBF5U5iuwA8UP9tG4u91HDUv1Dk2nFrSZAQq6ifEi9w/bcH4eB ferrum-bastion-test-only" # test-only key; private half discarded
  proxy_ingress_cidrs  = ["0.0.0.0/0"]
  # Frontend TLS for the HTTPS listener (enable_https_listener defaults to true).
  edge_env = {
    FERRUM_FRONTEND_TLS_CERT_PATH = "/etc/ferrum/tls/edge.crt"
    FERRUM_FRONTEND_TLS_KEY_PATH  = "/etc/ferrum/tls/edge.key"
  }
  tags = {
    "managed-by"          = "ferrum-bastion"
    "bastion-stack"       = "demo"
    "bastion-environment" = "prod"
  }
}

run "defaults_are_closed" {
  command = plan

  module {
    source = "../../../terraform/modules/azure/edge-vmss-fleet"
  }

  # HTTP/3 off: no UDP anywhere.
  assert {
    condition     = length(azurerm_lb_rule.http3) == 0 && length(azurerm_network_security_rule.proxy_udp) == 0
    error_message = "UDP LB/NSG rules must not exist without enable_http3"
  }

  assert {
    condition     = azurerm_lb_rule.http[0].protocol == "Tcp" && azurerm_lb_rule.https[0].protocol == "Tcp" && azurerm_lb_rule.https[0].frontend_port == 443 && azurerm_lb_rule.https[0].backend_port == 443
    error_message = "TCP 80/443 rules must exist without port translation"
  }

  assert {
    condition     = !azurerm_lb_rule.http[0].floating_ip_enabled && !azurerm_lb_rule.https[0].floating_ip_enabled
    error_message = "floating IP must be off"
  }

  # Admin ingress closed: no allow rule, explicit deny for 9000/9443, admin stays on loopback.
  assert {
    condition     = length(azurerm_network_security_rule.admin) == 0
    error_message = "no admin allow rule by default"
  }

  assert {
    condition     = azurerm_network_security_rule.deny_admin.access == "Deny" && toset(azurerm_network_security_rule.deny_admin.destination_port_ranges) == toset(["9000", "9443"]) && azurerm_network_security_rule.deny_admin.source_address_prefix == "*" && azurerm_network_security_rule.deny_ssh.source_address_prefix == "*"
    error_message = "admin ports must be explicitly denied"
  }

  assert {
    condition     = !strcontains(base64decode(one([for f in yamldecode(module.cloud_init.user_data).write_files : f.content if f.path == "/etc/ferrum/ferrum-edge.env"])), "FERRUM_ADMIN_BIND_ADDRESS")
    error_message = "admin must keep its loopback default (FERRUM_ADMIN_BIND_ADDRESS unset)"
  }

  # No SSH by default.
  assert {
    condition     = length(azurerm_network_security_rule.ssh) == 0 && azurerm_network_security_rule.deny_ssh.access == "Deny"
    error_message = "SSH must be denied by default"
  }

  # No public IPs on instances.
  assert {
    condition     = length(azurerm_linux_virtual_machine_scale_set.edge.network_interface[0].ip_configuration[0].public_ip_address) == 0
    error_message = "instances must not get public IPs"
  }

  # Hardening and rollout.
  assert {
    condition     = azurerm_linux_virtual_machine_scale_set.edge.disable_password_authentication && azurerm_linux_virtual_machine_scale_set.edge.secure_boot_enabled && azurerm_linux_virtual_machine_scale_set.edge.vtpm_enabled
    error_message = "password auth off, Trusted Launch on"
  }

  assert {
    condition     = azurerm_linux_virtual_machine_scale_set.edge.upgrade_mode == "Rolling" && length([for e in azurerm_linux_virtual_machine_scale_set.edge.extension : e if e.type == "ApplicationHealthLinux"]) == 1
    error_message = "rolling upgrades driven by the Application Health extension"
  }

  assert {
    condition     = jsondecode(one([for e in azurerm_linux_virtual_machine_scale_set.edge.extension : e.settings if e.type == "ApplicationHealthLinux"])).requestPath == "/health"
    error_message = "health extension must probe the Edge readiness endpoint"
  }

  assert {
    condition     = one(azurerm_linux_virtual_machine_scale_set.edge.identity).type == "UserAssigned"
    error_message = "the fleet must use a user-assigned managed identity"
  }

  # No secrets declared: no Key Vault access at all.
  assert {
    condition     = length(azurerm_role_assignment.secret) == 0 && length(azurerm_role_assignment.vault) == 0
    error_message = "no role assignments without declared secrets"
  }

  # Tags applied.
  assert {
    condition     = azurerm_linux_virtual_machine_scale_set.edge.tags["managed-by"] == "ferrum-bastion" && azurerm_lb.edge.tags["bastion-stack"] == "demo" && azurerm_network_security_group.edge.tags["bastion-environment"] == "prod"
    error_message = "ownership tags must be applied"
  }

  assert {
    condition     = strcontains(base64decode(data.cloudinit_config.edge.rendered), "net.ipv4.ip_unprivileged_port_start=80") && !strcontains(base64decode(data.cloudinit_config.edge.rendered), "ferrum-edge-azure-secrets")
    error_message = "low ports are enabled for the ferrum user; no secret helper without declared secrets"
  }

  # Edge binds the public ports directly (Alt-Svc must advertise the public port).
  assert {
    condition     = strcontains(base64decode(one([for f in yamldecode(module.cloud_init.user_data).write_files : f.content if f.path == "/etc/ferrum/ferrum-edge.env"])), "FERRUM_PROXY_HTTPS_PORT=\"443\"")
    error_message = "Edge must listen on the public HTTPS port"
  }
}

run "http3_opens_udp_only_when_enabled" {
  command = plan

  module {
    source = "../../../terraform/modules/azure/edge-vmss-fleet"
  }

  variables {
    enable_http3 = true
    edge_env     = {}
    key_vault_id = "/subscriptions/00000000-0000-0000-0000-000000000000/resourceGroups/rg-sec/providers/Microsoft.KeyVault/vaults/kv-ferrum-test"
    edge_secrets = {
      FERRUM_FRONTEND_TLS_CERT_SOURCE = "edge-tls-cert"
      FERRUM_FRONTEND_TLS_KEY_SOURCE  = "edge-tls-key"
    }
  }

  assert {
    condition     = length(azurerm_lb_rule.http3) == 1 && azurerm_lb_rule.http3[0].protocol == "Udp" && azurerm_lb_rule.http3[0].frontend_port == 443 && azurerm_lb_rule.http3[0].backend_port == 443
    error_message = "UDP 443 rule expected with enable_http3"
  }

  assert {
    condition     = !azurerm_lb_rule.http3[0].floating_ip_enabled
    error_message = "floating IP must be off on the UDP rule"
  }

  assert {
    condition     = length(azurerm_network_security_rule.proxy_udp) == 1 && azurerm_network_security_rule.proxy_udp[0].protocol == "Udp" && azurerm_network_security_rule.proxy_udp[0].destination_port_range == "443"
    error_message = "NSG must allow UDP 443 with enable_http3"
  }

  assert {
    condition     = strcontains(base64decode(one([for f in yamldecode(module.cloud_init.user_data).write_files : f.content if f.path == "/etc/ferrum/ferrum-edge.env"])), "FERRUM_ENABLE_HTTP3=\"true\"")
    error_message = "FERRUM_ENABLE_HTTP3 must be set"
  }
}

run "http3_without_tls_is_refused" {
  command = plan

  module {
    source = "../../../terraform/modules/azure/edge-vmss-fleet"
  }

  variables {
    enable_http3 = true
    edge_env     = {}
  }

  expect_failures = [azurerm_linux_virtual_machine_scale_set.edge]
}

# ---- listener toggles: only enabled listeners get LB rules, NSG ports and endpoints ----------

run "both_listeners_are_wired_by_default" {
  command = plan

  module {
    source = "../../../terraform/modules/azure/edge-vmss-fleet"
  }

  assert {
    condition     = length(azurerm_lb_rule.http) == 1 && length(azurerm_lb_rule.https) == 1 && toset(azurerm_network_security_rule.proxy_tcp[0].destination_port_ranges) == toset(["80", "443"]) && azurerm_lb_probe.proxy.port == 80
    error_message = "defaults: TCP 80 and 443 LB rules and NSG ports, probe on 80"
  }

  assert {
    condition     = [for e in output.gateway_endpoints : e.name] == ["http", "https"]
    error_message = "defaults: http and https endpoints"
  }
}

run "https_listener_without_tls_is_refused" {
  command = plan

  module {
    source = "../../../terraform/modules/azure/edge-vmss-fleet"
  }

  variables {
    edge_env = {}
  }

  expect_failures = [azurerm_linux_virtual_machine_scale_set.edge]
}

run "http_only_has_no_https_rules_or_endpoint" {
  command = plan

  module {
    source = "../../../terraform/modules/azure/edge-vmss-fleet"
  }

  variables {
    enable_https_listener = false
    edge_env              = {}
  }

  assert {
    condition     = length(azurerm_lb_rule.http) == 1 && length(azurerm_lb_rule.https) == 0 && length(azurerm_lb_rule.http3) == 0 && toset(azurerm_network_security_rule.proxy_tcp[0].destination_port_ranges) == toset(["80"]) && azurerm_lb_probe.proxy.port == 80
    error_message = "HTTP only: one TCP 80 LB rule and NSG port, no HTTPS/UDP rules"
  }

  assert {
    condition     = [for e in output.gateway_endpoints : "${e.name} ${e.address}:${e.port}/${e.protocol}"] == ["http 203.0.113.10:80/TCP"]
    error_message = "HTTP only: the https endpoint must not be published"
  }

  assert {
    condition     = strcontains(base64decode(one([for f in yamldecode(module.cloud_init.user_data).write_files : f.content if f.path == "/etc/ferrum/ferrum-edge.env"])), "FERRUM_PROXY_HTTPS_PORT=\"0\"")
    error_message = "HTTP only: the Edge HTTPS listener must be off (port 0)"
  }
}

run "https_only_has_no_http_rules_or_endpoint" {
  command = plan

  module {
    source = "../../../terraform/modules/azure/edge-vmss-fleet"
  }

  variables {
    enable_http_listener = false
  }

  assert {
    condition     = length(azurerm_lb_rule.http) == 0 && length(azurerm_lb_rule.https) == 1 && toset(azurerm_network_security_rule.proxy_tcp[0].destination_port_ranges) == toset(["443"]) && azurerm_lb_probe.proxy.port == 443
    error_message = "HTTPS only: one TCP 443 LB rule and NSG port, probe on 443"
  }

  assert {
    condition     = [for e in output.gateway_endpoints : e.name] == ["https"]
    error_message = "HTTPS only: the http endpoint must not be published"
  }

  assert {
    condition     = strcontains(base64decode(one([for f in yamldecode(module.cloud_init.user_data).write_files : f.content if f.path == "/etc/ferrum/ferrum-edge.env"])), "FERRUM_PROXY_HTTP_PORT=\"0\"") && strcontains(base64decode(data.cloudinit_config.edge.rendered), "net.ipv4.ip_unprivileged_port_start=443")
    error_message = "HTTPS only: the Edge HTTP listener must be off (port 0) and the low-port floor follows 443"
  }
}

run "no_listener_is_refused" {
  command = plan

  module {
    source = "../../../terraform/modules/azure/edge-vmss-fleet"
  }

  variables {
    enable_http_listener  = false
    enable_https_listener = false
  }

  expect_failures = [azurerm_linux_virtual_machine_scale_set.edge]
}

run "http3_without_https_listener_is_refused" {
  command = plan

  module {
    source = "../../../terraform/modules/azure/edge-vmss-fleet"
  }

  variables {
    enable_http3          = true
    enable_https_listener = false
  }

  expect_failures = [azurerm_linux_virtual_machine_scale_set.edge]
}

run "secret_access_is_scoped_to_declared_secrets" {
  command = plan

  module {
    source = "../../../terraform/modules/azure/edge-vmss-fleet"
  }

  variables {
    mode         = "database"
    key_vault_id = "/subscriptions/00000000-0000-0000-0000-000000000000/resourceGroups/rg-sec/providers/Microsoft.KeyVault/vaults/kv-ferrum-test"
    edge_secrets = {
      FERRUM_ADMIN_JWT_SECRET = "edge-admin-jwt"
      FERRUM_DB_URL           = "ferrum-edge-db-url/0123456789abcdef0123456789abcdef"
    }
  }

  assert {
    condition = toset([for r in azurerm_role_assignment.secret : r.scope]) == toset([
      "/subscriptions/00000000-0000-0000-0000-000000000000/resourceGroups/rg-sec/providers/Microsoft.KeyVault/vaults/kv-ferrum-test/secrets/edge-admin-jwt",
      "/subscriptions/00000000-0000-0000-0000-000000000000/resourceGroups/rg-sec/providers/Microsoft.KeyVault/vaults/kv-ferrum-test/secrets/ferrum-edge-db-url",
    ])
    error_message = "one role assignment per declared secret, scoped to the secret"
  }

  assert {
    condition     = alltrue([for r in azurerm_role_assignment.secret : r.role_definition_name == "Key Vault Secrets User"]) && length(azurerm_role_assignment.vault) == 0
    error_message = "only the read-only Key Vault Secrets User role, never vault-wide by default"
  }

  # Secrets reach Edge through _FILE paths on tmpfs; no values or _AZURE refs in the env file.
  assert {
    condition = alltrue([
      for needle in ["FERRUM_ADMIN_JWT_SECRET_FILE=\"/run/ferrum-secrets/FERRUM_ADMIN_JWT_SECRET\"", "FERRUM_DB_URL_FILE=\"/run/ferrum-secrets/FERRUM_DB_URL\"", "FERRUM_DB_TYPE=\"postgres\"", "FERRUM_DB_TLS_MODE=\"verify-full\""] :
      strcontains(base64decode(one([for f in yamldecode(module.cloud_init.user_data).write_files : f.content if f.path == "/etc/ferrum/ferrum-edge.env"])), needle)
    ])
    error_message = "database mode env must reference the tmpfs secret files"
  }

  # The Azure cloud-config part installs the managed-identity fetch helper and gates Edge on it.
  assert {
    condition = alltrue([
      for needle in ["/usr/local/libexec/ferrum-edge-azure-secrets", "ferrum-edge.service.d/10-azure-secrets.conf", "Requires=ferrum-edge-azure-secrets.service", "22222222-2222-2222-2222-222222222222", "X-Merge-Type: list(append)+dict(no_replace,recurse_list)+str()"] :
      strcontains(base64decode(data.cloudinit_config.edge.rendered), needle)
    ])
    error_message = "the Azure secret helper must be delivered and merged additively into the common cloud-config"
  }

  assert {
    condition     = output.secret_references["FERRUM_DB_URL"] == "https://kv-ferrum-test.vault.azure.net/secrets/ferrum-edge-db-url/0123456789abcdef0123456789abcdef"
    error_message = "references must follow Edge's https://<vault>/secrets/<name>[/<version>] grammar"
  }
}

run "vault_scope_is_one_assignment" {
  command = plan

  module {
    source = "../../../terraform/modules/azure/edge-vmss-fleet"
  }

  variables {
    key_vault_access_scope = "vault"
    key_vault_id           = "/subscriptions/00000000-0000-0000-0000-000000000000/resourceGroups/rg-sec/providers/Microsoft.KeyVault/vaults/kv-ferrum-test"
    edge_secrets           = { FERRUM_METRICS_BEARER_TOKEN = "edge-metrics-token" }
  }

  assert {
    condition     = length(azurerm_role_assignment.secret) == 0 && length(azurerm_role_assignment.vault) == 1 && azurerm_role_assignment.vault[0].scope == var.key_vault_id
    error_message = "vault scope gives a single vault-level assignment"
  }
}

run "database_mode_without_secrets_is_refused" {
  command = plan

  module {
    source = "../../../terraform/modules/azure/edge-vmss-fleet"
  }

  variables {
    mode = "database"
  }

  expect_failures = [azurerm_linux_virtual_machine_scale_set.edge]
}

run "admin_cidrs_open_admin_only_to_them" {
  command = plan

  module {
    source = "../../../terraform/modules/azure/edge-vmss-fleet"
  }

  variables {
    admin_ingress_cidrs = ["10.10.0.0/24"]
  }

  assert {
    condition     = length(azurerm_network_security_rule.admin) == 1 && toset(azurerm_network_security_rule.admin[0].source_address_prefixes) == toset(["10.10.0.0/24"])
    error_message = "admin allow rule limited to admin_ingress_cidrs"
  }

  assert {
    condition     = azurerm_network_security_rule.admin[0].priority < azurerm_network_security_rule.deny_admin.priority
    error_message = "the admin allow must precede the admin deny"
  }

  assert {
    condition     = strcontains(base64decode(one([for f in yamldecode(module.cloud_init.user_data).write_files : f.content if f.path == "/etc/ferrum/ferrum-edge.env"])), "FERRUM_ADMIN_ALLOWED_CIDRS=\"127.0.0.1/32,10.10.0.0/24\"")
    error_message = "Edge allowlist must keep loopback for the local probe and add only the admin CIDRs"
  }
}

run "admin_catch_all_is_rejected" {
  command = plan

  module {
    source = "../../../terraform/modules/azure/edge-vmss-fleet"
  }

  variables {
    admin_ingress_cidrs = ["0.0.0.0/0"]
  }

  expect_failures = [var.admin_ingress_cidrs]
}

run "rejects_admin_cidrs_wider_than_slash_8_or_slash_32" {
  command = plan

  module {
    source = "../../../terraform/modules/azure/edge-vmss-fleet"
  }

  variables {
    admin_ingress_cidrs = ["10.0.0.0/24", "2001:db8::/16"]
  }

  expect_failures = [var.admin_ingress_cidrs]
}
