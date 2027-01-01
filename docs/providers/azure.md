# Microsoft Azure

Ferrum Bastion deploys Ferrum Edge on Azure with provider-native tools. There is no
cross-cloud abstraction. Existing VNets, subnets, resource groups, Key Vaults, DNS zones and
databases are referenced first, and only what is missing is created.

Every Azure artifact is **experimental** (ADR-0009). The Terraform modules pass `tofu validate`,
mocked `tofu test`, checkov and trivy (`tests/terraform/azure/run.sh`). Nothing has been applied
to a real subscription. The Bicep template has not been compiled.

## Deployment paths

| Path | What | Status |
|---|---|---|
| [`azure-vmss-fleet`](../../terraform/blueprints/azure-vmss-fleet/README.md) | Edge release binary on a VM Scale Set behind a Standard Load Balancer | experimental; static tests |
| [`azure-postgres-flexible`](../../terraform/blueprints/azure-postgres-flexible/README.md) | Private PostgreSQL Flexible Server for database mode | experimental; static tests |
| [`cloud-native/azure`](../../cloud-native/azure/README.md) | Bicep: one VM, NSG, managed identity, the same cloud-init | experimental; **Bicep not compiled** |
| AKS | The vendored upstream chart `kubernetes/helm/vendor/ferrum-gateway-v1.7.0` (generic Helm path) | not exercised on AKS |

Both blueprints need OpenTofu or Terraform 1.11 or later. `ferrum-bastion doctor` checks only the
catalog minimum (`tofu` 1.8, `terraform` 1.6).

## Protocol limits: why a Standard Load Balancer with passthrough

- Edge terminates TLS and speaks HTTP/1.1, HTTP/2, gRPC, WebSocket, raw TCP/UDP streams and
  HTTP/3. Only a layer-4 balancer carries all of them unchanged. The Azure Standard Load
  Balancer does, including TCP and UDP rules on the same frontend IP and port.
- **Application Gateway and Front Door have no UDP/QUIC path to backends.** They are layer-7
  proxies: they terminate the client connection and re-originate HTTP. Edge would lose HTTP/3,
  client TLS (mTLS, SNI routing) and raw streams. Use them only in front of an Edge that does not
  need those.
- **HTTP/3 needs the public port to equal Edge's port.** Edge advertises
  `Alt-Svc: h3=":<FERRUM_PROXY_HTTPS_PORT>"` (upstream `docs/http3.md:46`). A balancer that maps
  443 to 8443 makes clients try QUIC on 8443, unless Edge 1.4.0 or later is told the public port with
  `FERRUM_HTTP3_ADVERTISED_PORT`, which Bastion does not set. The VMSS blueprint and the Bicep VM therefore run
  Edge on 80/443 directly. A sysctl (`net.ipv4.ip_unprivileged_port_start`) lets the unprivileged
  `ferrum` user bind them. Load balancer rules use `frontend_port == backend_port` with floating
  IP off.
- Load balancer health probes are TCP. Edge's readiness endpoint (`/health` on the admin
  listener) stays on loopback; on VMSS it is probed in-guest by the Application Health extension.

## Secrets: `_AZURE` and identities

Edge (read at v1.0.1 and v1.4.0) resolves `<NAME>_AZURE = https://<vault>/secrets/<name>[/<version>]`
(`docs/configuration.md:29`) only with **client-secret credentials**: `AZURE_TENANT_ID`,
`AZURE_CLIENT_ID`, `AZURE_CLIENT_SECRET` (upstream `src/secrets/azure.rs`). Managed identity and
AKS workload identity are **not** supported by `_AZURE`. Bastion does not put long-lived client
secrets on hosts, so:

- **VMs (VMSS blueprint, Bicep).** A user-assigned managed identity gets
  "Key Vault Secrets User" on each declared secret (on the whole vault with the blueprint's
  `key_vault_access_scope = "vault"`). `ferrum-edge-azure-secrets.service` (Python
  standard library, runs before Edge) reads them through IMDS into `/run/ferrum-secrets` (tmpfs,
  0440 root:ferrum). Edge reads `<NAME>_FILE`, which every `FERRUM_*` setting accepts (upstream
  `FEATURES.md`, Secrets Management). It also fails closed: a missing secret stops Edge from
  starting.
- **AKS.** Use the Secrets Store CSI Driver with the Azure Key Vault provider (authenticated
  with workload identity), or External Secrets Operator. Either one syncs into Kubernetes Secrets
  that the chart consumes:
  - `existingSecret` / `valueFrom` for the admin JWT, database URL and CP/DP JWT;
  - `secretFileMounts`, which sets `<NAME>_FILE`.
  The chart rejects resolver suffixes for the variables it manages (values.yaml, `env` comment).
- Key Vaults must use the **RBAC** permission model. The blueprint checks this, because role
  assignments do nothing on an access-policy vault.
- Database passwords that Bastion creates are **write-only**: ephemeral `random_password` with
  `administrator_password_wo` / `value_wo`. They never enter Terraform state or plans.

## VM Scale Set (azure-vmss-fleet)

- Instances have no public IPs. Egress goes through a NAT gateway (created subnet) or the
  customer's egress, and outbound SNAT on the load balancer is off.
