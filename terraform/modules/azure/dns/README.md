# dns (Azure DNS)

One A record in an **existing** Azure DNS zone, public or private (`private_zone = true`), pointing
at the Edge load balancer frontend. The module never creates or modifies zones. Delegation and zone
ownership stay with the customer (ADR-0008).

There are no certificates here: TLS terminates on Edge (TLS passthrough). See the
[edge-vmss-fleet](../edge-vmss-fleet/README.md) README for loading the certificate from Key Vault.
The module handles no secret.

Status: **experimental** (`tofu validate` only: no mocked test covers this module).

It needs OpenTofu or Terraform 1.11 or later.

## Inputs and outputs

| Name | Type | Default | Description |
|---|---|---|---|
| `zone_name` | `string` | required | Existing Azure DNS zone (public or private) that receives the record, for example example.com. |
| `zone_resource_group_name` | `string` | required | Resource group of the DNS zone. |
| `private_zone` | `bool` | `false` | true for an Azure Private DNS zone, false for a public Azure DNS zone. |
| `record_name` | `string` | required | Relative record name, for example api (use @ for the apex). |
| `addresses` | `list(string)` | required | IPv4 addresses for the A record (the load balancer frontend). |
| `ttl` | `number` | `300` | Record TTL in seconds. |
| `tags` | `map(string)` | `{}` | Tags applied to the record set. |

| Output | Description |
|---|---|
| `fqdn` | Fully qualified name of the record. |

## Usage

```hcl
module "dns" {
  source                   = "../../modules/azure/dns"
  zone_name                = "example.com"
  zone_resource_group_name = "rg-shop-dns"
  record_name              = "api"
  addresses                = [module.fleet.load_balancer_address]
}
```

An A record set that already has this name makes the apply fail rather than be overwritten. To adopt
one, import it:

```hcl
import {
  to = module.dns.azurerm_dns_a_record.edge[0]
  id = "/subscriptions/00000000-0000-0000-0000-000000000000/resourceGroups/rg-shop-dns/providers/Microsoft.Network/dnsZones/example.com/A/api"
}
```

In a private zone the address is `module.dns.azurerm_private_dns_a_record.edge[0]`, and the ID has
`privateDnsZones` in place of `dnsZones`.

## Cost drivers

The zone (customer-owned) is billed per month, plus queries.
