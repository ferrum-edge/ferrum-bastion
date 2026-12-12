#!/usr/bin/env bash
# Integration test for integrations/anvil/run-acceptance.sh against a real Ferrum Edge container.
#
#   ANVIL_BIN=/path/to/anvil tests/integration/anvil/run.sh      # or `anvil` on PATH
#
# Starts (all bound to 127.0.0.1, all removed on exit):
#   bastion-anvil-it-backend  busybox httpd on a user-defined network (test backend)
#   bastion-anvil-it-edge     the catalog-pinned Ferrum Edge v1.0.1 image in FILE mode with
#                             fixtures/resources.yaml: proxy HTTP 28061, proxy HTTPS 28062 (throwaway CA
#                             generated here), admin 28063; 28069 must stay closed (ANVIL_IT_*_PORT override)
# then runs run-acceptance.sh in every documented mode and checks its exit codes and report files.
# Requires docker, openssl, curl and jq. Results: .work/<run>/results.md (summarised in RESULTS.md).
# Mounted files live under .work/ because Docker Desktop does not share every host path (e.g. /private/tmp).
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo="$(cd "$here/../../.." && pwd)"
acceptance="$repo/integrations/anvil/run-acceptance.sh"

# Pinned images. The Edge digest must equal catalog/products/edge.yaml (checked below).
readonly EDGE_DIGEST="sha256:c86003cf66cf4906e9c9753f6570525c9b5a477b32eeebdf313a1821e9bce631"
readonly EDGE_IMAGE="docker.io/ferrumedge/ferrum-edge@${EDGE_DIGEST}"
# Test-only backend (busybox httpd), multi-arch index digest resolved 2026-12-06.
readonly BACKEND_IMAGE="docker.io/library/busybox@sha256:a46257e06c82ad85242d0d38077d0a52d9896389ca60a1a59d3463db586e5fa4"
readonly NET="bastion-anvil-it-net"
readonly EDGE="bastion-anvil-it-edge"
readonly BACKEND="bastion-anvil-it-backend"
# Host ports (127.0.0.1 only); override when they collide with something else on the host.
readonly HTTP_PORT="${ANVIL_IT_HTTP_PORT:-28061}" HTTPS_PORT="${ANVIL_IT_HTTPS_PORT:-28062}"
readonly ADMIN_PORT="${ANVIL_IT_ADMIN_PORT:-28063}" CLOSED_PORT="${ANVIL_IT_CLOSED_PORT:-28069}"

for tool in docker openssl curl jq; do
  command -v "$tool" >/dev/null 2>&1 || { echo "run.sh: $tool is required" >&2; exit 2; }
done
grep -q "$EDGE_DIGEST" "$repo/catalog/products/edge.yaml" || { echo "run.sh: Edge digest differs from catalog/products/edge.yaml" >&2; exit 2; }

if [[ -n "${ANVIL_BIN:-}" ]]; then
  anvil_bin="$ANVIL_BIN"
else
  anvil_bin="$(command -v anvil || true)"
fi
[[ -n "$anvil_bin" && -x "$anvil_bin" ]] || { echo "run.sh: set ANVIL_BIN or put anvil on PATH (integrations/anvil/INSTALL.md)" >&2; exit 2; }
export ANVIL_BIN="$anvil_bin"

run_id="run-$(date -u +%Y%m%dT%H%M%SZ)"
work="$here/.work/$run_id"
mkdir -p "$work/cfg" "$work/reports"
results="$work/results.md"

cleanup() {
  docker rm -f "$EDGE" "$BACKEND" >/dev/null 2>&1 || true
  docker network rm "$NET" >/dev/null 2>&1 || true
  # The throwaway server key is not evidence; the CA certificate and reports are kept.
  rm -f "${work:-/nonexistent}/cfg/tls.key"
}
trap cleanup EXIT
cleanup

# --- throwaway evaluation CA and server certificate (localhost, 127.0.0.1) ----------------------
(
  cd "$work/cfg"
  # PKCS#8 with a named curve from both OpenSSL 3 and LibreSSL (/usr/bin/openssl on macOS): Edge v1.0.1
  # refuses LibreSSL's default explicit-parameter EC keys ("failed to parse private key"), and rustls
  # (Anvil) refuses LibreSSL 3.3's default SHA-1 signatures, hence -sha256 below.
  openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256 -pkeyopt ec_param_enc:named_curve -out ca.key 2>/dev/null
  openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256 -pkeyopt ec_param_enc:named_curve -out tls.key 2>/dev/null
  printf 'basicConstraints=critical,CA:TRUE\nkeyUsage=critical,keyCertSign,cRLSign\n' >ca.cnf
  openssl req -new -key ca.key -subj "/CN=bastion-anvil-it throwaway CA" -out ca.csr 2>/dev/null
  openssl x509 -req -sha256 -in ca.csr -signkey ca.key -out ca.crt -days 1 -extfile ca.cnf 2>/dev/null
  openssl req -new -key tls.key -subj "/CN=localhost" -out tls.csr 2>/dev/null
  printf 'subjectAltName=DNS:localhost,IP:127.0.0.1\nbasicConstraints=CA:FALSE\nkeyUsage=critical,digitalSignature\nextendedKeyUsage=serverAuth\n' >ext.cnf
  openssl x509 -req -sha256 -in tls.csr -CA ca.crt -CAkey ca.key -CAcreateserial -out tls.crt -days 1 -extfile ext.cnf 2>/dev/null
  rm -f ca.key ca.csr ca.cnf tls.csr ext.cnf ca.srl
)
cp "$here/fixtures/resources.yaml" "$work/cfg/resources.yaml"

