# edge-mig-fleet (Google Cloud)

Ferrum Edge on a regional managed instance group (MIG) behind a regional external passthrough Network
Load Balancer that passes TCP (and UDP for HTTP/3) straight through to Edge. Each instance installs
the official release binary, verified by sha256, with the canonical systemd unit. Both come from
[`../../common/edge-cloud-init`](../../common/edge-cloud-init/README.md). There is no container
runtime and no Bastion agent on the hosts (ADR-0001).

Status: **experimental**. Validated with `tofu validate`, mocked `tofu test`, checkov and trivy
(`tests/terraform/gcp/run.sh`). It has not been applied to a real project (ADR-0009).

It needs OpenTofu or Terraform 1.11 or later.

## What it creates

| Resource | Notes |
|---|---|
| `google_compute_instance_template` | No external IP, Shielded VM, OS Login on, project-wide SSH keys blocked, serial port off |
| `google_compute_region_instance_group_manager` | `target_size` instances, autohealing, proactive replacement with a surge and zero unavailable |
| `google_compute_address`, forwarding rules, backend services | One external address. TCP on the enabled proxy ports, plus UDP on `https_port` with `enable_http3`. No port translation. |
| `google_compute_region_health_check` | Two TCP checks on the proxy port: load balancer and autohealing |
| `google_compute_firewall` | Scoped to the network tag `<name_prefix>-edge`. Allows the enabled proxy ports from `proxy_ingress_cidrs`; the health-checked port only (`http_port`, or `https_port` when `enable_http_listener = false`) from the Google health checkers; the admin ports from `admin_ingress_cidrs`; SSH from IAP with `enable_iap_ssh`. Denies the admin ports and SSH otherwise. |
| `google_service_account` | Unless `existing_service_account_email` is set |
| `google_secret_manager_secret_iam_member` | `roles/secretmanager.secretAccessor`, one per declared secret, never project-wide |

Ports, health checks, updates and protocol limits are described in the
[gcp-mig-fleet blueprint README](../../../blueprints/gcp-mig-fleet/README.md).

## Secrets

Secrets are references (ADR-0006). `edge_secrets` maps an Edge base variable to a Secret Manager
secret (`{secret, project, version}`). The module writes only
`<NAME>_GCP = projects/<project>/secrets/<secret>/versions/<version>` to the instances. Edge resolves
it at startup with the attached service account. The module never reads a value, so state, plans and
instance metadata hold only references.

`resources_yaml` and `edge_env` do travel in instance metadata and state. Never put a credential in
them. `database_ca_cert_pem` is there too; it is a public certificate.

Refused at plan time when missing:
- **database**: `FERRUM_DB_URL` and `FERRUM_ADMIN_JWT_SECRET`
- **dp**: `FERRUM_ADMIN_JWT_SECRET`, `FERRUM_CP_DP_GRPC_JWT_SECRET` and `FERRUM_DP_CP_GRPC_URLS`
- `enable_https_listener` (default on) outside dp mode, and `enable_http3` in every mode: a frontend
  TLS certificate and key (`FERRUM_FRONTEND_TLS_CERT_SOURCE` and `FERRUM_FRONTEND_TLS_KEY_SOURCE`, or
  the `_PATH` forms)
- `database_tls_mode = "verify-ca"`: `database_ca_cert_pem`

## Inputs and outputs

