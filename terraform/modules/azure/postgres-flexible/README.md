# postgres-flexible (Azure)

Azure Database for PostgreSQL Flexible Server for Ferrum Edge `database` (and `cp`) mode, with the
defaults set for production:

- **No password in Terraform state.** The administrator password reaches the server and Key Vault only
  through write-only arguments ([below](#secrets)).
- No public endpoint: VNet integration through a delegated subnet, and a private DNS zone.
- TLS is required (`require_secure_transport = on`), version 1.2 or later.
- A `CanNotDelete` management lock, guarded by `prevent_destroy`.
- 14-day point-in-time restore, storage auto-grow, connection and checkpoint logging.
- Microsoft Entra ID authentication for people and tools. Edge itself needs password authentication.

Status: **experimental** (mocked tests only; see
`tests/terraform/azure/database_network.tftest.hcl` and `tests/terraform/azure/deletion-guard`).

It needs OpenTofu or Terraform 1.11 or later: ephemeral values and write-only arguments.

## Secrets

An ephemeral `random_password` generates the administrator password. It is never in state or plans.
With `password_auth_enabled = true` (the default):

| `key_vault_id` | `write_database_url_secret` | What is stored |
|---|---|---|
| null | `false` | Nothing. The password is discarded; administer the server through Entra ID (`entra_administrator`). |
| set | `false` (default) | The administrator password in `admin_password_secret_name` (default `<name>-admin-password`) |
| set | `true` | Also `FERRUM_DB_URL`, with the administrator login, in `database_url_secret_name`. For evaluation only. |

With `password_auth_enabled = false` nothing is stored, whatever `key_vault_id` says.

- The identity that runs OpenTofu or Terraform looks up the vault whenever `key_vault_id` is set
  (`Microsoft.KeyVault/vaults/read`). When the password is stored, it also needs "Key Vault Secrets
  Officer" there: it writes the password, then reads it back, so the server and the URL get the same
  one even when an apply is retried.
- Edge should use a role of its own. An Azure resource cannot create a PostgreSQL role, so that is a
  one-time step: [Bootstrap the Edge role](../../../blueprints/azure-postgres-flexible/README.md#bootstrap-the-edge-role-once)
  in the blueprint README.
- To rotate the administrator password, bump `administrator_password_version`.

With `entra_auth_enabled`, the plan is refused when neither `entra_administrator` nor `key_vault_id`
is set, because nobody could administer the server.

## Inputs and outputs

| Name | Type | Default | Description |
|---|---|---|---|
| `name` | `string` | required | Server name (globally unique, lowercase letters, digits and hyphens, 3-63 characters). |
| `resource_group_name` | `string` | required | Existing resource group. |
| `location` | `string` | required | Azure region. |
| `tags` | `map(string)` | `{}` | Tags applied to every resource that supports them. |
| `delegated_subnet_id` | `string` | required | Subnet delegated to Microsoft.DBforPostgreSQL/flexibleServers (existing or from the network module). The server gets no public endpoint. |
| `private_dns_zone_id` | `string` | `null` | Existing private DNS zone (name ending in .postgres.database.azure.com) already linked to the VNet. Null creates `<name>.private.postgres.database.azure.com` and links it. |
| `additional_dns_link_vnet_ids` | `list(string)` | `[]` | Other virtual networks (for example the Edge VNet if it differs) to link to a created private DNS zone so they resolve the server FQDN. |
| `postgres_version` | `string` | `"16"` | PostgreSQL major version (upstream CI uses 16; no minimum is documented upstream). |
| `sku_name` | `string` | `"GP_Standard_D2ds_v5"` | Compute SKU. High availability needs General Purpose (GP_) or Memory Optimized (MO_). |
| `storage_mb` | `number` | `32768` | Storage size in MiB. |
| `auto_grow_enabled` | `bool` | `true` | Grow storage automatically. |
| `zone` | `string` | `null` | Availability zone of the primary (null lets Azure choose). |
| `high_availability_mode` | `string` | `null` | Null (no HA), ZoneRedundant or SameZone. |
| `standby_availability_zone` | `string` | `null` | Standby zone for ZoneRedundant HA (null lets Azure choose). |
| `backup_retention_days` | `number` | `14` | Point-in-time restore window in days (7-35). |
| `geo_redundant_backup_enabled` | `bool` | `false` | Store backups in the paired region (cannot be changed after creation). |
| `maintenance_window` | `object(...)` | `null` | Optional maintenance window {day_of_week (0=Sunday), start_hour, start_minute}. |
| `database_name` | `string` | `"ferrum"` | Database created for Ferrum Edge. |
| `deletion_protection` | `bool` | `true` | Put a CanNotDelete management lock on the server (Azure's deletion protection). The lock has prevent_destroy: once created, no plan may delete it, so turning this off later needs the out-of-band removal in the blueprint README; false only skips creating it. |
| `entra_auth_enabled` | `bool` | `true` | Enable Microsoft Entra ID authentication (preferred for people and tooling). |
| `entra_administrator` | `object(...)` | `null` | Entra principal made server administrator: {object_id, principal_name, principal_type = User\|Group\|ServicePrincipal}. |
| `password_auth_enabled` | `bool` | `true` | Enable PostgreSQL password authentication. Ferrum Edge connects only with a URL carrying a password (no Entra token support upstream), so disabling this leaves Edge unable to connect. |
| `administrator_login` | `string` | `"ferrumadmin"` | Password administrator login name (used only when password_auth_enabled). |
| `administrator_password_version` | `number` | `1` | Bump to generate and apply a new administrator password (write-only; never stored in state). |
| `key_vault_id` | `string` | `null` | Key Vault (RBAC model) that receives the generated administrator password and, optionally, the Edge DB URL. The identity running OpenTofu must be able to read the vault's metadata and, with password_auth_enabled, also needs 'Key Vault Secrets Officer' and network access to the vault. Null discards the generated password (administer through Entra ID). |
| `admin_password_secret_name` | `string` | `null` | Key Vault secret name for the administrator password (null = `<name>-admin-password`). |
| `database_url_secret_name` | `string` | `"ferrum-edge-db-url"` | Key Vault secret name that holds Edge's FERRUM_DB_URL (referenced by the fleet as edge_secrets.FERRUM_DB_URL). |
| `write_database_url_secret` | `bool` | `false` | Write FERRUM_DB_URL into Key Vault using the administrator login. Convenient for evaluation; production should create a dedicated role and write the URL out of band (see README). |
| `secret_expiration_date` | `string` | `null` | Optional RFC 3339 expiry for the Key Vault secrets this module writes. An expired FERRUM_DB_URL secret makes Edge fail at startup, so set it only with a rotation process. |

| Output | Description |
|---|---|
| `server_id` | Flexible server resource ID. |
| `fqdn` | Server FQDN (resolves to the private IP through the private DNS zone). |
| `database_name` | Database created for Ferrum Edge. |
| `private_dns_zone_id` | Private DNS zone used by the server (created or existing). |
| `database_url_secret_ref` | Key Vault URL of the FERRUM_DB_URL secret (Edge _AZURE grammar `https://<vault>/secrets/<name>`). Written by this module only when write_database_url_secret is true; otherwise populate it out of band. Null without key_vault_id. |
| `database_url_secret_name` | Key Vault secret name for FERRUM_DB_URL (use as edge_secrets.FERRUM_DB_URL in the fleet). |
| `admin_password_secret_ref` | Key Vault URL of the generated administrator password (null when not stored). |

## Usage

```hcl
module "postgres" {
  source              = "../../modules/azure/postgres-flexible"
  name                = "shop-prod-ferrum"
  resource_group_name = "rg-shop-prod-data"
  location            = "westeurope"
  delegated_subnet_id = module.network.postgres_subnet_id
  key_vault_id        = "/subscriptions/00000000-0000-0000-0000-000000000000/resourceGroups/rg-shop-prod/providers/Microsoft.KeyVault/vaults/kv-shop-prod"
}
```

## Brownfield

To use a database that already exists, do not use this module. Put the full URL in a Key Vault secret
you own and name it in the fleet's `edge_secrets.FERRUM_DB_URL`.

To adopt an existing server into management:

```hcl
import {
  to = module.postgres.azurerm_postgresql_flexible_server.this
  id = "/subscriptions/00000000-0000-0000-0000-000000000000/resourceGroups/rg-shop-prod-data/providers/Microsoft.DBforPostgreSQL/flexibleServers/shop-prod-ferrum"
}
```

Review the plan: the first apply also sets a new administrator password on the imported server.

## Destroying

With `deletion_protection = true` (the default), every plan that would delete the lock fails, `tofu
destroy` included. Remove the lock first, as a separate step:
[Removing deletion protection](../../../blueprints/azure-postgres-flexible/README.md#removing-deletion-protection).

## Cost drivers

| Item | Driver |
|---|---|
| Compute | `sku_name`; `high_availability_mode` roughly doubles compute and storage |
| Storage | `storage_mb`, growing with `auto_grow_enabled` |
| Backups | Beyond the provisioned storage size; `geo_redundant_backup_enabled` adds geo storage |
| Private DNS | One zone and its links, when `private_dns_zone_id` is null |
| Key Vault | One or two secrets |
