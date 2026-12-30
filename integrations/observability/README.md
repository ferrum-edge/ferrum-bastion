# Observability integration

Examples for wiring Ferrum Edge and Ferrum Alloy services into the metrics, tracing and logging stack
a customer already runs. Bastion ships **no** collector, agent, dashboard server or telemetry of its
own (ADR-0001); these are configuration examples for existing tools.

| Path | What it is |
|---|---|
| [`prometheus/prometheus.yml`](prometheus/prometheus.yml) | Scrape jobs: Edge admin `/metrics` (remote HTTPS, loopback, Kubernetes SD) and Alloy management `/metrics`. Tokens only via `credentials_file`. |
| [`prometheus/README.md`](prometheus/README.md) | Prometheus Operator guidance: use the upstream chart's `metrics.serviceMonitor`, alerts and dashboards. |
| [`prometheus/ferrum-gateway-metrics.values.yaml`](prometheus/ferrum-gateway-metrics.values.yaml) | Upstream `ferrum-gateway` chart values enabling ServiceMonitor + PrometheusRule + dashboard ConfigMap (render-checked). |
| [`prometheus/servicemonitor-edge.yaml`](prometheus/servicemonitor-edge.yaml) | Standalone ServiceMonitor, only for Edge deployed without the upstream chart. |
| [`otel-collector/config.yaml`](otel-collector/config.yaml) | OpenTelemetry Collector receiving OTLP/HTTP (TLS, 4318) from Edge (JSON) and Alloy (protobuf). |
| [`otel-collector/edge-otel-tracing.plugin-config.example.yaml`](otel-collector/edge-otel-tracing.plugin-config.example.yaml) | Example Edge `otel_tracing` plugin config. **Customer/GitForgeOps-owned gateway configuration**; Bastion never applies it (ADR-0005). |
| [`loki/README.md`](loki/README.md) | Collecting the JSON stdout logs with promtail or Grafana Alloy (the agent). |
| [`validate.sh`](validate.sh) | Reproduces the validation below. |

## Ownership boundary

Two Edge features these examples depend on are **gateway resources**, not infrastructure:

- the global `prometheus_metrics` plugin (per-proxy request/latency families), and
- the `otel_tracing` (and `stdout_logging` / `loki_logging`) plugins.

They belong in the customer's file-mode resources document or the GitForgeOps repository. Bastion
deploys Edge with the metrics listener, bearer-token Secret and chart ServiceMonitor; it never creates,
changes or prunes plugin configs (ADR-0005). Nexus already creates a namespace-global
`prometheus_metrics` plugin in the namespace it manages (`catalog/products/nexus.yaml`).

## Dashboards are referenced, not copied

- **Foundry already is the gateway dashboard.** Its Dashboard and Metrics pages read Edge
  `/admin/metrics`, `/metrics`, `/metrics/runtime` and `/overload` directly
  (ferrum-foundry v1.0.0 `docs/admin-api-coverage.md:140-149`). Bastion does not duplicate them.
- **Grafana:** the upstream chart ships `charts/ferrum-gateway/dashboards/gateway-overview.json`
  ("Ferrum Gateway Core Overview", uid `ferrum-gateway-core-overview`, 20 panels; sha256
  `24a990189421a2538c84c772326fbbf47606a26c0bdfc712285028fa79453d08` at ferrum-edge `v1.0.1`,
  commit `a2974b9f1594de32fec3722612f899946486a8ab`). It is the only file in that directory at the
  tag. Load it with the chart's `metrics.dashboards.enabled=true` (ConfigMap labelled
  `grafana_dashboard: "1"` for the Grafana sidecar or Grafana Operator) or import it from
  `https://github.com/ferrum-edge/ferrum-edge/blob/v1.0.1/charts/ferrum-gateway/dashboards/gateway-overview.json`.
  Bastion vendors the chart byte-for-byte (ADR-0007) and does not keep a second copy here.
- Foundry and Nexus expose **no** `/metrics` endpoint (`catalog/products/foundry.yaml`,
  `catalog/products/nexus.yaml`: `metrics: none`); monitor them with their health endpoints.

## Ports and paths

| Component | Listener (default) | Path | Auth | Source |
|---|---|---|---|---|
| Edge | admin HTTP `127.0.0.1:9000` | `/metrics` | bearer `FERRUM_METRICS_BEARER_TOKEN`, non-namespaced admin JWT, or `FERRUM_METRICS_ALLOWED_CIDRS`; else 401 | ferrum-edge v1.0.1 `docs/admin_api.md:22-30`, `src/config/env_config.rs:4953,4957` |
| Edge | admin HTTPS `127.0.0.1:9443` (when admin TLS is set) | `/metrics` | same | `src/config/env_config.rs:4954` |
| Edge | admin | `/live` (liveness), `/health` (readiness) | none (detail needs auth) | `docs/admin_api.md:19-20` |
| Edge | outbound | OTLP/HTTP JSON to the `otel_tracing` `endpoint` | optional `authorization`/`headers` (secrets) | `docs/plugins.md:2409-2501` |
| Edge | stdout | runtime events and `stdout_logging` access records, JSON lines | n/a | `docs/plugins.md:675` |
| Alloy service | management `127.0.0.1:9090` | `/metrics`, `/health` | bearer `management.token` (>= 32 chars), always | ferrum-alloy v1.0.0 `docs/security.md:82-94`, `docs/configuration.md:247-263` |
| Alloy service | app `127.0.0.1:8080` (containers: `FERRUM_ALLOY_BIND=0.0.0.0:8080`) and management | `/livez`, `/readyz` | none | `docs/getting-started.md:73-84` |
| Alloy service | outbound | OTLP/HTTP protobuf to `FERRUM_ALLOY_OTLP_ENDPOINT` | `OTEL_EXPORTER_OTLP_*HEADERS` | `docs/configuration.md:97-100,134-144,324-339` |
| OTel Collector | `0.0.0.0:4318` OTLP/HTTP (TLS); `0.0.0.0:13133` health | `/v1/traces` | as configured | this directory |

