# edge-vmss-fleet (Azure)

Ferrum Edge on an Azure Linux Virtual Machine Scale Set behind a Standard Load Balancer that passes
TCP (and UDP for HTTP/3) straight through to Edge. Each instance installs the official release
binary, verified by sha256, with the canonical systemd unit. Both come from
[`../../common/edge-cloud-init`](../../common/edge-cloud-init/README.md). There is no container
runtime and no Bastion agent on the hosts (ADR-0001).

Status: **experimental**. Validated with `tofu validate`, mocked `tofu test`, checkov and trivy
(`tests/terraform/azure/run.sh`). It has not been applied to a real subscription (ADR-0009).

It needs OpenTofu or Terraform 1.11 or later.

## What it creates

| Resource | Notes |
|---|---|
| `azurerm_linux_virtual_machine_scale_set` | Spread across `zones`, no public IPs, SSH key only. Trusted Launch (secure boot, vTPM). Rolling upgrades and automatic instance repair follow the in-guest Application Health extension. |
| `azurerm_lb` with its pool, probe and rules | `http_port`/TCP and `https_port`/TCP to the same port on the instances, plus a UDP rule on `https_port` with `enable_http3`. Floating IP and outbound SNAT are off. The probe is a TCP connect. |
| `azurerm_public_ip` | The frontend, only with `load_balancer_type = "public"` |
| `azurerm_network_security_group` | On the NICs, never on a shared subnet. Allows the enabled proxy ports from `proxy_ingress_cidrs`; allows the admin ports and SSH only from explicit CIDRs and denies them otherwise. |
| `azurerm_user_assigned_identity` | Unless `existing_user_assigned_identity_id` is set |
| `azurerm_role_assignment` | "Key Vault Secrets User", one per declared secret, or one on the vault with `key_vault_access_scope = "vault"` |

Ports, health checks, upgrades and protocol limits are described in the
[azure-vmss-fleet blueprint README](../../../blueprints/azure-vmss-fleet/README.md).

## Secrets

Secrets are references (ADR-0006). `edge_secrets` maps an Edge base variable to a secret name in
`key_vault_id`, optionally `<name>/<version>`. The module never reads a value: state, plans and
custom data hold only the names and the vault URL.

Edge's `_AZURE` references accept only a client secret, not a managed identity
([`docs/providers/azure.md`](../../../../docs/providers/azure.md)). So the instances fetch the
values themselves:

1. The fleet identity gets "Key Vault Secrets User" on each declared secret, and on no other. With
   `key_vault_access_scope = "vault"` it gets the role on the whole vault, other secrets included. With
   `create_role_assignments = false` it gets nothing here: assign the role yourself. The vault must use
   the Azure RBAC authorization model; the plan is refused otherwise.
2. `ferrum-edge-azure-secrets.service` runs before Edge on every boot. It reads each secret with the
   managed identity and writes `/run/ferrum-secrets/<NAME>` (tmpfs, mode 0440, root:ferrum).
3. The env file sets `<NAME>_FILE` to that path, and Edge reads it at startup.

`resources_yaml` and `edge_env` do travel in custom data and state. Never put a credential in them.

Refused at plan time when missing:
- `edge_secrets` without `key_vault_id`
- **database**: `FERRUM_DB_URL` and `FERRUM_ADMIN_JWT_SECRET` in `edge_secrets`
- **dp**: `FERRUM_ADMIN_JWT_SECRET` and `FERRUM_CP_DP_GRPC_JWT_SECRET` in `edge_secrets`, and
  `FERRUM_DP_CP_GRPC_URLS` in `edge_env`
- `enable_https_listener` (default on) outside dp mode, and `enable_http3` in every mode: a frontend
  TLS certificate and key (`FERRUM_FRONTEND_TLS_CERT_SOURCE` and `FERRUM_FRONTEND_TLS_KEY_SOURCE`, or
  the `_PATH` forms)

## Inputs and outputs