| Name | Type | Default | Description |
|---|---|---|---|
| `project_id` | `string` | required | Project for the fleet. |
| `region` | `string` | required | Region of the regional MIG and the regional passthrough Network Load Balancer. |
| `name_prefix` | `string` | required | Prefix for every resource this module creates (lowercase letters, digits, hyphens). |
| `labels` | `map(string)` | `{}` | Labels for labelable resources. Keys and values are sanitized to GCP rules (lowercase [a-z0-9_-], 63 characters). |
| `network_self_link` | `string` | required | VPC self link (existing or from the network module). |
| `subnetwork_self_link` | `string` | required | Subnetwork self link in var.region. Instances need egress (Cloud NAT or equivalent) to download the release binary; Private Google Access is enough for Secret Manager. |
| `stack_name` | `string` | required | Bastion stack name (DNS label); recorded on the hosts by the common cloud-init module. |
| `environment` | `string` | required | Bastion environment name (DNS label). |
| `ferrum_edge_version` | `string` | required | Ferrum Edge release version, for example 1.0.1. |
| `ferrum_edge_binary_url_base` | `string` | `null` | HTTPS directory URL of the release assets ending in /; {version} is substituted. Null uses the GitHub release (catalog binaryReleaseUrl). Integrity comes from ferrum_edge_binary_sha256. |
| `ferrum_edge_binary_sha256` | `map(string)` | required | Release binary sha256 per architecture (keys x86_64 and aarch64). Installation fails closed on mismatch. |
| `mode` | `string` | `"file"` | Edge operating mode for the fleet: file, database or dp. |
| `namespace` | `string` | `"ferrum"` | Edge FERRUM_NAMESPACE. |
| `resources_yaml` | `string` | `""` | File-mode resources document (customer content). Empty uses the upstream chart's minimal document. It travels in instance metadata and state: never put credentials in it. |
| `enable_http3` | `bool` | `false` | Add a UDP forwarding rule on the HTTPS port (same IP), a UDP backend service and a UDP firewall rule, and enable FERRUM_ENABLE_HTTP3. Requires enable_https_listener and frontend TLS material. |
| `edge_env` | `map(string)` | `{}` | Additional non-secret FERRUM_* settings (docs/configuration.md). Secrets go in edge_secrets; ports and admin exposure are owned by this module's variables. |
| `database_type` | `string` | `"postgres"` | FERRUM_DB_TYPE in database mode. |
| `database_tls_mode` | `string` | `"require"` | FERRUM_DB_TLS_MODE in database mode. Cloud SQL private IP URLs carry an IP, so use require, or verify-ca with database_ca_cert_pem (the Cloud SQL server CA). |
| `database_ca_cert_pem` | `string` | `null` | PEM CA for FERRUM_DB_TLS_CA_CERT_PATH (public certificate, written to /etc/ferrum/db-ca.pem). Required for verify-ca. |
| `edge_secrets` | `map(object(...))` | `{}` | Map of Edge base variable name (FERRUM_ADMIN_JWT_SECRET, FERRUM_DB_URL, ...) to a Secret Manager secret {secret, project (default project_id), version (default latest)}. Edge resolves them natively as `<NAME>_GCP` = `projects/<p>/secrets/<s>/versions/<v>`, and the fleet service account gets roles/secretmanager.secretAccessor on exactly these secrets. |
| `existing_service_account_email` | `string` | `null` | Use an existing service account instead of creating a dedicated one. The Compute Engine and App Engine default service accounts are refused: they may hold the project Editor role (automatic grant unless the iam.automaticIamGrantsForDefaultServiceAccounts organization policy is enforced). |
| `machine_type` | `string` | `"e2-standard-2"` | Machine type. The binary architecture is detected on the host; pick a matching source_image (t2a/c4a need an arm64 image). |
| `source_image` | `string` | `"projects/ubuntu-os-cloud/global/images/family/ubuntu-2404-lts-amd64"` | Boot image. It must include cloud-init (GCE Debian images do not); Ubuntu LTS does. |
| `boot_disk_size_gb` | `number` | `20` | Boot disk size in GiB. |
| `boot_disk_type` | `string` | `"pd-balanced"` | Boot disk type. |
| `boot_disk_kms_key_self_link` | `string` | `null` | Cloud KMS key for CMEK boot disks. Null uses Google-managed encryption (disks are always encrypted at rest). |
| `target_size` | `number` | `2` | Number of instances in the regional MIG. |
| `distribution_zones` | `list(string)` | `[]` | Zones for the regional MIG (empty lets GCP choose). |
| `autohealing_initial_delay_sec` | `number` | `300` | Seconds after boot before autohealing acts (binary download and start). |
| `wait_for_instances` | `bool` | `true` | Wait until the MIG is stable before finishing apply (also makes the inventory snapshot complete). A fleet that never becomes healthy then fails the apply instead of reporting success. |
| `proxy_ingress_cidrs` | `list(string)` | required | Client CIDRs allowed to reach the proxy ports (for a public gateway, ["0.0.0.0/0"] — set it explicitly). The passthrough NLB preserves client source IPs, so the firewall sees the client. |
| `admin_ingress_cidrs` | `list(string)` | `[]` | CIDRs allowed to reach the Edge admin API on the instances. Empty (default) keeps admin on loopback and denies the admin ports. |
| `admin_ports` | `list(number)` | `[9000, 9443]` | Edge admin listener ports covered by the admin firewall rules (admin-http 9000, admin-https 9443 per catalog). |
| `enable_iap_ssh` | `bool` | `false` | Allow SSH only from Identity-Aware Proxy TCP forwarding (35.235.240.0/20). Off by default; OS Login governs who may connect. |
| `http_port` | `number` | `80` | Public HTTP port. Passthrough NLBs do not translate ports, so Edge listens on it directly. |
| `https_port` | `number` | `443` | Public HTTPS port (TCP, and UDP for HTTP/3). Edge listens on it directly; HTTP/3 Alt-Svc advertises FERRUM_PROXY_HTTPS_PORT. |
| `enable_http_listener` | `bool` | `true` | Forwarding-rule and firewall port for TCP http_port -> Edge plaintext proxy on the same port. false sets FERRUM_PROXY_HTTP_PORT=0 (listener off); health checks then use https_port. |
| `enable_https_listener` | `bool` | `true` | Forwarding-rule and firewall port for TCP https_port -> Edge TLS proxy on the same port (TLS passthrough: certificates live in Edge). Requires `FERRUM_FRONTEND_TLS_CERT_*/KEY_*` in edge_env or edge_secrets except in dp mode. false sets FERRUM_PROXY_HTTPS_PORT=0. |
| `network_tier` | `string` | `"PREMIUM"` | PREMIUM or STANDARD network tier for the external address and forwarding rules. |
| `firewall_priority` | `number` | `900` | Priority of the allow rules; the explicit admin/SSH deny rules use firewall_priority + 100. |

