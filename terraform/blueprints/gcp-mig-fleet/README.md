# Blueprint: gcp-mig-fleet

Ferrum Edge on a regional managed instance group (MIG) behind a regional external passthrough
Network Load Balancer, which is backend-service based. It installs the official release binary
(sha256 verified) through the shared cloud-init module and can add a Cloud DNS A record.

Composition:
- [`network`](../../modules/gcp/network/README.md) (brownfield first; creates a VPC, subnetwork and Cloud NAT only when missing)
- [`edge-mig-fleet`](../../modules/gcp/edge-mig-fleet/README.md) (service account, secret IAM, instance template, MIG, load balancer, firewall)
- [`dns`](../../modules/gcp/dns/README.md) (optional)
- [`common/edge-cloud-init`](../../modules/common/edge-cloud-init/README.md)

Status: **experimental**. Validated with `tofu validate`, mocked `tofu test`
(`tests/terraform/gcp/run.sh`), checkov and trivy. No real-project run is recorded (ADR-0009).
Nothing in this repository has been applied to Google Cloud.

## How Bastion uses it (render contract section 5)

The rendered layout, common variables and outputs are the same as in
[`aws-vm-fleet`](../aws-vm-fleet/README.md):
- `gateway_endpoints`: HTTP and HTTPS over TCP, plus `http3` over UDP when enabled. All share one
  external IP.
- `database_url_secret_ref`: the `FERRUM_DB_URL_GCP` reference, or null.
- `ansible_inventory`

The CLI reads only `gateway_endpoints`; the other two are for you.

It needs OpenTofu or Terraform >= 1.11. Credentials come from Application Default Credentials on the
runner (`gcloud auth application-default login`, or a CI workload identity). Bastion never stores
them.

Labels are sanitized to GCP rules: lowercase `[a-z0-9_-]`, at most 63 characters, keys start with
a letter. `managed-by`, `bastion-stack`, `bastion-environment` and (with `target_name`) `bastion-target` are always added and cannot be
overridden. Only the instance template and its disks, the external address and the forwarding rules
take labels. Find the rest (network, Cloud NAT, health checks, MIG, backend services, firewall rules,
service account) by the name prefix `<name_prefix>-`. `name_prefix` is limited to 24 characters,
because the service account ID
`<prefix>-edge` must fit in 30.

## Operator permissions

