# Blueprint: azure-postgres-flexible

Azure Database for PostgreSQL Flexible Server for Ferrum Edge database mode. The server is
private-only (VNet integration), TLS is required, the server is protected by a delete lock, and
backups have point-in-time restore. The generated administrator password goes only to Key Vault.

Composition:
- [`network`](../../modules/azure/network/README.md) (creates the delegated subnet only when none is given)
- [`postgres-flexible`](../../modules/azure/postgres-flexible/README.md)

Status: **experimental**. Validated with `tofu validate`, mocked `tofu test`
(`tests/terraform/azure/run.sh`), checkov and trivy. No real-subscription run is recorded
(ADR-0009).

## How Bastion uses it (render contract section 5)

The rendered layout and common variables are the same as in
[`azure-vmss-fleet`](../azure-vmss-fleet/README.md). Contract outputs:
- `database_url_secret_ref`: the Key Vault URL of the `FERRUM_DB_URL` secret. It is a reference,
  never the value.
- `gateway_endpoints = []` and `ansible_inventory = {}`: a database has no gateway or hosts.

Give `database_url_secret_name` to the fleet as `edge_secrets.FERRUM_DB_URL` (same vault).

## Operator permissions

What the identity that runs OpenTofu or Terraform needs, besides access to the state backend
([`terraform/README.md`](../../README.md#state-backend-permissions)). "Manage" means create, read,
change, tag and delete. The list follows from the resources and data sources of this blueprint and
the calls of the azurerm provider. It has not been tried with a restricted identity on a real
subscription (ADR-0009).

| Scope | Role or permission | When |
|---|---|---|
| `resource_group_name` | Contributor | always |
| The subscription | A custom role with `Microsoft.Resources/subscriptions/resourceGroups/read`, `write` and `delete` | `create_resource_group = true` |
| `resource_group_name` | A custom role with `Microsoft.Authorization/locks/read` and `write`: create the management lock | `deletion_protection = true` (default) |
| The Key Vault | `Microsoft.KeyVault/vaults/read` (Reader contains it) | `key_vault_id` is set |
| The Key Vault | Key Vault Secrets Officer: write the administrator password and read it back, and write `FERRUM_DB_URL` with `write_database_url_secret = true` | `key_vault_id` is set and `password_auth_enabled = true` (default) |
| The existing subnet | `Microsoft.Network/virtualNetworks/subnets/join/action` | `existing_postgres_subnet_id` is set |
| The existing VNet | Network Contributor: add the subnet | `existing_vnet_id` is set and `existing_postgres_subnet_id` is null |
| The VNet of the subnet, and each one in `additional_dns_link_vnet_ids` | `Microsoft.Network/virtualNetworks/join/action`: link the new private DNS zone | `private_dns_zone_id` is null |
| The existing private DNS zone | `Microsoft.Network/privateDnsZones/join/action` | `private_dns_zone_id` is set |

- Prefer an existing resource group (`create_resource_group = false`, the default). The roles can then
  be assigned on the group before the first run, and the custom role on the subscription is not needed.
- The run never deletes the lock (`prevent_destroy`). Give `Microsoft.Authorization/locks/delete` only
  to the person who [removes the protection](#removing-deletion-protection) on purpose.
- The blueprint assigns no roles, so neither Owner nor User Access Administrator is needed.
- With `key_vault_id` and `password_auth_enabled = true` (default), the identity needs network access to
  the Key Vault, because it reads and writes secrets there.
- When azurerm refreshes or deletes these secrets before it has read the vault in the same run, it
  lists the Key Vaults of the subscription. That needs `Microsoft.KeyVault/vaults/read` there.
- The azurerm provider registers resource providers in the subscription at the start of a run. For an
  identity that may not do that, register them beforehand (`Microsoft.DBforPostgreSQL`,
  `Microsoft.Network`, `Microsoft.KeyVault`) and set `ARM_RESOURCE_PROVIDER_REGISTRATIONS=none` in the
  environment.

## Brownfield first

| You already have | Pass | The blueprint then |
|---|---|---|
| A subnet delegated to `Microsoft.DBforPostgreSQL/flexibleServers` | `existing_postgres_subnet_id` | Creates no network resource |
| A VNet (for example the Edge fleet's) | `existing_vnet_id`, `postgres_subnet_prefix` | Adds the delegated subnet only |
| A private DNS zone `*.postgres.database.azure.com` linked to your VNets | `private_dns_zone_id` | Uses it; otherwise creates `<server>.private.postgres.database.azure.com` and links the subnet's VNet plus `additional_dns_link_vnet_ids` |
| Nothing | (defaults) | Creates a VNet and a delegated subnet. Prefer deploying the fleet first and passing its VNet. |

Adopt an existing server instead of creating one:

```hcl
import {
  to = module.postgres.azurerm_postgresql_flexible_server.this
  id = "/subscriptions/00000000-0000-0000-0000-000000000000/resourceGroups/rg-shop-prod-data/providers/Microsoft.DBforPostgreSQL/flexibleServers/shop-prod-ferrum"
}
```

## Security decisions

- `public_network_access_enabled = false` with a delegated subnet: only clients that reach the
  VNet and resolve the private DNS zone can connect.
- `require_secure_transport = on` and `ssl_min_protocol_version = TLSv1.2`. Connection and
  checkpoint logging is on.
- A `CanNotDelete` management lock is on by default (`deletion_protection`). The lock sits in
  the same state as the server, so it carries `prevent_destroy`: any plan that would delete it
  fails before anything changes. That covers `tofu destroy`, `ferrum-bastion destroy
  --delete-data` and setting `deletion_protection = false` on an existing server. Removing the
  protection is a separate step outside Terraform ([below](#removing-deletion-protection)).
  The Key Vault provider features keep soft-deleted secrets: they are recovered, not purged, on
  destroy.
- The administrator password comes from an ephemeral `random_password`. It reaches the server
  (`administrator_password_wo`) and Key Vault (`value_wo`) only through write-only arguments, so
  **it is never in Terraform state or plans**. Bump `administrator_password_version` to rotate
  it. This needs OpenTofu/Terraform >= 1.11. When the password goes to Key Vault, the identity
  running Terraform needs "Key Vault Secrets Officer" on the vault.
- Entra authentication is on, for people and tools. Ferrum Edge has no Entra token support
  upstream: it reads a password URL from `FERRUM_DB_URL` (`docs/configuration.md:241`). Password
  authentication therefore stays on.
- By default the blueprint **does not** write `FERRUM_DB_URL`. Edge should use its own role, not
  the server administrator, and an Azure resource cannot create a PostgreSQL role. Bootstrap it
  once (next section). `write_database_url_secret = true` writes a URL with the administrator
  login instead, for evaluation only.

## Bootstrap the Edge role (once)

Run this from a host that can reach the server: inside the VNet or a peered network, with the
private zone resolvable. psql 16+ is needed for `sslrootcert=system`. These steps have not yet
been run against a real server.

```bash
FQDN=$(tofu output -raw fqdn)
ADMIN_REF=$(tofu output -raw admin_password_secret_ref)
PGPASSWORD=$(az keyvault secret show --id "$ADMIN_REF" --query value -o tsv) \
  psql "host=$FQDN user=ferrumadmin dbname=ferrum sslmode=verify-full sslrootcert=system"
```

```sql
CREATE ROLE ferrum_edge LOGIN;
\password ferrum_edge        -- prompts; the password is not sent as statement text
GRANT CONNECT, CREATE ON DATABASE ferrum TO ferrum_edge;
GRANT USAGE, CREATE ON SCHEMA public TO ferrum_edge;
```

Edge applies its migrations at startup, so it needs `CREATE`. Then store the URL without putting
it on a command line. URL-encode the password if it has reserved characters.

```bash
umask 077; read -rs PW; printf 'postgres://ferrum_edge:%s@%s:5432/ferrum' "$PW" "$FQDN" > db-url
az keyvault secret set --vault-name <vault> --name ferrum-edge-db-url --file db-url
shred -u db-url 2>/dev/null || rm -f db-url
```

On the fleet, use `database_tls_mode = "verify-full"` (the default). The URL host is the
`*.postgres.database.azure.com` FQDN, which matches the server certificate. **Unverified:**
whether Edge's bundled public roots validate the Azure certificate chain at runtime. If they do
not, supply the CA through `FERRUM_DB_TLS_CA_CERT_SOURCE` (upstream `docs/configuration.md:374`).

## Removing deletion protection

Destroying a protected server takes two separate steps. The first can be reviewed on its own,
and the second fails until the first is done.

1. Remove the lock, outside a destroy. Use an identity allowed to delete management locks
   (`Microsoft.Authorization/locks/delete`, for example Owner or User Access Administrator):

   ```bash
   # In terraform.tfvars (or the stack's blueprint variables): deletion_protection = false
   tofu state rm 'module.postgres.azurerm_management_lock.server[0]'
   az lock list --resource-group <server resource group> --output table   # find <name>-do-not-delete
   az lock delete --ids <lock id>
   tofu plan    # must show no change for the lock
   ```

   Forgetting `deletion_protection = false` makes the next plan create the lock again. Skipping
   `az lock delete` leaves the lock in Azure, which then refuses to delete the server.
2. Destroy: `tofu destroy`, or `ferrum-bastion destroy --env <env> --delete-data` for a stack
   target. Take a backup first if the data matters: the destroy deletes the server and its
   database.

## Protocol limitations

- PostgreSQL wire protocol on 5432 over TLS 1.2+, reachable only from linked VNets.
- No password-less (Entra token) authentication for Edge until upstream adds it.
- Zone-redundant HA needs a General Purpose or Memory Optimized SKU and a region with zones.

## Inputs and outputs

| Name | Type | Default | Description |
|---|---|---|---|
| `stack_name` | `string` | required | Bastion stack name (metadata.name), a DNS label. |
| `environment` | `string` | required | Bastion environment name, a DNS label. |
| `target_name` | `string` | `null` | Bastion target name as a label (lowercase letters, digits, `-`), tagged `bastion-target` with the other ownership tags. Bastion always sets it; destroy requires it. |
| `region` | `string` | required | Azure location. |
| `labels` | `map(string)` | `{}` | Tags for every resource that supports them; ownership tags are always added. |
| `ferrum_edge_image` | `string` | `""` | Accepted for the common interface; unused by this database blueprint. |
| `ferrum_edge_version` | `string` | `""` | Accepted for the common interface; unused by this database blueprint. |
| `ferrum_edge_binary_sha256` | `map(string)` | `{}` | Accepted for the common interface; unused by this database blueprint. |
| `enable_http3` | `bool` | `false` | Accepted for the common interface; unused by this database blueprint. |
| `subscription_id` | `string` | `null` | Subscription ID (null uses ARM_SUBSCRIPTION_ID or the Azure CLI context). |
| `resource_group_name` | `string` | required | Resource group (existing unless create_resource_group). |
| `create_resource_group` | `bool` | `false` | Create resource_group_name. |
| `server_name` | `string` | `null` | Globally unique server name (null = <stack_name>-<environment>-ferrum). |
| `existing_postgres_subnet_id` | `string` | `null` | Existing subnet delegated to Microsoft.DBforPostgreSQL/flexibleServers; when set no network resources are created. |
| `existing_vnet_id` | `string` | `null` | Existing VNet (for example the Edge fleet VNet) in which to create the delegated subnet. |
| `vnet_address_space` | `list(string)` | `["10.60.0.0/16"]` | Address space of a created VNet. |
| `postgres_subnet_prefix` | `string` | `"10.60.1.0/24"` | Prefix of a created delegated subnet. |
| `private_dns_zone_id` | `string` | `null` | Existing private DNS zone (*.postgres.database.azure.com) already linked to the VNets (null creates one). |
| `additional_dns_link_vnet_ids` | `list(string)` | `[]` | Other VNets (for example the Edge VNet) to link to a created private DNS zone. |
| `postgres_version` | `string` | `"16"` | PostgreSQL major version. |
| `sku_name` | `string` | `"GP_Standard_D2ds_v5"` | Compute SKU (HA needs GP_ or MO_). |
| `storage_mb` | `number` | `32768` | Storage in MiB. |
| `zone` | `string` | `null` | Primary availability zone (null lets Azure choose). |
| `high_availability_mode` | `string` | `null` | null, ZoneRedundant or SameZone. |
| `standby_availability_zone` | `string` | `null` | Standby zone for ZoneRedundant HA. |
| `backup_retention_days` | `number` | `14` | Point-in-time restore window (7-35 days). |
| `geo_redundant_backup_enabled` | `bool` | `false` | Geo-redundant backups (immutable after creation). |
| `deletion_protection` | `bool` | `true` | CanNotDelete management lock on the server, guarded by `prevent_destroy`: destroy fails until the lock is removed out of band ([Removing deletion protection](#removing-deletion-protection)). `false` only skips creating it. |
| `entra_administrator` | `object(...)` | `null` | Entra principal {object_id, principal_name, principal_type} made server administrator. |
| `password_auth_enabled` | `bool` | `true` | Password authentication (required for Ferrum Edge, which has no Entra token support upstream). |
| `administrator_login` | `string` | `"ferrumadmin"` | Password administrator login. |
| `administrator_password_version` | `number` | `1` | Bump to rotate the generated administrator password (write-only, never in state). |
| `key_vault_id` | `string` | `null` | Key Vault (RBAC model) that receives the administrator password and optionally FERRUM_DB_URL. |
| `database_url_secret_name` | `string` | `"ferrum-edge-db-url"` | Key Vault secret name for FERRUM_DB_URL. |
| `write_database_url_secret` | `bool` | `false` | Write FERRUM_DB_URL with the administrator login (evaluation convenience; see README). |

| Output | Description |
|---|---|
| `gateway_endpoints` | None: this blueprint provisions no gateway. |
| `database_url_secret_ref` | Key Vault URL of the FERRUM_DB_URL secret (reference, never the value); null without key_vault_id. |
| `ansible_inventory` | None: a managed database has no hosts. |
| `fqdn` | Server FQDN (private DNS). |
| `database_url_secret_name` | Secret name to use as edge_secrets.FERRUM_DB_URL in azure-vmss-fleet. |
| `admin_password_secret_ref` | Key Vault URL of the generated administrator password (null when not stored). |
| `network_created` | Which network resources this blueprint created. |
| `tags` | Tags applied to every resource that supports them (labels plus ownership tags). |

## Cost drivers

| Item | Default | Driver |
|---|---|---|
| Compute | GP_Standard_D2ds_v5 | `sku_name`; `high_availability_mode` roughly doubles compute and storage |
| Storage | 32 GiB, auto-grow | `storage_mb` |
| Backups | 14 days, locally redundant | Storage beyond the provisioned size; `geo_redundant_backup_enabled` adds geo storage |
| Private DNS | 1 zone + links | Zone and query charges (small) |
| Key Vault | 1–2 secrets | Operations |