| Name | Type | Default | Description |
|---|---|---|---|
| `name_prefix` | `string` | required | Name prefix of the identity, network security group, public IP, load balancer and scale set. |
| `resource_group_name` | `string` | required | Existing resource group for the fleet. |
| `location` | `string` | required | Azure region. |
| `tags` | `map(string)` | `{}` | Tags applied to every resource that supports them (the blueprint passes the render-contract labels). |
| `subnet_id` | `string` | required | Subnet for the scale set NICs (existing or from the network module). It needs an egress path (NAT gateway, firewall or proxy) to download the release binary and reach Key Vault. |
| `stack_name` | `string` | required | Bastion stack name (metadata.name); recorded on the hosts by the common cloud-init module. |
| `environment` | `string` | required | Bastion environment name. |
| `ferrum_edge_version` | `string` | required | Ferrum Edge release version, for example 1.0.1 (catalog/products/edge.yaml). |
| `ferrum_edge_binary_url_base` | `string` | `null` | HTTPS directory URL of the release assets ending in /; {version} is substituted. Null uses `https://github.com/ferrum-edge/ferrum-edge/releases/download/v<version>/` (catalog binaryReleaseUrl). Integrity comes from ferrum_edge_binary_sha256. |
| `ferrum_edge_binary_sha256` | `map(string)` | required | Release binary sha256 per architecture (keys x86_64 and aarch64), from the lockfile/catalog. Installation fails closed on mismatch. |
| `mode` | `string` | `"file"` | Edge operating mode for the fleet: file, database or dp (cp is not a proxy fleet). |
| `namespace` | `string` | `"ferrum"` | Edge FERRUM_NAMESPACE. |
| `resources_yaml` | `string` | `""` | File-mode resources document (customer content; Bastion only delivers it). Empty uses the upstream chart's minimal document. It travels in custom data and state: never put credentials in it. |
| `enable_http3` | `bool` | `false` | Open UDP on the HTTPS port end to end (LB rule, NSG rule) and enable FERRUM_ENABLE_HTTP3. Requires enable_https_listener and frontend TLS material. |
| `edge_env` | `map(string)` | `{}` | Additional non-secret FERRUM_* settings (documented upstream in docs/configuration.md). Secrets go in edge_secrets; listener ports and admin exposure are owned by this module's variables. |
| `database_type` | `string` | `"postgres"` | FERRUM_DB_TYPE in database mode. |
| `database_tls_mode` | `string` | `"verify-full"` | FERRUM_DB_TLS_MODE in database mode. verify-full works with Azure Database for PostgreSQL (publicly trusted server certificate, FQDN in the URL). |
| `key_vault_id` | `string` | `null` | Resource ID of the Key Vault (RBAC authorization model) holding the Edge secrets. Required when edge_secrets is not empty. |
| `edge_secrets` | `map(string)` | `{}` | Map of Edge base variable name (for example FERRUM_ADMIN_JWT_SECRET, FERRUM_DB_URL, FERRUM_FRONTEND_TLS_KEY_SOURCE) to a Key Vault secret name, optionally '`<name>/<version>`' to pin a version. By default the fleet identity is granted read on exactly these secrets (key_vault_access_scope, create_role_assignments). |
| `key_vault_access_scope` | `string` | `"secret"` | Scope of the 'Key Vault Secrets User' role assignment: 'secret' (one assignment per declared secret, least privilege) or 'vault'. |
| `key_vault_token_resource` | `string` | `"https://vault.azure.net"` | Entra ID resource for Key Vault tokens (https://vault.azure.net in Azure public cloud; differs in sovereign clouds). |
| `existing_user_assigned_identity_id` | `string` | `null` | Use an existing user-assigned managed identity instead of creating one. |
| `create_role_assignments` | `bool` | `true` | Create the Key Vault role assignments for the fleet identity. Set false only if they are managed elsewhere. |
| `vm_sku` | `string` | `"Standard_D2s_v5"` | VM size. The binary architecture is detected on the host (x86_64 or aarch64); pick a matching source_image. |
| `instance_count` | `number` | `2` | Number of scale set instances. |
| `zones` | `list(string)` | `["1", "2", "3"]` | Availability zones for instances and the load balancer frontend. Empty for regions without zones. |
| `source_image` | `object(...)` | see variables.tf | Marketplace image. Default: Ubuntu 24.04 LTS Gen2 (cloud-init and python3 are required on the image). |
| `admin_username` | `string` | `"ferrumadmin"` | Local admin user name (SSH key only; password authentication is disabled). |
| `admin_ssh_public_key` | `string` | required | OpenSSH public key for the admin user. Azure requires one credential on Linux VMs; port 22 stays closed unless ssh_ingress_cidrs is set. |
| `os_disk_storage_account_type` | `string` | `"Premium_LRS"` | OS disk type. |
| `os_disk_size_gb` | `number` | `30` | OS disk size in GiB. |
| `encryption_at_host_enabled` | `bool` | `false` | Encrypt temp disk and caches at the host. Requires the EncryptionAtHost feature registered on the subscription. |
| `disk_encryption_set_id` | `string` | `null` | Disk encryption set for customer-managed keys. Null uses platform-managed keys (managed disks are always encrypted at rest). |
| `secure_boot_enabled` | `bool` | `true` | Trusted Launch secure boot (Gen2 image required). |
| `vtpm_enabled` | `bool` | `true` | Trusted Launch vTPM (Gen2 image required). |
| `rolling_upgrade_policy` | `object(...)` | see variables.tf | Rolling upgrade policy for model changes (new Edge version, cloud-init or image). |
| `automatic_instance_repair` | `bool` | `true` | Replace instances the Application Health extension reports unhealthy after the grace period. |
| `health_grace_period` | `string` | `"PT10M"` | ISO 8601 grace period before automatic repair acts on a new instance (binary download, secret fetch, start). |
| `health_probe` | `object(...)` | see variables.tf | In-guest Application Health extension probe. It runs inside each VM against localhost, so the Edge admin API can stay on loopback. Default: GET http://localhost:9000/health (readiness). |
| `proxy_ingress_cidrs` | `list(string)` | required | Client CIDRs allowed to reach the proxy ports (for a public gateway, ["0.0.0.0/0"] — set it explicitly). |
| `admin_ingress_cidrs` | `list(string)` | `[]` | CIDRs allowed to reach the Edge admin API directly on the instances. Empty (default) keeps the admin API on loopback and denies the admin ports in the NSG. |
| `admin_ports` | `list(number)` | `[9000, 9443]` | Edge admin listener ports covered by the admin NSG rules (admin-http 9000, admin-https 9443 per catalog). |
| `ssh_ingress_cidrs` | `list(string)` | `[]` | CIDRs allowed to SSH to the instances. Empty (default) denies port 22 in the NSG. |
| `http_port` | `number` | `80` | Public HTTP port. Edge listens on this port directly (no port translation) so Alt-Svc and redirects stay correct. |
| `https_port` | `number` | `443` | Public HTTPS port (TCP, and UDP for HTTP/3). Edge listens on it directly: HTTP/3 Alt-Svc advertises FERRUM_PROXY_HTTPS_PORT, so the public and listener ports must match. |
| `enable_http_listener` | `bool` | `true` | LB rule and NSG port for TCP http_port -> Edge plaintext proxy on the same port. false sets FERRUM_PROXY_HTTP_PORT=0 (listener off). |
| `enable_https_listener` | `bool` | `true` | LB rule and NSG port for TCP https_port -> Edge TLS proxy on the same port (TLS passthrough: certificates live in Edge). Requires `FERRUM_FRONTEND_TLS_CERT_*/KEY_*` in edge_env or edge_secrets except in dp mode. false sets FERRUM_PROXY_HTTPS_PORT=0. |
| `load_balancer_type` | `string` | `"public"` | public (Standard public IP frontend) or internal (private frontend in subnet_id). |
| `internal_frontend_ip` | `string` | `null` | Static private frontend IP for an internal load balancer (null = dynamic). |
| `nsg_priority_base` | `number` | `200` | Lowest NSG priority this module uses; the allow rules occupy base..base+30, the explicit denies base+1000 (admin) and base+1010 (SSH). |

| Output | Description |
|---|---|
| `load_balancer_address` | Frontend IP of the load balancer (public or private). |
| `gateway_endpoints` | Render-contract gateway endpoints of the enabled listeners: list of {name, address, port, protocol}. |
| `ansible_inventory` | Group -> host list snapshot (private IPs at apply time). |
| `scale_set_id` | Scale set resource ID. |
| `scale_set_name` | Scale set name. |
| `identity` | User-assigned managed identity of the fleet. |
| `network_security_group_id` | NSG attached to the scale set NICs. |
| `secret_references` | Edge base variable -> Key Vault secret URL (references, never values). |

## Usage

```hcl
module "fleet" {
  source              = "../../modules/azure/edge-vmss-fleet"
  name_prefix         = "shop-prod"
  stack_name          = "shop"
  environment         = "prod"
  resource_group_name = "rg-shop-prod-edge"
  location            = "westeurope"
  subnet_id           = module.network.edge_subnet_id
  proxy_ingress_cidrs = ["0.0.0.0/0"]

  ferrum_edge_version       = var.ferrum_edge_version       # catalog/products/edge.yaml
  ferrum_edge_binary_sha256 = var.ferrum_edge_binary_sha256 # catalog/products/edge.yaml
  admin_ssh_public_key      = var.admin_ssh_public_key
  mode                      = "database"

  key_vault_id = "/subscriptions/00000000-0000-0000-0000-000000000000/resourceGroups/rg-shop-prod/providers/Microsoft.KeyVault/vaults/kv-shop-prod"
  edge_secrets = {
    FERRUM_DB_URL                   = "ferrum-edge-db-url"
    FERRUM_ADMIN_JWT_SECRET         = "ferrum-admin-jwt"
    FERRUM_FRONTEND_TLS_CERT_SOURCE = "ferrum-edge-tls-cert"
    FERRUM_FRONTEND_TLS_KEY_SOURCE  = "ferrum-edge-tls-key"
  }
}
```

## Brownfield usage and imports

The module never modifies the subnet, the Key Vault or an existing identity; it only adds role
assignments on the declared secrets, or on the vault with `key_vault_access_scope = "vault"`. An existing
identity keeps the permissions it already has. Set
`create_role_assignments = false` when those are managed elsewhere.
To adopt resources created by hand, use `import` blocks; the
[blueprint README](../../../blueprints/azure-vmss-fleet/README.md#brownfield-first) has examples.

## Cost drivers

| Item | Driver |
|---|---|
| VMs | `vm_sku` × `instance_count` (default 2 × Standard_D2s_v5) |
| OS disks | `os_disk_storage_account_type`, `os_disk_size_gb`, one per instance |
| Standard Load Balancer | Rule count (one per enabled listener, plus one with HTTP/3) plus data processed |
| Public IPv4 | One Standard static address (public frontend only) |
| Key Vault | Operations: one read per secret per instance boot |
