# Prometheus scraping for Ferrum Edge and Ferrum Alloy

| File | Use it when |
|---|---|
| [`prometheus.yml`](prometheus.yml) | Plain Prometheus (VM, Compose host, or Kubernetes without the Prometheus Operator). |
| [`ferrum-gateway-metrics.values.yaml`](ferrum-gateway-metrics.values.yaml) | Kubernetes with the upstream `ferrum-gateway` chart and the Prometheus Operator. **Preferred.** |
| [`servicemonitor-edge.yaml`](servicemonitor-edge.yaml) | Kubernetes with the Operator, but Edge deployed without the upstream chart. |

## What Edge exposes

- `/metrics` (Prometheus text) is served on the **admin listener**; there is no metrics port
  (`docs/admin_metrics.md:9-16` at ferrum-edge v1.0.1). The admin listener binds `127.0.0.1` by
  default, so a remote scrape needs `FERRUM_ADMIN_BIND_ADDRESS` (chart: `admin.bindAddress`).
- Unauthenticated scrapes get `401`. Authorize with **one** of: `FERRUM_METRICS_BEARER_TOKEN`
  (>= 32 characters), a non-namespaced admin JWT, or a source IP in `FERRUM_METRICS_ALLOWED_CIDRS`
  (`docs/configuration.md:180-181`, `docs/admin_api.md:22-30`). Prefer the dedicated bearer token:
  it grants metrics and detailed health only, not admin writes. A namespace-bounded JWT gets `403`.
- Send the token only over admin HTTPS when the scrape leaves the host. The upstream chart enforces
  this: it refuses to render bearer authorization without admin HTTPS and a `tlsConfig`, and refuses
  `insecureSkipVerify: true` with a bearer token (`charts/ferrum-gateway/templates/metrics-servicemonitor.yaml`).
- Per-proxy request/latency families exist only while one **global** `prometheus_metrics` plugin is
  enabled (`docs/admin_metrics.md`, `docs/plugins.md:1739`). That plugin is gateway configuration:
  the customer or GitForgeOps adds it; Bastion never writes it (ADR-0005). Process-wide families
  (TLS expiry, overload, connection limiters, unmatched requests) are always present.
- Nexus creates a namespace-global `prometheus_metrics` plugin on startup if it is missing
  (`catalog/products/nexus.yaml` `startupSideEffects`), so do not add a second one in a namespace
  Nexus manages (at most one enabled instance per process, `docs/plugins.md:1739-1750`).

## Prometheus Operator: use the upstream chart

The upstream chart renders a `ServiceMonitor`, a `PrometheusRule` and the Grafana dashboard
ConfigMap itself. Bastion does not duplicate them. Keys (`charts/ferrum-gateway/values.yaml` at
`v1.0.1`):

| Key | Default | Notes |
|---|---|---|
| `metrics.enabled` | `false` | master switch for the three objects below (line 611) |
| `metrics.allowedCidrs` | `""` | `FERRUM_METRICS_ALLOWED_CIDRS` (line 614) |
| `metrics.bearerToken.existingSecret.{name,key}` | `""` / `metrics-bearer-token` | wires `FERRUM_METRICS_BEARER_TOKEN` and the ServiceMonitor `authorization` (lines 615-620) |
| `metrics.serviceMonitor.{enabled,interval,scrapeTimeout,labels,annotations,tlsConfig}` | `true`, `30s`, `10s`, `{}`, `{}`, `{}` | needs `admin.service.enabled=true`, a non-loopback `admin.bindAddress`, and allowedCidrs or a bearer Secret (lines 621-645) |
| `metrics.alerts.*` | `enabled: true` | PrometheusRule thresholds and `runbookBaseUrl` (lines 646-679) |
| `metrics.dashboards.{enabled,configMapName,labels,annotations,sidecarLabel,sidecarLabelValue}` | `false`, `""`, `{}`, `{}`, `grafana_dashboard`, `"1"` | ConfigMap for the Grafana sidecar or Grafana Operator (lines 680-698) |

When Bastion deploys the chart and `observability.prometheus.enabled` is true, it writes these keys
itself (render contract section 3.1, `metrics.*`) from that block of the stack (`serviceMonitor`,
`alerts`, `dashboards`, `allowedCidrs`). For `serviceMonitor: true` it also enables the admin
ClusterIP Service on a non-loopback listener (`admin.service.enabled`, `admin.bindAddress: 0.0.0.0`)
of a standalone gateway or a control plane, because the ServiceMonitor scrapes through that Service.
That needs admin TLS (`products.edge.admin.tls`), except when Foundry or Nexus uses the admin API
and no metrics bearer token (`spec.secrets.edgeMetricsBearer`) is set: then the ServiceMonitor
scrapes the plaintext listener those products already use. Otherwise it is disabled with warning
BST-4106, since Bastion exposes a plaintext admin listener only for Foundry and Nexus and the chart
never sends the bearer token over plaintext. The Edge NetworkPolicy still admits the admin port only
from Foundry and Nexus pods (BST-4107): add a NetworkPolicy of your own that admits your Prometheus
pods to the admin port (9443 with admin TLS); NetworkPolicies add up. Setting
`networkPolicy.allowedNamespaceSelectors` instead does not work for a release that admits Foundry or
Nexus: the chart combines namespace and pod selectors (AND), so those pods, in the release's own
namespace, would lose the admin port.

The data-plane release of a control-plane/data-plane stack gets no ServiceMonitor (BST-4106): its
pods keep the admin API on loopback and hold no admin TLS key. Bastion offers no way to scrape them.
To read `/metrics` of one data plane, forward a local port to the pod's admin listener
(`kubectl port-forward pod/<ferrum-dp pod> 9000:9000`) and send the metrics bearer token.

`ferrum-gateway-metrics.values.yaml` shows a complete, render-checked combination
for applying the chart without Bastion: TLS-only admin (`ports.adminHttp: 0`, because database and cp
modes refuse a non-loopback plaintext admin listener), bearer token from the
`ferrum-edge-credentials` Secret, CA from `ferrum-edge-admin-tls`, and a NetworkPolicy limiting the
admin ports to the `monitoring` namespace. Set `metrics.serviceMonitor.labels` to whatever your
Prometheus `serviceMonitorSelector` matches.

Use [`servicemonitor-edge.yaml`](servicemonitor-edge.yaml) only when Edge runs without the chart; it
mirrors the endpoint the chart renders.

## Ferrum Alloy services

Alloy serves `/metrics` on its management listener (`127.0.0.1:9090` by default) and always requires
`Authorization: Bearer <management.token>`, even on loopback; supply the token to the service with
`FERRUM_ALLOY_MANAGEMENT_TOKEN_FILE` and to Prometheus with `credentials_file` pointing at the same
content (ferrum-alloy v1.0.0 `docs/configuration.md:247-263`, `docs/security.md:82-94`). Scrapes
count against the management rate limit (default 10 rps per client).