TLS notes: Edge refuses an `http://` OTLP endpoint unless its host is a loopback IP literal or
`allow_plaintext: true` is set (`docs/plugins.md`, `otel_tracing` `endpoint`). From 1.6.0, Edge refuses that option with
`FERRUM_FIPS_MODE=enforce`, also for an `https://` endpoint. Edge trusts the
collector certificate through the platform roots or `FERRUM_TLS_CA_BUNDLE_PATH`; when that variable
is set it is the **sole** trust anchor for all outbound TLS, including backends
(`docs/configuration.md:965`), so put both the collector CA and your backend CAs in it. How the Alloy
OTLP exporter selects trust roots is not documented upstream; the upstream Alloy end-to-end example
uses a separate cleartext receiver for Alloy inside a private network
(`examples/edge-observability/collector.yaml`), shown commented in `otel-collector/config.yaml`.

## Validation

Run `integrations/observability/validate.sh [--chart <charts/ferrum-gateway at v1.6.0>]`.
Images (multi-arch index digests; Edge is the current suite's):

| Image | Digest |
|---|---|
| `docker.io/prom/prometheus:v3.16.0` | `sha256:e04987641b57704f408e31f6373ba4138ecf27cb4a165d24aabb6c38fddd0f06` |
| `docker.io/otel/opentelemetry-collector-contrib:0.161.0` | `sha256:fd328de2552466ad78385e1b1289c3f2402b1c45f265b252aab1955b42845ac1` (same pin as ferrum-alloy v1.0.0) |
| `docker.io/ferrumedge/ferrum-edge:v1.6.0` | `sha256:ee8f41fba300e079d6955a0a88442904db18722513c74c68d3636b6e3099e076` (catalog/products/edge.yaml) |

Results of the run on 2026-12-06 (macOS arm64, Docker Desktop; image and chart of ferrum-edge
`v1.0.1`):

| Check | Result |
|---|---|
| `promtool check config prometheus/prometheus.yml` | PASS ("valid prometheus config file syntax"). promtool requires every `credentials_file`/`ca_file` to exist; `validate.sh` mounts placeholder files from the git-ignored `.work/`. Without them it fails with `error checking authorization credentials or bearer token file` (confirmed). |
| `otelcol-contrib validate --config otel-collector/config.yaml` | PASS. A deliberately broken pipeline (`otlp/nope`) is rejected, so the check is real. `validate` does not load the TLS files; certificate errors would only show at startup. |
| `ferrum-edge validate --mode file --spec edge-otel-tracing.plugin-config.example.yaml` | PASS ("Validation passed", 1 plugin config). |
| `kubeconform -strict` on `prometheus/servicemonitor-edge.yaml` (CRD schema from the datreeio CRDs-catalog) | PASS (1 valid). |
| `helm template` upstream chart with `prometheus/ferrum-gateway-metrics.values.yaml` | PASS: renders ServiceMonitor (admin-https, bearer from `ferrum-edge-credentials`, CA `ferrum-edge-admin-tls`), PrometheusRule and the dashboard ConfigMap. |

Additional one-off live checks on 2026-12-06 (not part of `validate.sh`; containers removed afterwards):

- **Live scrape.** Edge (v1.0.1, file mode, `FERRUM_METRICS_BEARER_TOKEN` from an env file,
  admin on a private Docker network) scraped by `prom/prometheus` (pinned) with a job shaped like
  `ferrum-edge-loopback` (`credentials_file`): target `up`, 529 series ingested. The same target
  without `authorization` was `down` with `server returned HTTP status 401 Unauthorized`, confirming
  the gate.
- **Plugin example at runtime.** `ferrum-edge run` with the `otel_tracing` example started and
  reported healthy; with no network it only warned that the collector name did not resolve
  (the plugin is fail-open, `docs/plugins.md:2411`).

Not validated: a scrape over admin **TLS**, and end-to-end span delivery from Edge and Alloy into this
collector (the upstream Alloy repository's `examples/edge-observability` exercises that path; this
directory does not repeat it). A minimal file-mode document for `ferrum-edge run` must contain all of
`proxies`, `consumers`, `upstreams` and `plugin_configs` (v1.0.1 `run` fails with
``missing field `plugin_configs` `` otherwise, while `validate` accepts fewer keys).