| Output | Description |
|---|---|
| `load_balancer_address` | External IP of the passthrough Network Load Balancer (shared by the TCP and UDP forwarding rules). |
| `gateway_endpoints` | Render-contract gateway endpoints of the enabled listeners: list of {name, address, port, protocol}. |
| `ansible_inventory` | Group -> host list snapshot (zonal internal DNS names at apply time). |
| `instance_group_manager` | Regional MIG self link. |
| `service_account_email` | Service account attached to the fleet. |
| `secret_references` | Edge `<NAME>_GCP` -> Secret Manager reference (references, never values). |
| `labels` | Sanitized labels applied to labelable resources. |

## Usage

```hcl
module "fleet" {
  source               = "../../modules/gcp/edge-mig-fleet"
  project_id           = "shop-prod-edge"
  region               = "europe-west1"
  name_prefix          = "shop-prod"
  stack_name           = "shop"
  environment          = "prod"
  network_self_link    = module.network.network_self_link
  subnetwork_self_link = module.network.subnetwork_self_link
  proxy_ingress_cidrs  = ["0.0.0.0/0"]

  ferrum_edge_version       = var.ferrum_edge_version       # catalog/products/edge.yaml
  ferrum_edge_binary_sha256 = var.ferrum_edge_binary_sha256 # catalog/products/edge.yaml
  mode                      = "database"

  edge_secrets = {
    FERRUM_DB_URL                   = { secret = "ferrum-edge-db-url" }
    FERRUM_ADMIN_JWT_SECRET         = { secret = "ferrum-admin-jwt" }
    FERRUM_FRONTEND_TLS_CERT_SOURCE = { secret = "edge-tls-cert" }
    FERRUM_FRONTEND_TLS_KEY_SOURCE  = { secret = "edge-tls-key" }
  }
}
```

## Brownfield usage and imports

The module never modifies the VPC or subnetwork it is given. The firewall rules it adds to that VPC
target only the fleet's network tag. An existing service account keeps the permissions it already has;
the module adds the accessor role on the declared secrets. To adopt resources created by hand, use
`import` blocks; the
[blueprint README](../../../blueprints/gcp-mig-fleet/README.md#brownfield-first) has examples.

## Cost drivers

| Item | Driver |
|---|---|
| Compute | `machine_type` × `target_size` (default 2 × e2-standard-2), plus surge instances during updates |
| Boot disks | `boot_disk_type`, `boot_disk_size_gb`, one per instance |
| Forwarding rules | One, or two with HTTP/3: hourly charge plus data processed |
| External IPv4 | One static address |
| Logging | Firewall, backend service and health-check logs in Cloud Logging |
| Secret Manager | One access per secret per instance start |