# --- containers ---------------------------------------------------------------------------------
docker network create "$NET" >/dev/null
docker run -d --name "$BACKEND" --network "$NET" --read-only --tmpfs /www --cap-drop ALL \
  "$BACKEND_IMAGE" sh -c 'echo ok > /www/index.html && exec httpd -f -p 8080 -h /www' >/dev/null
# FERRUM_MODE=file must be explicit: the official image sets FERRUM_MODE=database (Dockerfile.release).
docker run -d --name "$EDGE" --network "$NET" --read-only --tmpfs /tmp --cap-drop ALL \
  --security-opt no-new-privileges --user "$(id -u):$(id -g)" \
  -e FERRUM_MODE=file -e FERRUM_FILE_CONFIG_PATH=/cfg/resources.yaml -e FERRUM_LOG_LEVEL=info \
  -e FERRUM_ADMIN_BIND_ADDRESS=0.0.0.0 \
  -e FERRUM_FRONTEND_TLS_CERT_PATH=/cfg/tls.crt -e FERRUM_FRONTEND_TLS_KEY_PATH=/cfg/tls.key \
  -p "127.0.0.1:${HTTP_PORT}:8000" -p "127.0.0.1:${HTTPS_PORT}:8443" -p "127.0.0.1:${ADMIN_PORT}:9000" \
  -v "$work/cfg:/cfg:ro" "$EDGE_IMAGE" run >/dev/null

ready=false
for _ in $(seq 1 30); do
  if docker exec "$EDGE" /app/ferrum-edge health >/dev/null 2>&1; then ready=true; break; fi
  sleep 1
done
if [[ "$ready" != true ]]; then
  docker logs "$EDGE" 2>&1 | tail -20 >&2
  echo "run.sh: Edge did not become ready" >&2
  exit 1
fi

{
  echo "# Anvil integration run $run_id"
  echo
  echo "- anvil: \`$("$anvil_bin" --version)\` ($anvil_bin)"
  echo "- edge: \`$EDGE_IMAGE\` ($(docker exec "$EDGE" /app/ferrum-edge version 2>/dev/null | head -n 1))"
  echo "- host: $(uname -s) $(uname -m)"
  echo "- curl check: http /acceptance/ -> $(curl -s -o /dev/null -w '%{http_code}' "http://127.0.0.1:${HTTP_PORT}/acceptance/"), unrouted -> $(curl -s -o /dev/null -w '%{http_code}' "http://127.0.0.1:${HTTP_PORT}/ferrum-bastion-acceptance-probe"), https (CA) -> $(curl -s --cacert "$work/cfg/ca.crt" -o /dev/null -w '%{http_code}' "https://127.0.0.1:${HTTPS_PORT}/acceptance/")"
  echo
  echo "| case | expected | actual | reports | result |"
  echo "|---|---|---|---|---|"
} >"$results"

