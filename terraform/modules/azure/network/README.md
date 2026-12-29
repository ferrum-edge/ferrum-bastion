# network (Azure)

Brownfield first (ADR-0008). Each subnet is decided on its own, in this order:

1. **An existing subnet ID is set** (`existing_edge_subnet_id`, `existing_postgres_subnet_id`;
   ownership: referenced). Nothing is created for it, and it is never modified.
2. **`existing_vnet_id` is set.** The module adds the missing subnet to that virtual network.
3. **Neither is set** (ownership: managed). It creates a virtual network with `vnet_address_space`
   and the subnets in it.

What a created subnet looks like:
- **Edge subnet** (`create_edge_subnet`, default on): default outbound access is off. With
  `create_nat_gateway` it gets a NAT gateway with one static public IP, because instances have no
  public IPs and still need egress for the release binary and Key Vault.
- **PostgreSQL subnet** (`create_postgres_subnet`, default off): delegated to
  `Microsoft.DBforPostgreSQL/flexibleServers`, default outbound access off, no NAT gateway.

The NAT gateway is never attached to an existing subnet. That subnet needs an egress path of its own.
The module creates no network security group: the
[edge-vmss-fleet](../edge-vmss-fleet/README.md) module puts one on the scale set NICs. It handles no
secret.

Status: **experimental** (mocked tests only; see
`tests/terraform/azure/database_network.tftest.hcl`).

It needs OpenTofu or Terraform 1.11 or later.

## Inputs and outputs

| Name | Type | Default | Description |
|---|---|---|---|
| `name_prefix` | `string` | required | Prefix for every resource this module creates (letters, digits and hyphens). |
| `resource_group_name` | `string` | required | Existing resource group that receives any network resources this module creates. |
| `location` | `string` | required | Azure region (for example westeurope). |
| `tags` | `map(string)` | `{}` | Tags applied to every resource this module creates that supports them. |
| `existing_edge_subnet_id` | `string` | `null` | Resource ID of an existing subnet for the Edge instances. When set, no Edge subnet or NAT gateway is created. A PostgreSQL subnet created by this module goes into a new virtual network unless existing_vnet_id is set. |
| `existing_postgres_subnet_id` | `string` | `null` | Resource ID of an existing subnet delegated to Microsoft.DBforPostgreSQL/flexibleServers. When set, no PostgreSQL subnet is created. |
| `existing_vnet_id` | `string` | `null` | Resource ID of an existing virtual network in which missing subnets are created. Ignored for a subnet whose existing ID is given. |
| `vnet_address_space` | `list(string)` | `["10.60.0.0/16"]` | Address space of the virtual network created when neither existing_vnet_id nor existing subnets cover the need. |
| `edge_subnet_prefix` | `string` | `"10.60.0.0/24"` | Address prefix of the Edge subnet created when existing_edge_subnet_id is null. |
| `create_edge_subnet` | `bool` | `true` | Create an Edge subnet when existing_edge_subnet_id is null. Set false for a database-only deployment. |
| `create_postgres_subnet` | `bool` | `false` | Create a subnet delegated to PostgreSQL Flexible Server when existing_postgres_subnet_id is null. |
| `postgres_subnet_prefix` | `string` | `"10.60.1.0/24"` | Address prefix of the delegated PostgreSQL subnet created when create_postgres_subnet is true. |
| `create_nat_gateway` | `bool` | `true` | Attach a new NAT gateway to the Edge subnet this module creates, so instances without public IPs can download the release binary and reach Key Vault. Never applied to an existing subnet. |

| Output | Description |
|---|---|
| `edge_subnet_id` | Subnet ID for the Edge instances (existing or created); null when no Edge subnet is wanted. |
| `postgres_subnet_id` | Delegated PostgreSQL subnet ID (existing or created); null when none is wanted. |
| `vnet_id` | Virtual network ID (existing_vnet_id when set, otherwise the created VNet); null when there is neither. |
| `created` | Which network resources this module created (false means referenced or not wanted). |
| `nat_public_ip` | Egress public IP of the created NAT gateway (null when none was created). |

## Usage

```hcl
module "network" {
  source              = "../../modules/azure/network"
  name_prefix         = "shop-prod"
  resource_group_name = "rg-shop-prod-edge"
  location            = "westeurope"
  existing_vnet_id    = "/subscriptions/00000000-0000-0000-0000-000000000000/resourceGroups/rg-network/providers/Microsoft.Network/virtualNetworks/vnet-shop"
  edge_subnet_prefix  = "10.20.4.0/24" # a free range of that VNet
}
```

`existing_vnet_id` must be the full resource ID. The subnet is created in the VNet's resource group,
the NAT gateway and its public IP in `resource_group_name`.

## Importing a hand-made VNet

To adopt resources rather than reference them, add `import` blocks in the root module and leave
`existing_vnet_id` and the existing subnet IDs unset:

```hcl
import {
  to = module.network.azurerm_virtual_network.this[0]
  id = "/subscriptions/00000000-0000-0000-0000-000000000000/resourceGroups/rg-shop-prod-edge/providers/Microsoft.Network/virtualNetworks/shop-prod-vnet"
}
```

The resource group (`resource_group_name`) and the names (`<name_prefix>-vnet`, `<name_prefix>-edge`,
`<name_prefix>-postgres`) must match, or the plan will replace the resources. Referencing is almost
always the better choice.

## Cost drivers

| Item | Driver |
|---|---|
| NAT gateway | Hourly charge plus per-GB processing (created Edge subnet only) |
| Public IPv4 | One Standard static address for the NAT gateway, billed hourly |
