#!/usr/bin/env bash
# Validate the observability examples with the official tools, run from pinned images.
#
#   integrations/observability/validate.sh [--chart <path to charts/ferrum-gateway at v1.0.1>]
#
# Checks (each prints PASS/FAIL; the script exits non-zero if any check fails):
#   1. promtool check config          prom/prometheus (digest below)
#   2. otelcol-contrib validate       otel/opentelemetry-collector-contrib (digest below)
#   3. ferrum-edge validate           the otel_tracing plugin example, pinned Edge image (catalog/products/edge.yaml)
#   4. kubeconform -strict            the standalone ServiceMonitor (needs network access to the CRD schema catalog)
#   5. helm template                  the upstream chart with ferrum-gateway-metrics.values.yaml (only with --chart)
# Requires docker; kubeconform and helm are optional (skipped with a notice when absent).
# Docker Desktop on macOS does not share /private/tmp: keep this checkout under a shared path.
set -euo pipefail

PROMETHEUS_IMAGE="docker.io/prom/prometheus:v3.16.0@sha256:e04987641b57704f408e31f6373ba4138ecf27cb4a165d24aabb6c38fddd0f06"
OTELCOL_IMAGE="docker.io/otel/opentelemetry-collector-contrib:0.161.0@sha256:fd328de2552466ad78385e1b1289c3f2402b1c45f265b252aab1955b42845ac1"
EDGE_IMAGE="docker.io/ferrumedge/ferrum-edge:v1.0.1@sha256:c86003cf66cf4906e9c9753f6570525c9b5a477b32eeebdf313a1821e9bce631"
CRD_SCHEMA_LOCATION='https://raw.githubusercontent.com/datreeio/CRDs-catalog/main/{{.Group}}/{{.ResourceKind}}_{{.ResourceAPIVersion}}.json'

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
chart=""
while [[ $# -gt 0 ]]; do
  case "$1" in
    --chart) chart="${2:?--chart needs a path}"; shift 2 ;;
    -h|--help) sed -n '2,15p' "${BASH_SOURCE[0]}"; exit 0 ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
done

command -v docker >/dev/null 2>&1 || { echo "docker is required" >&2; exit 2; }

failures=0
report() { # report <name> <exit code>
  if [[ "$2" -eq 0 ]]; then echo "PASS  $1"; else echo "FAIL  $1 (exit $2)"; failures=$((failures + 1)); fi
}

# promtool checks that credentials_file and ca_file paths exist, so mount placeholder files at the
# paths the example uses. They contain no secret; .work/ is git-ignored.
work="$here/.work"
mkdir -p "$work/prometheus-secrets" "$work/otel-tls"
for f in ferrum-metrics-bearer-token alloy-management-token; do
  printf 'placeholder-not-a-secret-placeholder-not-a-secret\n' > "$work/prometheus-secrets/$f"
done
: > "$work/prometheus-secrets/ferrum-admin-ca.crt"
: > "$work/otel-tls/tls.crt"; : > "$work/otel-tls/tls.key"; : > "$work/otel-tls/backend-ca.crt"

set +e
docker run --rm --network none --read-only \
  -v "$here/prometheus/prometheus.yml:/etc/prometheus/prometheus.yml:ro" \
  -v "$work/prometheus-secrets:/etc/prometheus/secrets:ro" \
  --entrypoint /bin/promtool "$PROMETHEUS_IMAGE" check config /etc/prometheus/prometheus.yml
report "promtool check config prometheus/prometheus.yml" $?

docker run --rm --network none --read-only \
  -v "$here/otel-collector/config.yaml:/etc/otelcol-contrib/config.yaml:ro" \
  -v "$work/otel-tls:/etc/otelcol-contrib/tls:ro" \
  "$OTELCOL_IMAGE" validate --config=/etc/otelcol-contrib/config.yaml
report "otelcol-contrib validate otel-collector/config.yaml" $?

docker run --rm --network none --read-only -e FERRUM_MODE=file \
  -v "$here/otel-collector:/cfg:ro" \
  "$EDGE_IMAGE" validate --mode file --spec /cfg/edge-otel-tracing.plugin-config.example.yaml
report "ferrum-edge validate otel-collector/edge-otel-tracing.plugin-config.example.yaml" $?

if command -v kubeconform >/dev/null 2>&1; then
  kubeconform -strict -summary -schema-location default -schema-location "$CRD_SCHEMA_LOCATION" \
    "$here/prometheus/servicemonitor-edge.yaml"
  report "kubeconform -strict prometheus/servicemonitor-edge.yaml" $?
else
  echo "SKIP  kubeconform not installed"
fi

if [[ -n "$chart" ]]; then
  if command -v helm >/dev/null 2>&1; then
    rendered="$work/ferrum-gateway-metrics.rendered.yaml"
    helm template ferrum-edge "$chart" -n ferrum --kube-version 1.30.0 \
      -f "$here/prometheus/ferrum-gateway-metrics.values.yaml" > "$rendered"
    rc=$?
    if [[ $rc -eq 0 ]]; then
      for kind in ServiceMonitor PrometheusRule; do
        grep -q "^kind: $kind\$" "$rendered" || { echo "rendered chart has no $kind"; rc=1; }
      done
      grep -q 'gateway-overview.json' "$rendered" || { echo "rendered chart has no dashboard ConfigMap"; rc=1; }
    fi
    report "helm template upstream chart with prometheus/ferrum-gateway-metrics.values.yaml" $rc
  else
    echo "SKIP  helm not installed"
  fi
else
  echo "SKIP  helm template (pass --chart <charts/ferrum-gateway at v1.0.1>)"
fi
set -e

if [[ $failures -gt 0 ]]; then
  echo "$failures check(s) failed" >&2
  exit 1
fi
echo "all checks passed"