failures=0
# case NAME EXPECTED [VAR=value ...] -- run-acceptance.sh args...
case_run() {
  local name="$1" expected="$2"
  shift 2
  local -a envs=()
  while (($# > 0)) && [[ "$1" != "--" ]]; do envs+=("$1"); shift; done
  shift
  local dir="$work/reports/$name" rc=0 files verdict
  if ((${#envs[@]} > 0)); then
    env "${envs[@]}" "$acceptance" "$@" --report-dir "$dir" >"$work/reports/$name.out" 2>&1 || rc=$?
  else
    "$acceptance" "$@" --report-dir "$dir" >"$work/reports/$name.out" 2>&1 || rc=$?
  fi
  files="$( (cd "$dir" 2>/dev/null && find . -maxdepth 1 -type f -exec basename {} \; | sort | tr '\n' ' ') || true)"
  if [[ "$rc" == "$expected" ]]; then verdict="PASS"; else verdict="FAIL"; failures=$((failures + 1)); fi
  printf '| %s | %s | %s | %s | %s |\n' "$name" "$expected" "$rc" "${files:-none}" "$verdict" >>"$results"
  printf '%-34s expected %s got %s  %s\n' "$name" "$expected" "$rc" "$verdict"
}

http="http://127.0.0.1:${HTTP_PORT}"
https="https://127.0.0.1:${HTTPS_PORT}"
admin="http://127.0.0.1:${ADMIN_PORT}"
sample="$here/fixtures/sample-routes.openapi.yaml"
unrouted="$here/fixtures/unrouted.openapi.yaml"

# Contract and caps (no traffic).
case_run no-anvil 6 PATH=/usr/bin:/bin ANVIL_BIN= -- --base-url "$http"
case_run missing-base-url 3 --
case_run bad-base-url 3 -- --base-url "http://user:pw@127.0.0.1:${HTTP_PORT}"
case_run load-without-authorization 3 BASTION_ANVIL_OPENAPI="$sample" -- --base-url "$http" --load --vus 2 --duration 5 --max-rps 20
case_run load-vus-over-cap 3 BASTION_ANVIL_OPENAPI="$sample" -- --base-url "$http" --load --i-am-authorized --vus 501 --duration 5 --max-rps 20
case_run load-duration-over-cap 3 BASTION_ANVIL_OPENAPI="$sample" -- --base-url "$http" --load --i-am-authorized --vus 2 --duration 3601 --max-rps 20
case_run load-rps-over-cap 3 BASTION_ANVIL_OPENAPI="$sample" -- --base-url "$http" --load --i-am-authorized --vus 2 --duration 5 --max-rps 10001
case_run load-with-bundled-suite 3 -- --base-url "$http" --load --i-am-authorized --vus 2 --duration 5 --max-rps 20

# Real runs against the gateway.
case_run bundled-http 0 -- --base-url "$http"
case_run bundled-http-admin-health 0 BASTION_ANVIL_ADMIN_URL="$admin" -- --base-url "$http"
case_run admin-health-unreachable 1 BASTION_ANVIL_ADMIN_URL="http://127.0.0.1:${CLOSED_PORT}" -- --base-url "$http"
case_run bundled-https-untrusted 1 -- --base-url "$https"
case_run bundled-https-ca-file 0 BASTION_ANVIL_CA_FILE="$work/cfg/ca.crt" -- --base-url "$https"
case_run custom-routes-http 0 BASTION_ANVIL_OPENAPI="$sample" -- --base-url "$http"
case_run custom-routes-https 0 BASTION_ANVIL_OPENAPI="$sample" BASTION_ANVIL_CA_FILE="$work/cfg/ca.crt" -- --base-url "$https"
case_run custom-unrouted 1 BASTION_ANVIL_OPENAPI="$unrouted" -- --base-url "$http"
case_run custom-unrouted-fail-on-transport 0 BASTION_ANVIL_OPENAPI="$unrouted" BASTION_ANVIL_FAIL_ON=transport -- --base-url "$http"
case_run proxy-unreachable 1 -- --base-url "http://127.0.0.1:${CLOSED_PORT}"
case_run load-after-failed-acceptance 1 BASTION_ANVIL_OPENAPI="$unrouted" -- --base-url "$http" --load --i-am-authorized --vus 2 --duration 5 --max-rps 20
case_run load-bounded 0 BASTION_ANVIL_OPENAPI="$sample" -- --base-url "$http" --load --i-am-authorized --vus 2 --duration 5 --max-rps 20

# Evidence from the reports.
{
  echo
  echo "## Report details"
  echo
  for c in bundled-http-admin-health custom-routes-https custom-unrouted; do
    j="$work/reports/$c/proxy-acceptance.json"
    [[ -f "$j" ]] && echo "- $c proxy steps: \`$(jq -c '[.iterations[0].steps[] | {name, url, http_status, status, failed_dimensions}]' "$j")\`"
  done
  j="$work/reports/bundled-http-admin-health/admin-health.json"
  [[ -f "$j" ]] && echo "- admin-health steps: \`$(jq -c '[.iterations[0].steps[] | {name, http_status, status}]' "$j")\`"
  j="$work/reports/bundled-https-untrusted/proxy-acceptance.json"
  [[ -f "$j" ]] && echo "- bundled-https-untrusted: \`$(jq -c '[.iterations[0].steps[] | {transport, summary}]' "$j")\`"
  j="$work/reports/load-bounded/load.json"
  [[ -f "$j" ]] && echo "- load-bounded load.json: \`$(jq -c '{completion, partial, achieved_rate_per_sec, counts: {started: .counts.started, completed: .counts.completed, dropped: .counts.dropped, application_failures: .counts.application_failures, transport_failures: .counts.transport_failures}}' "$j")\`"
  j="$work/reports/load-bounded/summary.json"
  [[ -f "$j" ]] && echo "- load-bounded summary.json load: \`$(jq -c '.load' "$j")\`"
  j="$work/reports/load-after-failed-acceptance/summary.json"
  [[ -f "$j" ]] && echo "- load-after-failed-acceptance exitCodes: \`$(jq -c '.exitCodes' "$j")\`"
  for c in bundled-http custom-routes-http; do
    x="$work/reports/$c/proxy-acceptance.junit.xml"
    [[ -f "$x" ]] && echo "- $c JUnit: $(grep -c '<testcase' "$x") testcase(s), $(grep -c '<failure' "$x" || true) failure(s)"
  done
  echo
  echo "Failures: $failures"
} >>"$results"

echo "results: $results"
exit $((failures > 0 ? 1 : 0))
