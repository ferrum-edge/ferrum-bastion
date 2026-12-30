# Blueprint: azure-vmss-fleet

Ferrum Edge on an Azure Linux VM Scale Set behind a Standard Load Balancer. It installs the
official release binary (sha256 verified) through the shared cloud-init module and can add an
Azure DNS A record.

Composition:
- [`network`](../../modules/azure/network/README.md) (brownfield first: existing subnet, existing VNet, or a minimal new VNet)
- [`edge-vmss-fleet`](../../modules/azure/edge-vmss-fleet/README.md) (scale set, load balancer, NSG, managed identity, Key Vault access)
- [`dns`](../../modules/azure/dns/README.md) (optional)
- [`common/edge-cloud-init`](../../modules/common/edge-cloud-init/README.md) (install, systemd unit, env file)

Status: **experimental**. Validated with `tofu validate`, mocked `tofu test`
(`tests/terraform/azure/run.sh`), checkov and trivy. No real-subscription run is recorded
(ADR-0009). Nothing in this repository has been applied to Azure.

## How Bastion uses it (render contract section 5)

`ferrum-bastion render` copies this directory to `infrastructure/blueprints/azure-vmss-fleet/` and
`terraform/modules/` to `infrastructure/modules/`. Keep that layout: the `../../modules/...`
sources depend on it. `bastion.auto.tfvars.json` carries the common variables plus the stack's
`infrastructure.variables`. Of the contract outputs, the CLI reads only `gateway_endpoints`
(`verify` probes and the proxy URL). `database_url_secret_ref` and `ansible_inventory` are for you:
Bastion does not pass them to another target or to Ansible.

Run it by hand like any root module (`tofu init`, `tofu plan -out`, review, `tofu apply` the
plan; OpenTofu or Terraform >= 1.11). Azure credentials come from the operator's Azure CLI login,
`ARM_*` environment or the runner's managed identity. Bastion never stores them.

Every taggable resource carries `managed-by = ferrum-bastion`, `bastion-stack` and `bastion-environment`, and `bastion-target` when `target_name` is set (Bastion always sets it).
These keys are merged after `labels`, so they cannot be overridden.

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
| The Key Vault | `Microsoft.KeyVault/vaults/read` (Reader contains it) | `key_vault_id` is set, even with empty `edge_secrets` |
| The Key Vault | Role Based Access Control Administrator, with a condition that allows only the role "Key Vault Secrets User" | `edge_secrets` is not empty |
| The existing subnet | `Microsoft.Network/virtualNetworks/subnets/join/action` (Network Contributor contains it) | `existing_edge_subnet_id` is set |
| The existing VNet | Network Contributor: add the subnet | `existing_vnet_id` is set and `existing_edge_subnet_id` is null |
| The existing identity | Managed Identity Operator | `existing_user_assigned_identity_id` is set |
| The disk encryption set | Reader | `disk_encryption_set_id` is set |
| The DNS zone | DNS Zone Contributor, or Private DNS Zone Contributor with `dns_private_zone = true` | `dns_zone_name` is set |

- Prefer an existing resource group (`create_resource_group = false`, the default). The roles can then
  be assigned on the group before the first run, and the custom role on the subscription is not needed.
- Contributor alone cannot assign roles.
- The identity needs no permission to read a secret value. Only the fleet's managed identity reads them.
- The azurerm provider registers resource providers in the subscription at the start of a run. For an
  identity that may not do that, register them beforehand (`Microsoft.Compute`, `Microsoft.Network`,
  `Microsoft.ManagedIdentity`, `Microsoft.KeyVault`) and set
  `ARM_RESOURCE_PROVIDER_REGISTRATIONS=none` in the environment.

## Brownfield first