What the identity that runs OpenTofu or Terraform needs, besides access to the state backend
([`terraform/README.md`](../../README.md#state-backend-permissions)). "Manage" means create, read,
change, tag and delete. The list follows from the resources and data sources of this blueprint and
the calls of the Google provider. It has not been tried with a restricted identity on a real project
(ADR-0009).

| Scope | Role or permission | When |
|---|---|---|
| `project_id` | `roles/compute.instanceAdmin.v1`: instance template and MIG | always |
| `project_id` | `roles/compute.loadBalancerAdmin`: address, forwarding rules, backend services, health checks | always |
| `project_id` | `roles/compute.securityAdmin`: firewall rules | always |
| `project_id` | `roles/compute.networkAdmin`: VPC, subnetwork, router and Cloud NAT. It contains the permissions of `loadBalancerAdmin` used here. | `existing_network_self_link` or `existing_subnetwork_self_link` is null, or `create_cloud_nat = true` |
| The account in `existing_service_account_email` | `roles/iam.serviceAccountUser`: attach it to the instances | it is set (recommended) |
| `project_id` | `roles/iam.serviceAccountCreator`, `roles/iam.serviceAccountDeleter` and `roles/iam.serviceAccountUser` | `existing_service_account_email` is null |
| Each secret in `edge_secrets` | A custom role with `secretmanager.secrets.getIamPolicy` and `secretmanager.secrets.setIamPolicy`: grant the fleet read access | `edge_secrets` is not empty |
| The managed zone, in `dns_project_id` | `roles/dns.admin` | `dns_managed_zone` is set |

- Prefer a service account made beforehand. An account that does not exist yet cannot carry a grant,
  so `roles/iam.serviceAccountUser` would have to cover every account of the project.
- The run itself reads no secret value; only the fleet's service account does.
  `roles/secretmanager.admin` would work in place of the custom role, but it can read the values.

## Brownfield first

| You already have | Pass | The blueprint then |
|---|---|---|
| VPC and subnetwork | `existing_network_self_link`, `existing_subnetwork_self_link` | Creates no network resource by default; `create_cloud_nat = true` adds a router and Cloud NAT for that subnetwork. The subnetwork needs egress (Cloud NAT) for the binary download; Private Google Access is enough for Secret Manager. |
| A VPC only | `existing_network_self_link` | Adds a subnetwork (Private Google Access, flow logs) and Cloud NAT for it |
| A service account | `existing_service_account_email` | Uses it; secret IAM is still per declared secret, and the permissions it already has stay in force. The Compute Engine (`-compute@developer.gserviceaccount.com`) and App Engine (`@appspot.gserviceaccount.com`) default service accounts are refused: they may hold the project Editor role |
| Secrets in another project | `edge_secrets = { X = { secret = "...", project = "..." } }` | Binds the accessor role in that project, on that secret only |
| A Cloud DNS zone | `dns_managed_zone`, `dns_record_name` (`dns_project_id`), `dns_record_replaces_existing = true` | Manages one A record set, replacing one of that name (see below) |
| Nothing | (defaults) | Creates a custom-mode VPC, a /24 subnetwork and Cloud NAT |

The VPC and the subnetwork must be in `project_id`, because the firewall rules are created there. A
Shared VPC of another project is not supported.

The DNS record is authoritative. The zone is only referenced, but the A record set named
`dns_record_name` is managed as a whole by `google_dns_record_set`: Bastion does not check the
zone first, an A record set of that name that already exists (another service's, or one created
by hand) is replaced on apply, and destroy deletes the record set. So `dns_managed_zone` is
refused unless `dns_record_replaces_existing = true` says the name is free or this stack may
take it over. When the name serves something else, leave `dns_managed_zone` unset and point a
record at the `gateway_endpoints` address yourself. (Route 53 and Azure DNS records of the AWS
and Azure blueprints fail on an existing record instead.)

Adopt instead of reference:

```hcl
import {
  to = module.network.google_compute_network.this[0]
  id = "projects/shop-prod-edge/global/networks/shop-prod-vpc"
}
import {
  to = module.fleet.google_compute_address.edge
  id = "projects/shop-prod-edge/regions/europe-west1/addresses/shop-prod-edge"
}
```

The names must be the generated ones (`<name_prefix>-vpc`, `<name_prefix>-edge`), or the plan replaces
the resources. Reference a VPC with another name through `existing_network_self_link`.

## Secrets and identity

Edge resolves `<NAME>_GCP = projects/<p>/secrets/<s>/versions/<v>` natively (upstream
`FEATURES.md`). It uses Application Default Credentials, which on Compute Engine come from the
attached service account through the metadata server (`src/secrets/gcp.rs`). The published
binaries include this backend.

The fleet gets a dedicated service account. `roles/secretmanager.secretAccessor` is granted on
each declared secret resource, never project-wide. The env file holds only the references, so
secret values never pass through Terraform. Database mode needs `FERRUM_DB_URL` and
`FERRUM_ADMIN_JWT_SECRET`; dp mode needs `FERRUM_ADMIN_JWT_SECRET`,
`FERRUM_CP_DP_GRPC_JWT_SECRET` and `edge_env.FERRUM_DP_CP_GRPC_URLS`. The plan fails when these
are missing. Give a dp fleet an admin JWT secret of its own, never the control plane's: no client
administers the fleet through a data plane.

## Network exposure and health

- Instances have no external IPs: the template has no `access_config`. Shielded VM is on, IP
  forwarding is off. Metadata enables OS Login, blocks project-wide SSH keys and disables the
  serial port.
- Only enabled listeners (`enable_http_listener`, `enable_https_listener`, both default `true`)
  get a forwarding-rule port, a firewall port and a `gateway_endpoints` entry; a disabled one gets
  port `0`. `enable_https_listener` needs frontend TLS settings (`FERRUM_FRONTEND_TLS_CERT_*` and
  `FERRUM_FRONTEND_TLS_KEY_*` in `edge_env` or `edge_secrets`; not checked in dp mode), because
  Edge binds the HTTPS port only with a certificate and key (upstream
  `docs/configuration.md:12-13`). Without them the plan fails; set `enable_https_listener = false`
  for an HTTP-only fleet.
- Firewall rules target the fleet network tag `<name_prefix>-edge` (rather than
  `target_service_accounts`, so reusing a shared `service_account_email` does not widen ingress
  or apply the admin/SSH deny rule to unrelated VMs):
  - proxy TCP on the enabled listener ports from `proxy_ingress_cidrs` (required);
  - UDP 443 only with `enable_http3`;
  - Google health-check ranges to the health-checked port only (`http_port`, or `https_port`
    when `enable_http_listener = false`);
  - admin ports from `admin_ingress_cidrs`, and SSH from IAP (35.235.240.0/20) only with
    `enable_iap_ssh`.
  An explicit deny for admin ports and SSH (priority 1000) overrides brownfield rules such as
  `default-allow-internal` (65534). Because any principal with `compute.instances.setTags` in the
  project can attach `<name_prefix>-edge` to another VM, restrict `compute.instances.setTags` to
  trusted automation and use a dedicated fleet service account when isolating workloads.
- Edge listens on 80/443 directly. The passthrough load balancer does not translate ports, and
  HTTP/3 `Alt-Svc` advertises `FERRUM_PROXY_HTTPS_PORT`. A sysctl lowers
  `ip_unprivileged_port_start` to 80 host-wide.
- The admin API stays on loopback unless `admin_ingress_cidrs` is set. The behaviour is the same
  as in the Azure blueprint (`FERRUM_ADMIN_ALLOWED_CIDRS` keeps `127.0.0.1/32`; prefixes shorter
  than `/8` IPv4 or `/32` IPv6, including `/0`, are rejected).
- **Health-check trade-off.** The load balancer and autohealing checks are TCP connects to
  `http_port` (`https_port` when `enable_http_listener = false`). GCP cannot reach the loopback-only admin `/health`, so readiness (503 while
  draining or DP-stale) is not visible to it. A process that accepts connections but is not
  ready keeps receiving traffic. The opt-in alternative is to expose admin to the health-check
  ranges with HTTP checks on `/health`. That is not wired in this blueprint; see
  `docs/providers/gcp.md`.

## Updates

Changing the version, settings or secrets creates a new instance template
(`create_before_destroy`). The MIG replaces instances proactively: surge equal to the zone count,
zero unavailable. With `wait_for_instances` (default), the apply fails if the new fleet never
becomes `STABLE`.

Do not update this fleet to a version with a database migration, such as from Edge 1.4.0 or older to 1.5.0 or later in
`database` or `cp` mode: the first new instance migrates the database, and no instance of the old version can start on
it any more, so applying the old version again is no way back. Create a second fleet with its own database instead
([upgrade guide](../../../docs/guides/upgrading.md#before-you-start), "Fleets that a blueprint installs").

## Database TLS

A Cloud SQL private-IP URL has an IP host, so `verify-full` cannot match the certificate.
`database_tls_mode = "require"` is the default. For `verify-ca`, pass
`database_ca_cert_pem = <gcp-cloudsql-postgres output server_ca_cert_pem>`. The blueprint writes
it to `/etc/ferrum/db-ca.pem` and sets `FERRUM_DB_TLS_CA_CERT_PATH` (upstream
`docs/configuration.md:373`). That CA then becomes Edge's only trust anchor for the database.
**Unverified at runtime:** `verify-ca` against a Cloud SQL per-instance CA.

## Ansible

`ansible_inventory` lists zonal internal DNS names (`<instance>.<zone>.c.<project>.internal`)
from apply time. Reach them through IAP: set `enable_iap_ssh = true`, use OS Login, and use
`gcloud compute ssh --tunnel-through-iap` as the SSH proxy. The list is a snapshot. Autohealing
and updates replace instances.

## Protocol limitations

- The regional passthrough load balancer forwards TCP and UDP unchanged. Client IPs are
  preserved, Edge terminates TLS, and HTTP/1.1, HTTP/2, gRPC and WebSocket all pass through.
- HTTP/3 uses a second forwarding rule (UDP 443) and a UDP backend service on the same IP, with
  `CLIENT_IP` affinity. QUIC connection migration to a new client IP can reach another instance.
- The load balancer is regional. Google's global external Application and proxy load balancers
  terminate the client connection and do not pass QUIC through to backends. Using one gives up
  HTTP/3 and TLS termination at Edge.
- `user-data` is limited to 256 KiB. Keep large file-mode resource documents out of cloud-init.

## Inputs and outputs

| Name | Type | Default | Description |
|---|---|---|---|
| `stack_name` | `string` | required | Bastion stack name (metadata.name), a DNS label. |
| `environment` | `string` | required | Bastion environment name, a DNS label. |
| `target_name` | `string` | `null` | Bastion target name as a label (lowercase letters, digits, `-`), tagged `bastion-target` with the other ownership tags. Bastion always sets it; destroy requires it. |
| `region` | `string` | required | GCP region, for example europe-west1. |
| `labels` | `map(string)` | `{}` | Labels (sanitized to GCP rules); managed-by, bastion-stack and bastion-environment are always added. |
| `ferrum_edge_image` | `string` | `""` | Digest-pinned image reference. Accepted for the common interface; this VM blueprint installs the release binary instead. |
| `ferrum_edge_version` | `string` | required | Ferrum Edge release version, for example 1.0.1. |
| `ferrum_edge_binary_sha256` | `map(string)` | required | Release binary sha256 per architecture (x86_64, aarch64) from the lockfile. |
| `enable_http3` | `bool` | `false` | Open UDP on the HTTPS port end to end (UDP forwarding rule on the same IP, firewall, FERRUM_ENABLE_HTTP3). Needs enable_https_listener and frontend TLS. |
| `project_id` | `string` | required | Project for every resource. |
| `name_prefix` | `string` | `null` | Resource name prefix, 1-24 characters starting with a letter (null = <stack_name>-<environment>, truncated). |
| `existing_network_self_link` | `string` | `null` | Existing VPC (null creates one). |
| `existing_subnetwork_self_link` | `string` | `null` | Existing subnetwork in region (null creates one). |
| `subnet_cidr` | `string` | `"10.70.0.0/24"` | Range of a created subnetwork. |
| `create_cloud_nat` | `bool` | `null` | Cloud NAT for egress (null = only with a created subnetwork). |
| `ferrum_edge_binary_url_base` | `string` | `null` | Release asset base URL (null = GitHub release); point at a mirror for air-gapped installs. |
| `mode` | `string` | `"file"` | Edge mode: file, database or dp. |
| `namespace` | `string` | `"ferrum"` | Edge FERRUM_NAMESPACE. |
| `resources_yaml` | `string` | `""` | File-mode resources document (customer content, never credentials). |
| `edge_env` | `map(string)` | `{}` | Additional non-secret FERRUM_* settings. |
| `edge_secrets` | `map(...)` | `{}` | Edge base variable -> {secret, project (default project_id), version (default latest)} in Secret Manager. |
| `database_tls_mode` | `string` | `"require"` | FERRUM_DB_TLS_MODE in database mode (require, or verify-ca with database_ca_cert_pem). |
| `database_ca_cert_pem` | `string` | `null` | Cloud SQL server CA (gcp-cloudsql-postgres output server_ca_cert_pem) for verify-ca. |
| `existing_service_account_email` | `string` | `null` | Existing service account for the fleet (null creates a dedicated one). Default Compute Engine/App Engine service accounts are refused. |
| `machine_type` | `string` | `"e2-standard-2"` | Machine type. |
| `source_image` | `string` | see variables.tf | Boot image with cloud-init (Ubuntu 24.04 LTS by default). |
| `boot_disk_kms_key_self_link` | `string` | `null` | Cloud KMS key for CMEK boot disks (null = Google-managed). |
| `target_size` | `number` | `2` | Number of instances. |
| `distribution_zones` | `list(string)` | `[]` | Zones for the regional MIG (empty lets GCP choose). |
| `wait_for_instances` | `bool` | `true` | Wait for a stable MIG before apply finishes. |
| `proxy_ingress_cidrs` | `list(string)` | required | Client CIDRs allowed to the proxy ports (required; no implicit 0.0.0.0/0). |
| `admin_ingress_cidrs` | `list(string)` | `[]` | CIDRs allowed to the Edge admin API (empty = admin on loopback, ports denied). |
| `enable_iap_ssh` | `bool` | `false` | Allow SSH from IAP TCP forwarding only. |
| `http_port` | `number` | `80` | Public HTTP port (Edge listens on it directly; passthrough NLB). |
| `https_port` | `number` | `443` | Public HTTPS (and HTTP/3) port (Edge listens on it directly). |
| `enable_http_listener` | `bool` | `true` | Forwarding-rule and firewall port for TCP http_port -> Edge on the same port. false sets FERRUM_PROXY_HTTP_PORT=0; health checks then use https_port. |
| `enable_https_listener` | `bool` | `true` | Forwarding-rule and firewall port for TCP https_port -> Edge on the same port, TLS passthrough (needs frontend TLS settings in edge_env/edge_secrets except in dp mode). false sets FERRUM_PROXY_HTTPS_PORT=0. |
| `dns_managed_zone` | `string` | `null` | Existing Cloud DNS managed zone name for an A record (null = no record). |
| `dns_project_id` | `string` | `null` | Project of the managed zone (null = project_id). |
| `dns_record_name` | `string` | `null` | Fully qualified record name with trailing dot. |
| `dns_record_replaces_existing` | `bool` | `false` | Required true with dns_managed_zone: acknowledges that an existing A record set named dns_record_name in the zone is replaced on apply and deleted on destroy (google_dns_record_set is authoritative; Bastion does not check the zone first). |

| Output | Description |
|---|---|
| `gateway_endpoints` | List of {name, address, port, protocol} for the passthrough Network Load Balancer. |
| `database_url_secret_ref` | Secret Manager reference of FERRUM_DB_URL used by the fleet (null outside database mode). A reference, never the value. |
| `ansible_inventory` | Group -> host list (zonal internal DNS names at apply time). |
| `dns_fqdn` | FQDN of the optional DNS record. |
| `service_account_email` | Fleet service account. |
| `network_created` | Which network resources this blueprint created. |
| `labels` | Labels before GCP sanitization (labels plus ownership labels). |

## Example

`terraform.tfvars.example` is a brownfield, database-mode example with HTTP/3 on (frontend TLS
from Secret Manager). The equivalent stack-file fragment (Bastion sets the common variables, HTTP/3
included, and `mode` from `products.edge.mode`, here `database`):

```yaml
infrastructure:
  provider: gcp
  blueprint: gcp-mig-fleet
  ownership: managed
  variables:
    project_id: shop-prod-edge
    existing_network_self_link: projects/shop-prod-edge/global/networks/shop
    existing_subnetwork_self_link: projects/shop-prod-edge/regions/europe-west1/subnetworks/edge
    proxy_ingress_cidrs: [0.0.0.0/0]
    edge_secrets:
      FERRUM_DB_URL: { secret: ferrum-edge-db-url }
      FERRUM_ADMIN_JWT_SECRET: { secret: ferrum-admin-jwt }
      FERRUM_FRONTEND_TLS_CERT_SOURCE: { secret: edge-tls-cert }
      FERRUM_FRONTEND_TLS_KEY_SOURCE: { secret: edge-tls-key }
```

The two TLS secrets are for the HTTPS listener, which is on by default, and for HTTP/3. HTTP/3 also
needs `products.edge.http3: true` and `products.edge.frontendTls` in the stack file (BST-3013). For an
HTTP-only fleet, leave `products.edge.http3` off, set `enable_https_listener: false` and leave the TLS
secrets out.

## Cost drivers

| Item | Default | Driver |
|---|---|---|
| Compute | 2 × e2-standard-2, 20 GB pd-balanced | `machine_type`, `target_size`; surge instances during updates |
| Forwarding rules | 1 (2 with HTTP/3) | Hourly per rule plus data processed |
| External IP | 1 static | Billed while reserved |
| Cloud NAT | created subnetwork only; an existing one with `create_cloud_nat = true` | Per VM-hour plus per-GB processing |
| Logging | on | Firewall logs (all metadata), backend logs at sample rate 1.0, health-check logs, VPC flow logs (0.5): Cloud Logging ingestion can dominate at high traffic |
| Secret Manager | per access | One access per secret per instance start |
| Cloud DNS | optional | Zone and queries |
