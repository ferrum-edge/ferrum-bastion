# dns (AWS Route 53)

Alias records (A, plus AAAA when `ipv6 = true`) in an **existing** hosted zone, pointing at the
Edge NLB with `evaluate_target_health = true`. The module never creates or modifies hosted zones.
Delegation and zone ownership stay with the customer (ADR-0008).

There are no certificates here: TLS terminates on Edge (TLS passthrough), so ACM certificates do
not apply. See the edge-vm-fleet README for loading the certificate from Secrets Manager.

Status: **experimental** (mocked tests only; see `tests/terraform/aws/dns.tftest.hcl`).

## Inputs and outputs

| Name | Type | Default | Description |
|---|---|---|---|
| `zone_id` | `string` | `null` | Existing hosted zone ID. Either zone_id or zone_name is required. |
| `zone_name` | `string` | `null` | Existing hosted zone name (looked up when zone_id is null). |
| `private_zone` | `bool` | `false` | Look up a private hosted zone by name. |
| `record_names` | `list(string)` | required | Record names (relative to the zone or fully qualified) to alias to the target. |
| `alias_target_dns_name` | `string` | required | DNS name of the alias target (the NLB). |
| `alias_target_zone_id` | `string` | required | Canonical hosted zone ID of the alias target (aws_lb.zone_id). |
| `ipv6` | `bool` | `false` | Also create AAAA alias records (only when the target is dualstack). |

| Output | Description |
|---|---|
| `fqdns` | Fully qualified names of the created records (deduplicated across A/AAAA). |
| `zone_id` | Hosted zone the records live in. |

## Usage

```hcl
module "dns" {
  source                = "../../modules/aws/dns"
  zone_name             = "example.com"
  record_names          = ["api"]
  alias_target_dns_name = module.fleet.lb_dns_name
  alias_target_zone_id  = module.fleet.lb_zone_id
}
```

Existing records with the same name and type make the apply fail rather than be overwritten
(`allow_overwrite` is not set). To adopt one, import it. Keys are `<record name>-<type>`:

```hcl
import {
  to = module.dns.aws_route53_record.alias["api-A"]
  id = "Z0123456789ABCDEFGHIJ_api.example.com_A"
}
```

## Cost drivers

Alias queries to an ELB are free. The hosted zone (customer-owned) is billed per month.