| You already have | Pass | The blueprint then |
|---|---|---|
| A subnet for the instances | `existing_edge_subnet_id` | Creates no network resource. The subnet needs outbound internet (NAT gateway or firewall) for the binary download. |
| A VNet | `existing_vnet_id` | Adds one subnet (`edge_subnet_prefix`, default outbound access off) and a NAT gateway for it |
| A resource group | `resource_group_name` (default) | Uses it; `create_resource_group = true` creates it instead |
| A user-assigned identity | `existing_user_assigned_identity_id` | Attaches it; the role assignments stay the same, and the permissions it already has stay in force |
| A Key Vault (RBAC model) | `key_vault_id`, `edge_secrets` | Grants the fleet identity "Key Vault Secrets User" on each of those secrets, or on the whole vault with `key_vault_access_scope = "vault"` |
| A DNS zone | `dns_zone_name`, `dns_zone_resource_group_name`, `dns_record_name` | Adds one A record (public or `dns_private_zone = true`) |
| Nothing | `create_resource_group = true` | Creates the resource group, a /16 VNet, an Edge subnet and a NAT gateway |

To **adopt** existing resources instead of referencing them, add `import` blocks next to the
blueprint (for example `imports.tf`; check the addresses with `tofu plan`):

```hcl
import {
  to = module.network.azurerm_virtual_network.this[0]
  id = "/subscriptions/00000000-0000-0000-0000-000000000000/resourceGroups/rg-shop-prod-edge/providers/Microsoft.Network/virtualNetworks/shop-prod-vnet"
}
import {
  to = module.fleet.azurerm_lb.edge
  id = "/subscriptions/00000000-0000-0000-0000-000000000000/resourceGroups/rg-shop-prod-edge/providers/Microsoft.Network/loadBalancers/shop-prod-edge"
}
```

The resources must be in `resource_group_name` and have the generated names (`<name_prefix>-vnet`,
`<name_prefix>-edge`), or the plan replaces them. Reference any other VNet through `existing_vnet_id`.

## Secrets and identity

Edge resolves `_AZURE` references only with a client secret: `AZURE_TENANT_ID`,
`AZURE_CLIENT_ID`, `AZURE_CLIENT_SECRET` (upstream `src/secrets/azure.rs`, v1.0.1 and v1.4.0). It cannot use a managed
identity. Rather than putting a client secret on every host, the fleet works like this:

1. A user-assigned managed identity gets "Key Vault Secrets User" scoped to each declared secret.
   `key_vault_access_scope = "vault"` uses one vault-wide assignment instead.
2. `ferrum-edge-azure-secrets.service` runs before Edge on every boot. It is a short Python
   standard-library script, installed by cloud-init. It fetches each secret through IMDS and the
   Key Vault REST API and writes `/run/ferrum-secrets/<NAME>` (tmpfs, mode 0440, root:ferrum).
   It logs only names and HTTP status codes.
3. The env file sets `<NAME>_FILE=/run/ferrum-secrets/<NAME>`. `_FILE` is the documented
   file-based secret suffix (upstream `docs/cli.md`, `FEATURES.md`).

Terraform and its state hold only the secret names and the vault URI. To rotate, update the secret
in Key Vault, then reimage the instances or run
`systemctl restart ferrum-edge-azure-secrets.service ferrum-edge.service` on each host.

Database mode needs `FERRUM_DB_URL` and `FERRUM_ADMIN_JWT_SECRET`. DP mode needs
`FERRUM_ADMIN_JWT_SECRET`, `FERRUM_CP_DP_GRPC_JWT_SECRET` and `edge_env.FERRUM_DP_CP_GRPC_URLS`.
The plan fails before anything is created when these are missing. Give a dp fleet an admin JWT
secret of its own, never the control plane's: no client administers the fleet through a data plane.

## Network exposure and health

- Instances have no public IPs. The load balancer frontend is the only address. Outbound traffic
  goes through the NAT gateway (created subnet) or the customer's egress (existing subnet). The
  load balancer rules disable outbound SNAT.
- Edge listens on the public ports itself. Load balancer rules use `frontend_port ==
  backend_port` with floating IP off, because HTTP/3 `Alt-Svc` advertises
  `FERRUM_PROXY_HTTPS_PORT` (upstream `docs/http3.md`). A port-translating balancer would advertise
  the wrong port. A sysctl (`net.ipv4.ip_unprivileged_port_start = 80`) lets the unprivileged
  `ferrum` user bind 80/443. It applies host-wide, which is acceptable on a single-purpose host.
