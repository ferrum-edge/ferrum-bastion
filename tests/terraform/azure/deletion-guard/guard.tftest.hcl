# A protected Azure PostgreSQL server must not be destroyable in one step (mocked azurerm; no cloud).
#
# The run applies terraform/modules/azure/postgres-flexible with deletion_protection on (the
# default). `tofu test` then destroys what the run created. That destroy must be refused, before
# anything is deleted, because the CanNotDelete lock has prevent_destroy. run.sh checks the failure
# message and that the server is among the resources left in state.

mock_provider "azurerm" {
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
}

run "protected_server" {
  command = apply

  module {
    source = "../../../../terraform/modules/azure/postgres-flexible"
  }

  variables {
    name                = "demo-prod-ferrum"
    resource_group_name = "rg-ferrum"
    location            = "westeurope"
    delegated_subnet_id = "/subscriptions/00000000-0000-0000-0000-000000000000/resourceGroups/rg-net/providers/Microsoft.Network/virtualNetworks/corp/subnets/postgres"
    key_vault_id        = "/subscriptions/00000000-0000-0000-0000-000000000000/resourceGroups/rg-sec/providers/Microsoft.KeyVault/vaults/kv-ferrum-test"
  }

  assert {
    condition     = length(azurerm_management_lock.server) == 1
    error_message = "deletion protection must create the lock"
  }
}
