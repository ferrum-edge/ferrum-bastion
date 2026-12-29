# dns (Google Cloud DNS)

One A record set in an **existing** Cloud DNS managed zone, public or private, pointing at the Edge
load balancer address. The module never creates or modifies zones. Delegation and zone ownership stay
with the customer (ADR-0008).

**The record set is authoritative.** `google_dns_record_set` manages the whole A record set named
`record_name`. The module does not check the zone first: a record set of that name that already
exists is replaced on apply, and destroy deletes it. So the plan is refused unless
`replaces_existing = true` says the name is free or may be taken over. When the name serves something
else, leave this module out and point a record at the address yourself.

There are no certificates here: TLS terminates on Edge (TLS passthrough). See the
[edge-mig-fleet](../edge-mig-fleet/README.md) README for loading the certificate from Secret Manager.
The module handles no secret.

Status: **experimental** (mocked tests only, through the gcp-mig-fleet blueprint; see
`tests/terraform/gcp/database_network.tftest.hcl`).

It needs OpenTofu or Terraform 1.11 or later.

## Inputs and outputs

| Name | Type | Default | Description |
|---|---|---|---|
| `project_id` | `string` | required | Project that owns the Cloud DNS managed zone. |
| `managed_zone` | `string` | required | Name of an existing Cloud DNS managed zone (public or private). |
| `record_name` | `string` | required | Fully qualified record name with trailing dot, for example api.example.com. |
| `replaces_existing` | `bool` | `false` | Acknowledges that an existing A record set named record_name in the zone is replaced on apply and deleted on destroy (google_dns_record_set is authoritative). Must be true. |
| `addresses` | `list(string)` | required | IPv4 addresses for the A record (the load balancer address). |
| `ttl` | `number` | `300` | Record TTL in seconds. |

| Output | Description |
|---|---|
| `fqdn` | Record name without the trailing dot. |

## Usage

```hcl
module "dns" {
  source            = "../../modules/gcp/dns"
  project_id        = "shop-prod-dns"
  managed_zone      = "example-com"
  record_name       = "api.example.com."
  replaces_existing = true # the name is free, or this record set may replace what it holds
  addresses         = [module.fleet.load_balancer_address]
}
```

## Cost drivers

The managed zone (customer-owned) is billed per month, plus queries.