- Only enabled listeners get a load balancer rule, an NSG port and a `gateway_endpoints` entry.
  `enable_https_listener` (default `true`) needs frontend TLS settings
  (`FERRUM_FRONTEND_TLS_CERT_*` and `FERRUM_FRONTEND_TLS_KEY_*` in `edge_env` or `edge_secrets`;
  not checked in dp mode), because Edge binds the HTTPS port only with a certificate and key
  (upstream `docs/configuration.md:12-13`). Without them the plan fails; set
  `enable_https_listener = false` for an HTTP-only fleet. A disabled listener gets port `0`.
- The NSG on the NICs allows:
  - proxy TCP on the enabled listener ports from `proxy_ingress_cidrs` (required; there is no implicit `0.0.0.0/0`);
  - UDP on the HTTPS port only when `enable_http3`;
  - admin ports only from `admin_ingress_cidrs`, and SSH only from `ssh_ingress_cidrs`.
  Explicit Deny rules for admin ports and SSH sit below the allows and override Azure's default
  `AllowVnetInBound`.
- The admin API stays on loopback by default (`FERRUM_ADMIN_BIND_ADDRESS` default `127.0.0.1`,
  upstream `docs/configuration.md:178`). `admin_ingress_cidrs` binds it on all interfaces with
  `FERRUM_ADMIN_ALLOWED_CIDRS = 127.0.0.1/32,<cidrs>` (`:179`). Loopback stays in the list for the
  local health probe. A `/0` entry is rejected, because Edge treats it as "no allowlist", and so
  is any prefix shorter than `/8` (IPv4) or `/32` (IPv6), in `admin_ingress_cidrs` and
  `ssh_ingress_cidrs`: a guard against accidental exposure, not a security boundary.
- The load balancer probe is a TCP connect on `http_port` (on `https_port` when
  `enable_http_listener = false`). The Application Health extension
  probes `http://localhost:9000/health` inside the guest. That drives rolling upgrades and
  automatic instance repair without exposing the admin listener.

## Upgrades

