# Google Cloud

Ferrum Bastion deploys Ferrum Edge on Google Cloud with provider-native tools. There is no
cross-cloud abstraction. Existing VPCs, subnetworks, service accounts, secrets, Cloud DNS zones
and Private Service Access ranges are referenced first, and only what is missing is created.

Every GCP artifact is **experimental** (ADR-0009). The Terraform modules pass `tofu validate`,
mocked `tofu test`, checkov and trivy (`tests/terraform/gcp/run.sh`). Nothing has been applied
to a real project.

## Deployment paths

| Path | What | Status |
|---|---|---|
| [`gcp-mig-fleet`](../../terraform/blueprints/gcp-mig-fleet/README.md) | Edge release binary on a regional MIG behind a regional external passthrough Network Load Balancer | experimental; static tests |
| [`gcp-cloudsql-postgres`](../../terraform/blueprints/gcp-cloudsql-postgres/README.md) | Private-IP Cloud SQL for PostgreSQL for database mode | experimental; static tests |
| [`cloud-native/gcp`](../../cloud-native/gcp/README.md) | gcloud walkthrough (dry run by default): one VM, firewall, service account, same cloud-init | experimental; dry run only |
| GKE | The vendored upstream chart `kubernetes/helm/vendor/ferrum-gateway-v1.7.0` (generic Helm path) | not exercised on GKE |

Both blueprints need OpenTofu or Terraform 1.11 or later. `ferrum-bastion doctor` checks only the
catalog minimum (`tofu` 1.8, `terraform` 1.6).

## Protocol limits: why a passthrough Network Load Balancer

- Edge terminates TLS and serves HTTP/1.1, HTTP/2, gRPC, WebSocket, raw streams and HTTP/3. The
  regional external passthrough NLB (backend-service based) forwards TCP and UDP unchanged and
  preserves client IPs. HTTP/3 uses a second forwarding rule (UDP) on the **same** address and a
  UDP backend service with `CLIENT_IP` affinity.
- Google's global external Application Load Balancer and proxy Network Load Balancers terminate
  the client connection. They can speak HTTP/3 to clients themselves, but Edge then never sees
  QUIC or the client's TLS. Do not use them in front of Edge when those matter.
- **HTTP/3 needs the public port to equal Edge's port.** Edge advertises
  `Alt-Svc: h3=":<FERRUM_PROXY_HTTPS_PORT>"` (upstream `docs/http3.md:46`). The passthrough NLB
  does not translate ports, so Edge listens on 80/443 itself. A sysctl lowers
  `ip_unprivileged_port_start` for the unprivileged `ferrum` user.

## Health-check trade-off

The load balancer and MIG autohealing checks are **TCP connects to the proxy HTTP port**. Edge's
readiness endpoint (`/health`) is on the admin listener, which stays on loopback by default.
Readiness semantics are therefore invisible to GCP: `/health` returns 503 while starting,
draining or DP-stale. A process that accepts TCP but is not ready keeps receiving traffic until
it stops accepting. The rolling update still waits for `STABLE`, and the 110 s connection
draining matches Edge's drain budget.

The opt-in alternative is not wired in the blueprint. It would set `admin_ingress_cidrs` to the
Google health-check ranges (35.191.0.0/16, 130.211.0.0/22, 209.85.152.0/22, 209.85.204.0/22) and
use HTTP checks on `/health` on port 9000. That exposes the admin listener to those ranges, so
admin TLS and authentication must be in place first. It is not the default.

## Secrets: `_GCP` works natively

Edge resolves `<NAME>_GCP = projects/<p>/secrets/<s>/versions/<v>` (upstream `FEATURES.md`)
with Application Default Credentials (`src/secrets/gcp.rs`). The published binaries include the
backend.
- **Compute Engine (MIG blueprint, gcloud VM).** ADC comes from the attached service account
  through the metadata server. The fleet's dedicated service account gets
  `roles/secretmanager.secretAccessor` on each declared secret, never project-wide. Only
  references are written to the host. `existing_service_account_email` refuses the Compute Engine
  and App Engine default service accounts, which may hold the project Editor role.
- **GKE.** Workload Identity Federation for GKE serves ADC to pods, so `_GCP` works without
  keys. Grant the accessor role on each secret to the Kubernetes service account's principal, or
  to a Google service account that the KSA impersonates (chart:
  `serviceAccount.annotations: { iam.gke.io/gcp-service-account: <gsa-email> }`). The chart
  rejects resolver suffixes on the variables it manages (admin JWT, database URL, CP/DP JWT; see
  the `env` comment in values.yaml). Supply those through `existingSecret` / `secretFileMounts`
  from a Kubernetes Secret, for example synced by External Secrets Operator. Other settings can
  use `_GCP` in `env`.
- Passwords Bastion creates (the Cloud SQL Edge user) are **write-only** (`password_wo`,
  `secret_data_wo`). They never enter Terraform state or plans.

## Managed instance group (gcp-mig-fleet)

- Instances have no external IPs and run Shielded VM. OS Login is on, project-wide SSH keys are
  blocked and the serial port is off. Egress uses Cloud NAT, and Secret Manager is reached
  through Private Google Access.
- `enable_http_listener` and `enable_https_listener` (both default `true`) choose the proxy
  listeners. Only enabled ones get a forwarding-rule port, a firewall port and a
  `gateway_endpoints` entry; a disabled one gets port `0`. The HTTPS listener needs frontend TLS
  settings (`FERRUM_FRONTEND_TLS_CERT_*`/`KEY_*` in `edge_env` or `edge_secrets`; not checked in
  dp mode), and `enable_http3` needs the HTTPS listener.
