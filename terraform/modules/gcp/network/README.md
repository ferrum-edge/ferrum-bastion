# network (Google Cloud)

Brownfield first (ADR-0008). An existing VPC or subnetwork is referenced and never modified; only
what is missing is created:

- **`existing_network_self_link` and `existing_subnetwork_self_link` set** (ownership: referenced).
  Nothing is created, unless `create_cloud_nat = true`.
- **Only `existing_network_self_link` set.** The module adds one regional subnetwork and Cloud NAT to
  that VPC.
- **Neither set** (ownership: managed). It creates a custom-mode VPC with regional routing, the
  subnetwork and Cloud NAT.

What a created subnetwork looks like:
- Private Google Access is on, so instances reach Secret Manager without NAT.
- VPC flow logs are on, at the rate `flow_log_sampling`.
- Cloud NAT covers that subnetwork only. Instances have no external IPs and need it to download the
  release binary.

With `create_subnetwork = false` the module creates or references only the VPC, for a database-only
deployment. `create_cloud_nat = true` still adds Cloud NAT then, and needs an existing subnetwork.

The module creates everything in `project_id`, so an existing VPC it adds to must be in that project.

The module creates no firewall rules: the [edge-mig-fleet](../edge-mig-fleet/README.md) module
adds its own, scoped to the fleet's network tag. It handles no secret.

Status: **experimental** (mocked tests only; see
`tests/terraform/gcp/database_network.tftest.hcl`).

It needs OpenTofu or Terraform 1.11 or later.

## Inputs and outputs

| Name | Type | Default | Description |
|---|---|---|---|
| `project_id` | `string` | required | Project that owns the network resources. |
| `region` | `string` | required | Region of the subnetwork, Cloud Router and Cloud NAT. |
| `name_prefix` | `string` | required | Prefix for every resource this module creates (lowercase letters, digits, hyphens). |
| `existing_network_self_link` | `string` | `null` | Self link (or `projects/<p>/global/networks/<name>`) of an existing VPC. When set, no VPC is created. |
| `existing_subnetwork_self_link` | `string` | `null` | Self link of an existing subnetwork in var.region. When set, no subnetwork is created (existing_network_self_link is then required too). |
| `subnet_cidr` | `string` | `"10.70.0.0/24"` | Primary range of the subnetwork created when existing_subnetwork_self_link is null. |
| `create_subnetwork` | `bool` | `true` | Create a subnetwork when existing_subnetwork_self_link is null. Set false for a database-only deployment (Private Service Access needs only the VPC). |
| `create_cloud_nat` | `bool` | `null` | Create a Cloud Router + Cloud NAT for egress (instances have no external IPs). null = only when this module creates the subnetwork; true also adds NAT to an existing network (skip it if the VPC already has NAT in this region). |
| `flow_log_sampling` | `number` | `0.5` | VPC flow log sampling rate for a created subnetwork (0 disables flow logs). |

| Output | Description |
|---|---|
| `network_self_link` | VPC self link (existing or created). |
| `subnetwork_self_link` | Subnetwork self link (existing or created). |
| `created` | Which network resources this module created. |

The resources of this module take no labels: the Google provider has no `labels` argument for them.
Find them by name (`<name_prefix>-vpc`, `<name_prefix>-edge`, `<name_prefix>-nat`).

## Usage

```hcl
module "network" {
  source                     = "../../modules/gcp/network"
  project_id                 = "shop-prod-edge" # the project of the VPC
  region                     = "europe-west1"
  name_prefix                = "shop-prod"
  existing_network_self_link = "projects/shop-prod-edge/global/networks/shop"
  subnet_cidr                = "10.20.4.0/24" # a free range of that VPC
}
```

`existing_subnetwork_self_link` needs `existing_network_self_link`; the plan is refused otherwise.

## Importing a hand-made VPC

To adopt resources rather than reference them, add `import` blocks in the root module and leave the
existing self links unset:

```hcl
import {
  to = module.network.google_compute_network.this[0]
  id = "projects/shop-prod-edge/global/networks/shop-prod-vpc"
}
```

The project, the names (`<name_prefix>-vpc`, `<name_prefix>-edge`, `<name_prefix>-nat`) and the range
must match, or the plan will replace the resources. Referencing is almost always the better choice.

## Cost drivers

| Item | Driver |
|---|---|
| Cloud NAT | Per VM-hour plus per-GB processing, and the external addresses it allocates |
| Flow logs | Cloud Logging ingestion; `flow_log_sampling = 0` turns them off |