Do not upgrade this fleet in place to a version with a database migration, such as from Edge 1.4.0 or older to 1.5.0
or later in `database` or `cp` mode: the first new instance migrates the database, and an old one that is reimaged or
repaired cannot start on it any more. Create a second fleet with its own database instead ([upgrade
guide](../../../docs/guides/upgrading.md#before-you-start), "Fleets that a blueprint installs"). For other versions:

Changing `ferrum_edge_version` changes the scale set's custom data. Azure applies custom data at
provisioning, so existing instances keep the old version until they are reimaged. **Unverified:**
whether the Rolling upgrade policy re-runs cloud-init on existing instances for a custom-data-only
change. Roll the fleet explicitly, one batch at a time:
`az vmss reimage --resource-group <rg> --name <scale_set_name> --instance-ids <ids>`.
Alternatively, upgrade in place with `ansible/playbooks/upgrade.yml` using `ansible_inventory`. That
moves the instances to the Ansible role, which does not run the Key Vault helper, so it fits only a
fleet without `edge_secrets`; carry the module's inputs forward first (`ansible/README.md`, "Hosts
installed by cloud-init").

## Ansible

`ansible_inventory = { ferrum_edge = [<private IPs>] }`, plus `ferrum_dp` in dp mode. It is a
snapshot taken at apply time. Ansible needs SSH: set `ssh_ingress_cidrs` to your bastion or VPN
range, or use Azure Bastion. Port 22 is denied by default.

## Protocol limitations

- Standard Load Balancer passes TCP and UDP through at layer 4. HTTP/1.1, HTTP/2, gRPC,
  WebSocket and raw TCP pass through, and Edge terminates TLS. Client source IPs are preserved.
- HTTP/3 uses a separate UDP rule on the same frontend IP and port, with `SourceIP` distribution.
  QUIC connection migration to a new client address can land on another instance. Clients then
  fall back to a new handshake.
- Application Gateway and Front Door are layer-7 proxies. They terminate client connections and
  do not forward UDP/QUIC (or the client's TLS) to backends, so this blueprint does not use them.
  Put one in front only if you accept losing HTTP/3 and TLS termination at Edge.
- Health probes are TCP on the load balancer. Readiness (`/health` 503 while draining) is
  visible only to the in-guest Application Health extension.

## Inputs and outputs

| Name | Type | Default | Description |
|---|---|---|---|
| `stack_name` | `string` | required | Bastion stack name (metadata.name), a DNS label. |
| `environment` | `string` | required | Bastion environment name, a DNS label. |
| `target_name` | `string` | `null` | Bastion target name as a label (lowercase letters, digits, `-`), tagged `bastion-target` with the other ownership tags. Bastion always sets it; destroy requires it. |
| `region` | `string` | required | Azure location, for example westeurope. |
| `labels` | `map(string)` | `{}` | Tags for every resource that supports them; the ownership tags managed-by, bastion-stack and bastion-environment are always added. |
| `ferrum_edge_image` | `string` | `""` | Digest-pinned image reference. Accepted for the common interface; this VM blueprint installs the release binary instead. |
| `ferrum_edge_version` | `string` | required | Ferrum Edge release version, for example 1.0.1. |
| `ferrum_edge_binary_sha256` | `map(string)` | required | Release binary sha256 per architecture (x86_64, aarch64) from the lockfile. |
| `enable_http3` | `bool` | `false` | Open UDP on the HTTPS port end to end (LB rule, NSG rule, FERRUM_ENABLE_HTTP3). Needs enable_https_listener and frontend TLS. |
| `subscription_id` | `string` | `null` | Subscription ID (null uses ARM_SUBSCRIPTION_ID or the Azure CLI context). |
| `resource_group_name` | `string` | required | Resource group for the fleet. Existing unless create_resource_group is true. |
| `create_resource_group` | `bool` | `false` | Create resource_group_name (greenfield). Default false: brownfield first. |
| `name_prefix` | `string` | `null` | Resource name prefix (null = <stack_name>-<environment>). |
| `existing_edge_subnet_id` | `string` | `null` | Existing subnet for the instances; when set no network resources are created. |
| `existing_vnet_id` | `string` | `null` | Existing VNet in which to create the Edge subnet (when existing_edge_subnet_id is null). |
| `vnet_address_space` | `list(string)` | `["10.60.0.0/16"]` | Address space of a created VNet. |
| `edge_subnet_prefix` | `string` | `"10.60.0.0/24"` | Prefix of a created Edge subnet. |
| `create_nat_gateway` | `bool` | `true` | Attach a NAT gateway to a created Edge subnet (egress for instances without public IPs). |
| `ferrum_edge_binary_url_base` | `string` | `null` | Release asset base URL (null = GitHub release of ferrum_edge_version); point at a mirror for air-gapped installs. |
| `mode` | `string` | `"file"` | Edge mode: file, database or dp. |
| `namespace` | `string` | `"ferrum"` | Edge FERRUM_NAMESPACE. |
| `resources_yaml` | `string` | `""` | File-mode resources document (customer content, never credentials). |
| `edge_env` | `map(string)` | `{}` | Additional non-secret FERRUM_* settings. |
| `edge_secrets` | `map(string)` | `{}` | Edge base variable -> Key Vault secret name (optionally name/version) in key_vault_id. |
| `key_vault_id` | `string` | `null` | Key Vault (RBAC model) holding the Edge secrets. |
| `key_vault_access_scope` | `string` | `"secret"` | secret (per-secret role assignments, default) or vault. |
| `existing_user_assigned_identity_id` | `string` | `null` | Existing user-assigned identity for the fleet (null creates one). |
| `database_tls_mode` | `string` | `"verify-full"` | FERRUM_DB_TLS_MODE in database mode. |
| `vm_sku` | `string` | `"Standard_D2s_v5"` | VM size. |
| `instance_count` | `number` | `2` | Number of instances. |
| `zones` | `list(string)` | `["1", "2", "3"]` | Availability zones (empty for regions without zones). |
| `source_image` | `object(...)` | see variables.tf | Marketplace image (Ubuntu 24.04 LTS Gen2 by default). |
| `admin_username` | `string` | `"ferrumadmin"` | Local admin user (SSH key only). |
| `admin_ssh_public_key` | `string` | required | OpenSSH public key (required by Azure for Linux VMs; port 22 stays closed by default). |
| `os_disk_storage_account_type` | `string` | `"Premium_LRS"` | OS disk type. |
| `encryption_at_host_enabled` | `bool` | `false` | Encryption at host (requires the subscription feature). |
| `disk_encryption_set_id` | `string` | `null` | Disk encryption set for customer-managed keys (null = platform-managed keys). |
| `proxy_ingress_cidrs` | `list(string)` | required | Client CIDRs allowed to the proxy ports (required; no implicit 0.0.0.0/0). |
| `admin_ingress_cidrs` | `list(string)` | `[]` | CIDRs allowed to the Edge admin API (empty = admin on loopback, ports denied). |
| `ssh_ingress_cidrs` | `list(string)` | `[]` | CIDRs allowed to SSH (empty = denied). |
| `http_port` | `number` | `80` | Public HTTP port (Edge listens on it directly). |
| `https_port` | `number` | `443` | Public HTTPS (and HTTP/3) port (Edge listens on it directly). |
| `enable_http_listener` | `bool` | `true` | LB rule and NSG port for TCP http_port -> Edge on the same port. false sets FERRUM_PROXY_HTTP_PORT=0. |
| `enable_https_listener` | `bool` | `true` | LB rule and NSG port for TCP https_port -> Edge on the same port, TLS passthrough (needs frontend TLS settings in edge_env/edge_secrets except in dp mode). false sets FERRUM_PROXY_HTTPS_PORT=0. |
| `load_balancer_type` | `string` | `"public"` | public or internal. |
| `internal_frontend_ip` | `string` | `null` | Static private frontend IP for an internal load balancer. |
| `dns_zone_name` | `string` | `null` | Existing Azure DNS zone for an A record (null = no record). |
| `dns_zone_resource_group_name` | `string` | `null` | Resource group of dns_zone_name. |
| `dns_private_zone` | `bool` | `false` | dns_zone_name is a Private DNS zone. |
| `dns_record_name` | `string` | `null` | Relative record name (for example api). |

| Output | Description |
|---|---|
| `gateway_endpoints` | List of {name, address, port, protocol} for the Edge load balancer. |
| `database_url_secret_ref` | Key Vault reference of FERRUM_DB_URL used by the fleet (null outside database mode). A reference, never the value. |
| `ansible_inventory` | Group -> host list (private IPs at apply time). |
| `dns_fqdn` | FQDN of the optional DNS record. |
| `identity` | Fleet managed identity (principal and client IDs). |
| `network_created` | Which network resources this blueprint created. |
| `scale_set_name` | Scale set name. |
| `tags` | Tags applied to every resource that supports them (labels plus ownership tags). |

## Example

`terraform.tfvars.example` is a brownfield, database-mode example with HTTP/3 off. The
equivalent stack-file fragment (Bastion sets the common variables, and `mode` from
`products.edge.mode`, here `database`):

```yaml
infrastructure:
  provider: azure
  blueprint: azure-vmss-fleet
  ownership: managed
  variables:
    resource_group_name: rg-shop-prod-edge
    existing_edge_subnet_id: /subscriptions/.../subnets/snet-edge
    proxy_ingress_cidrs: [0.0.0.0/0]
    admin_ssh_public_key: ssh-ed25519 AAAA... replace-with-your-public-key
    key_vault_id: /subscriptions/.../vaults/kv-shop-prod
    edge_secrets:
      FERRUM_DB_URL: ferrum-edge-db-url
      FERRUM_ADMIN_JWT_SECRET: ferrum-admin-jwt
      FERRUM_FRONTEND_TLS_CERT_SOURCE: ferrum-edge-tls-cert
      FERRUM_FRONTEND_TLS_KEY_SOURCE: ferrum-edge-tls-key
```

The two TLS secrets are for the HTTPS listener, which is on by default. For an HTTP-only fleet, set
`enable_https_listener: false` and leave them out.

## Cost drivers

| Item | Default | Driver |
|---|---|---|
| VMs | 2 × Standard_D2s_v5 | `vm_sku`, `instance_count` |
| OS disks | 2 × Premium SSD (P4 class) | `os_disk_storage_account_type` |
| Standard Load Balancer | 1 | Rule count (one per enabled listener, plus one with HTTP/3) plus data processed |
| Public IPs | 1 (frontend) + 1 (NAT, created subnet only) | Standard static IPs are billed hourly |
| NAT gateway | created subnet only | Hourly plus per-GB processing |
| Key Vault | per operation | Reads at every boot (one per secret per instance) |
| Bandwidth | | Internet egress from the gateway |
| Azure DNS | optional | Zone and queries |