- `enable_http_listener` and `enable_https_listener` (both default `true`) choose the proxy
  listeners. Only enabled ones get a load balancer rule, an NSG port and a `gateway_endpoints`
  entry; a disabled one gets port `0`. The HTTPS listener needs frontend TLS settings
  (`FERRUM_FRONTEND_TLS_CERT_*`/`KEY_*` in `edge_env` or `edge_secrets`; not checked in dp mode),
  and `enable_http3` needs the HTTPS listener.
- The NSG on the NICs:
  - allows the enabled proxy ports from `proxy_ingress_cidrs`, and UDP only with `enable_http3`;
  - allows admin and SSH only from explicit CIDRs (prefixes shorter than `/8` IPv4 or `/32` IPv6,
    including `/0`, are rejected: a guard against accidental exposure, not a security boundary);
  - explicitly denies admin (9000/9443) and SSH below the allows, overriding `AllowVnetInBound`.
- The admin API stays on loopback unless `admin_ingress_cidrs` is set. Then
  `FERRUM_ADMIN_ALLOWED_CIDRS` (`docs/configuration.md:179`) keeps `127.0.0.1/32` for the local
  health probe.
- Trusted Launch (secure boot, vTPM), SSH key only, boot diagnostics. Rolling upgrades and
  automatic instance repair are driven by the in-guest `/health` probe.
- Encryption at host is opt-in (`encryption_at_host_enabled`), because it needs a subscription
  feature registration. Managed disks are always encrypted at rest; CMK is available through
  `disk_encryption_set_id`.

## PostgreSQL Flexible Server (azure-postgres-flexible)

- VNet integration (a delegated subnet) with public access disabled. A private DNS zone is
  created and linked, or an existing one is used.
- `require_secure_transport = on`, TLS 1.2 minimum, a `CanNotDelete` lock, and 14-day
  point-in-time restore. The lock has `prevent_destroy`, so a destroy fails until the lock is
  removed in a separate step (blueprint README, "Removing deletion protection").
- Entra authentication is on for people. Password authentication must stay on for Edge, which
  has no Entra token support upstream.
- Edge should use its own role. The blueprint outputs the Key Vault reference for
  `FERRUM_DB_URL`, and the README shows the one-time role bootstrap.

## AKS

Use the vendored upstream chart (`kubernetes/helm/vendor/ferrum-gateway-v1.7.0`, unmodified, ADR-0007)
through Bastion's generic Helm path. Azure-specific values:

```yaml
service:
  type: LoadBalancer
  httpsPort: 443
  annotations:
    # Internal Standard Load Balancer (omit for a public one):
    service.beta.kubernetes.io/azure-load-balancer-internal: "true"
    # Brownfield static public IP created outside the cluster:
    # service.beta.kubernetes.io/azure-pip-name: pip-shop-edge
    # service.beta.kubernetes.io/azure-load-balancer-resource-group: rg-shop-network
ports:
  proxyHttps: 443            # must equal service.httpsPort for HTTP/3 Alt-Svc
podSecurityContext:          # merged with the chart's hardened defaults
  sysctls:
    - name: net.ipv4.ip_unprivileged_port_start   # a namespaced "safe" sysctl
      value: "443"
tls:
  frontend:                  # in mode file or database, no HTTPS or UDP port without it
    enabled: true
    secretName: ferrum-edge-frontend-tls   # your kubernetes.io/tls Secret
env:
  FERRUM_ENABLE_HTTP3: "true"  # the chart then also publishes UDP on the HTTPS port
```

In `ferrum-stack.yaml`, the target fields `kubernetes.serviceType` and `kubernetes.serviceAnnotations`
set `service.type` and `service.annotations`.

- **Mixed TCP/UDP on one Service.** With HTTP/3 enabled, the chart renders TCP and UDP entries
  on the same port of one `LoadBalancer` Service. That needs mixed-protocol Service support
  (Kubernetes 1.26+) and the Standard Load Balancer, which is the AKS default; Basic is retired.
- **Client IPs.** The chart does not expose `externalTrafficPolicy`. With the default `Cluster`
  policy, kube-proxy SNATs client addresses, which breaks IP allowlists and rate limiting by
  client. Set `externalTrafficPolicy: Local` with a Kustomize patch or post-renderer.
- **Source restrictions.** The chart does not expose `loadBalancerSourceRanges` either. Patch it
  in, or restrict through the cluster NSG.
- **Application Gateway Ingress Controller** is the wrong front door for Edge (no UDP/QUIC; see
  above).

## Cost drivers

See each blueprint README. In short:
- VMSS: VM size × count, the Standard Load Balancer (rules plus data), Standard public IPs, and
  the NAT gateway (created subnet only).
- PostgreSQL: SKU, HA (roughly ×2), storage and backups.
- Key Vault: operations, one per secret per boot.

## What is unverified

Nothing below has run against a real subscription:
- The Application Health extension's in-guest `/health` probe driving rolling upgrades and
  automatic repair.
- Ubuntu cloud-init merging the two `cloud-config` parts with the declared `merge_type`.
- Whether a Rolling upgrade re-runs cloud-init on existing instances for a custom-data-only
  change. The README says to reimage explicitly.
- IMDS token acquisition and Key Vault reads by the helper, including role-assignment
  propagation delay. The helper retries for 10 minutes.
- Edge's bundled roots validating the Azure PostgreSQL certificate chain under `verify-full`.
- The PostgreSQL role bootstrap statements.
- `main.bicep`: never compiled, never what-if'd, never deployed.
- AKS: values and annotations above, mixed-protocol Service behaviour, and the CSI/External
  Secrets integration.