- Firewall rules target the fleet **network tag** `<name_prefix>-edge` (rather than
  `target_service_accounts`, so reusing a shared `service_account_email` does not affect unrelated
  VMs):
  - the enabled proxy ports from `proxy_ingress_cidrs` (required), and UDP only with `enable_http3`;
  - the health-check ranges to the health-checked port only (HTTP, or HTTPS when HTTP is off);
  - admin ports from explicit CIDRs (prefixes shorter than `/8` IPv4 or `/32` IPv6, including
    `/0`, rejected), and SSH only from IAP when enabled;
  - an explicit deny of admin ports and SSH (priority 1000), which beats `default-allow-*` rules.
  Because any principal with `compute.instances.setTags` in the project can add `<name_prefix>-edge`
  to another VM and bring it into these rules, restrict `compute.instances.setTags` (or isolate
  projects/VPC firewall policies) accordingly.
- Updates create a new instance template, and the MIG replaces instances proactively (surge
  equal to the zone count, zero unavailable).
- The optional Cloud DNS record (`terraform/modules/gcp/dns`, in an **existing** managed zone) is
  a `google_dns_record_set`, which is authoritative for its name and type: an A record set named
  `dns_record_name` that already exists is replaced on apply, and destroy deletes it. Bastion does
  not check the zone first, so the blueprint refuses `dns_managed_zone` without
  `dns_record_replaces_existing = true`. Bastion never creates or modifies the zone itself.

## Cloud SQL (gcp-cloudsql-postgres)

- Private IP through Private Service Access, no public IP, `ENCRYPTED_ONLY` TLS (client
  certificates are opt-in). Deletion protection is on in both the provider and the API, with
  backups and point-in-time recovery.
- Connection, checkpoint, lock and temp-file logging are on. Statement text is never logged,
  because Edge stores gateway configuration that can carry credentials.
- The Edge user is built-in, since Edge has no IAM database authentication. It is created
  through the API (a `cloudsqlsuperuser` member, needed for migrations). The `FERRUM_DB_URL`
  secret is written in the same apply, without the password entering state. A second secret,
  `<database_url_secret_id>-password`, holds the password alone, for later applies.
- The URL host is the private IP, so Edge uses `require`, or `verify-ca` with the server CA
  output.

## GKE

Use the vendored upstream chart through Bastion's generic Helm path. GCP-specific values:

```yaml
service:
  type: LoadBalancer
  httpsPort: 443
  annotations:
    # Backend-service-based external passthrough NLB (the same load balancer type as the MIG
    # blueprint):
    cloud.google.com/l4-rbs: "enabled"
    # Internal passthrough NLB instead:
    # networking.gke.io/load-balancer-type: "Internal"
ports:
  proxyHttps: 443            # must equal service.httpsPort for HTTP/3 Alt-Svc
podSecurityContext:          # merged with the chart's hardened defaults
  sysctls:
    - name: net.ipv4.ip_unprivileged_port_start
      value: "443"
serviceAccount:
  annotations:
    iam.gke.io/gcp-service-account: edge@shop-prod-edge.iam.gserviceaccount.com
tls:
  frontend:                  # in mode file or database, no HTTPS or UDP port without it
    enabled: true
    secretName: ferrum-edge-frontend-tls   # your kubernetes.io/tls Secret
env:
  FERRUM_ENABLE_HTTP3: "true"
```

In `ferrum-stack.yaml`, the target fields `kubernetes.serviceType` and `kubernetes.serviceAnnotations`
set `service.type` and `service.annotations`.

- **Mixed TCP/UDP on one Service.** With HTTP/3, the chart publishes TCP and UDP on the HTTPS
  port of one `LoadBalancer` Service. GKE support for mixed-protocol LoadBalancer Services
  depends on the GKE version and load balancer type. Check the current GKE documentation;
  **unverified here.** The fallback is two Services (TCP and UDP) sharing a reserved static IP,
  added outside the chart.
- **Client IPs.** The chart does not expose `externalTrafficPolicy`. Set `Local` with a patch to
  keep client source IPs.
- **Health checks.** The same trade-off as above: GKE checks the node/pod path, not Edge's
  `/health` readiness, unless the admin port is exposed.

## Cost drivers

See each blueprint README. In short:
- MIG: compute, forwarding rules (two with HTTP/3), the static IP, and Cloud NAT.
- Logging: firewall logs, backend logs and flow logs can dominate at high traffic.
- Cloud SQL: tier, `REGIONAL` (roughly ×2), storage, backups and PITR logs.

## What is unverified

Nothing below has run against a real project:
- Regional TCP health checks driving MIG autohealing and the NLB, and the passthrough VIP
  handling on Ubuntu images: the guest environment adds the forwarding-rule IP route.
- Ubuntu cloud-init merging the two `cloud-config` parts with the declared `merge_type`.
- `verify-ca` against a Cloud SQL per-instance server CA.
- Secret Manager access through ADC at boot, including IAM propagation delay. Edge fails closed,
  and the unit restarts it.
- `deploy.sh --execute` (only the dry run has been reviewed).
- GKE: the annotations above, mixed-protocol Services, and Workload Identity with `_GCP` in the
  chart.
