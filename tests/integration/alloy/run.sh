#!/usr/bin/env bash
# Integration test for integrations/alloy (the Ferrum Alloy reference service).
#
# Real checks, no mocks:
#   1. cargo fmt --check, clippy -D warnings and a --locked release build of the reference service;
#   2. the binary on loopback: app /livez /readyz /hello, management probes, /health and /metrics
#      with and without the management bearer token, clean SIGTERM shutdown;
#   3. docker build of integrations/alloy/reference-service/Dockerfile and the same probes against
#      the container (non-root 65532, read-only root filesystem, all capabilities dropped);
#   4. the Edge resources snippet validated by the pinned Ferrum Edge image, and the GitForgeOps
#      tree validated by the pinned GitForgeOps image;
#   5. gateway identity end to end: the container runs with integrations/alloy/kubernetes/alloy.toml
#      (TLS, client_auth optional, SPIFFE trust.identities, gateway_required) and the pinned Edge
#      image runs integrations/alloy/edge/resources.snippet.yaml UNCHANGED (the service gets the
#      Kubernetes DNS name as a Docker network alias). Direct callers and an untrusted SPIFFE id
#      get 403; the request through Edge reaches the handler as the verified gateway.
#
# Throwaway CA, certificates and token are generated under tests/integration/alloy/.work/ (inside
# the repository so Docker Desktop can bind-mount them; git-ignored). The containers, the network and
# the image this run created are removed on exit (KEEP_IMAGE=1 keeps the image). The run refuses to
# start while one of their names is in use, a kept image included.
#
# Requires: bash, cargo/rustc (>= 1.94), docker, curl, openssl, python3. Optional: the
# `ferrum-alloy` CLI (ALLOY_CLI_PATH=path, or on PATH) for an offline `ferrum-alloy check` of
# alloy.toml and for comparing edge/ with a fresh export. (Not a FERRUM_ALLOY_* name: Alloy rejects
# unknown FERRUM_ALLOY_* variables at startup, so the service is started with a clean environment below.)
# Network access is needed for the first cargo build and image pulls.
#
# Usage: tests/integration/alloy/run.sh            exit 0 = every check passed, 1 = a check failed
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)"
ALLOY_DIR="${REPO_ROOT}/integrations/alloy"
SERVICE_DIR="${ALLOY_DIR}/reference-service"
WORK="${REPO_ROOT}/tests/integration/alloy/.work"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-${REPO_ROOT}/tests/integration/alloy/target}"

# Pinned upstream images (catalog/products/edge.yaml, catalog/products/gitforgeops.yaml).
EDGE_IMAGE="ferrumedge/ferrum-edge@sha256:94967df3c530313b8b5407debb1c3aafd16c72c265611a59d3aaad7854301973"
GFO_IMAGE="ferrumedge/ferrum-edge-git-forge-ops@sha256:a40290dce4a78b0cc2134f33aaff72ff18acf0932e03a256102d2411cfac5b13"

IMAGE_TAG="bastion-alloy-ref:it"
C_PLAIN="bastion-alloy-it"
C_GW="bastion-alloy-it-gw"
C_EDGE="bastion-alloy-it-edge"
NETWORK="bastion-alloy-it-net"
SERVICE_DNS="reference-service.reference-apps.svc.cluster.local"
GATEWAY_SPIFFE_ID="spiffe://example.org/ns/ferrum/sa/ferrum-gateway"
INTRUDER_SPIFFE_ID="spiffe://example.org/ns/other/sa/intruder"

APP_PORT=38080
MGMT_PORT=39090
GW_APP_PORT=38443
GW_MGMT_PORT=39443
EDGE_PORT=38000

FAILURES=0
LOCAL_PID=""
IMAGE_BUILT=0

log() { printf '\n== %s\n' "$*"; }

check() { # check <name> <expected> <actual>
  if [[ "$2" == "$3" ]]; then
    printf 'PASS  %-58s expected=%s got=%s\n' "$1" "$2" "$3"
  else
    printf 'FAIL  %-58s expected=%s got=%s\n' "$1" "$2" "$3"
    FAILURES=$((FAILURES + 1))
  fi
}

for name in "container ${C_PLAIN}" "container ${C_GW}" "container ${C_EDGE}" "network ${NETWORK}" "image ${IMAGE_TAG}"; do
  if docker "${name%% *}" inspect "${name#* }" >/dev/null 2>&1; then
    echo "run.sh: the Docker ${name} exists already; remove it if it is a leftover of this test" >&2
    exit 1
  fi
done
rm -rf "${WORK}"
mkdir -p "${WORK}/certs"
chmod 0755 "${WORK}"

# Removes by the IDs Docker gave this run, never by name.
# shellcheck disable=SC2329 # invoked by the EXIT trap below
cleanup() {
  local id
  if [[ -n "${LOCAL_PID}" ]] && kill -0 "${LOCAL_PID}" 2>/dev/null; then
    kill -TERM "${LOCAL_PID}" 2>/dev/null || true
    wait "${LOCAL_PID}" 2>/dev/null || true
  fi
  for id in "${WORK}"/*.cid; do
    if [[ -s "${id}" ]]; then docker rm -f "$(cat "${id}")" >/dev/null 2>&1 || true; fi
  done
  if [[ -s "${WORK}/network.id" ]]; then docker network rm "$(cat "${WORK}/network.id")" >/dev/null 2>&1 || true; fi
  if [[ "${IMAGE_BUILT}" == "1" && "${KEEP_IMAGE:-0}" != "1" ]]; then
    docker image rm "${IMAGE_TAG}" >/dev/null 2>&1 || true
  fi
}
trap cleanup EXIT

# status <curl args...>: prints only the HTTP status code (000 when no response).
status() { curl -s -o /dev/null -w '%{http_code}' --max-time 10 "$@" || true; }

wait_for() { # wait_for <url> [curl args...]
  local url=$1; shift
  for _ in $(seq 1 60); do
    if [[ "$(status "$@" "${url}")" == "200" ]]; then return 0; fi
    sleep 0.5
  done
  return 1
}

auth_header() { printf 'Authorization: Bearer %s' "$(cat "${WORK}/management-token")"; }

log "Versions"
rustc --version
cargo --version
docker version --format 'docker server {{.Server.Version}} ({{.Server.Os}}/{{.Server.Arch}})'
openssl version
python3 - "${SERVICE_DIR}/Cargo.lock" <<'PY'
import re, sys
lock = open(sys.argv[1]).read()
m = re.search(r'name = "ferrum-alloy"\nversion = "([^"]+)"\nsource = "([^"]+)"', lock)
print(f"ferrum-alloy {m.group(1)} from {m.group(2)}" if m else "ferrum-alloy not found in Cargo.lock")
PY

log "1. cargo fmt / clippy / build (CARGO_TARGET_DIR=${CARGO_TARGET_DIR})"
(cd "${SERVICE_DIR}" && cargo fmt --check)
check "cargo fmt --check" 0 0
(cd "${SERVICE_DIR}" && cargo clippy --release --locked --all-targets -- -D warnings)
check "cargo clippy -D warnings" 0 0
(cd "${SERVICE_DIR}" && cargo build --release --locked)
check "cargo build --release --locked" 0 0
BIN="${CARGO_TARGET_DIR}/release/reference-service"

# Throwaway management token (>= 32 characters). World-readable on purpose so the container user
# 65532 can read the bind mount on Linux hosts; it protects nothing outside this test.
python3 -c 'import secrets; print(secrets.token_urlsafe(48), end="")' > "${WORK}/management-token"
chmod 0644 "${WORK}/management-token"

log "2. Binary on loopback"
env -i PATH="${PATH}" \
  FERRUM_ALLOY_BIND="127.0.0.1:${APP_PORT}" \
  FERRUM_ALLOY_MANAGEMENT_BIND="127.0.0.1:${MGMT_PORT}" \
  FERRUM_ALLOY_MANAGEMENT_TOKEN_FILE="${WORK}/management-token" \
  "${BIN}" > "${WORK}/local.log" 2>&1 &
LOCAL_PID=$!
wait_for "http://127.0.0.1:${APP_PORT}/livez" || true
check "local app /livez" 200 "$(status "http://127.0.0.1:${APP_PORT}/livez")"
check "local app /readyz" 200 "$(status "http://127.0.0.1:${APP_PORT}/readyz")"
check "local app /hello" 200 "$(status "http://127.0.0.1:${APP_PORT}/hello")"
check "local management /livez (token-free)" 200 "$(status "http://127.0.0.1:${MGMT_PORT}/livez")"
check "local management /readyz (token-free)" 200 "$(status "http://127.0.0.1:${MGMT_PORT}/readyz")"
check "local management /health without token" 401 "$(status "http://127.0.0.1:${MGMT_PORT}/health")"
check "local management /health with token" 200 "$(status -H "$(auth_header)" "http://127.0.0.1:${MGMT_PORT}/health")"
check "local management /metrics with token" 200 "$(status -H "$(auth_header)" "http://127.0.0.1:${MGMT_PORT}/metrics")"
check "local management /health wrong token" 401 "$(status -H 'Authorization: Bearer not-the-token-not-the-token-not-the' "http://127.0.0.1:${MGMT_PORT}/health")"
kill -TERM "${LOCAL_PID}" 2>/dev/null || true
local_exit=0
wait "${LOCAL_PID}" || local_exit=$?
LOCAL_PID=""
check "local SIGTERM exit code" 0 "${local_exit}"

log "3. docker build and container probes"
docker build -q -t "${IMAGE_TAG}" "${SERVICE_DIR}"
IMAGE_BUILT=1
check "docker build" 0 0
check "image user" "65532:65532" "$(docker image inspect -f '{{.Config.User}}' "${IMAGE_TAG}")"
docker run -d --cidfile "${WORK}/plain.cid" --name "${C_PLAIN}" --read-only --cap-drop ALL --security-opt no-new-privileges \
  -p "127.0.0.1:${APP_PORT}:8080" -p "127.0.0.1:${MGMT_PORT}:9090" \
  -e FERRUM_ALLOY_MANAGEMENT_BIND=0.0.0.0:9090 \
  -e FERRUM_ALLOY_MANAGEMENT_TOKEN_FILE=/run/secrets/management-token \
  -v "${WORK}/management-token:/run/secrets/management-token:ro" \
  "${IMAGE_TAG}" >/dev/null
wait_for "http://127.0.0.1:${APP_PORT}/livez" || true
check "container app /livez" 200 "$(status "http://127.0.0.1:${APP_PORT}/livez")"
check "container app /readyz" 200 "$(status "http://127.0.0.1:${APP_PORT}/readyz")"
check "container app /hello" 200 "$(status "http://127.0.0.1:${APP_PORT}/hello")"
check "container management /health without token" 401 "$(status "http://127.0.0.1:${MGMT_PORT}/health")"
check "container management /health with token" 200 "$(status -H "$(auth_header)" "http://127.0.0.1:${MGMT_PORT}/health")"
check "container management /metrics with token" 200 "$(status -H "$(auth_header)" "http://127.0.0.1:${MGMT_PORT}/metrics")"
docker stop -t 40 "${C_PLAIN}" >/dev/null
check "container SIGTERM exit code" 0 "$(docker inspect -f '{{.State.ExitCode}}' "${C_PLAIN}")"
docker logs "${C_PLAIN}" > "${WORK}/container-plain.log" 2>&1
docker rm -f "${C_PLAIN}" >/dev/null

log "4. Throwaway CA and certificates"
(
  cd "${WORK}/certs"
  openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -keyout ca.key -out ca.crt \
    -days 2 -subj "/CN=bastion-alloy-it test CA" \
    -addext "basicConstraints=critical,CA:TRUE" -addext "keyUsage=critical,keyCertSign,cRLSign" 2>/dev/null
  leaf() { # leaf <name> <extendedKeyUsage> <subjectAltName>
    openssl req -new -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -keyout "$1.key" -out "$1.csr" \
      -subj "/CN=$1" 2>/dev/null
    printf 'basicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature\nextendedKeyUsage=%s\nsubjectAltName=%s\n' \
      "$2" "$3" > "$1.ext"
    openssl x509 -req -in "$1.csr" -CA ca.crt -CAkey ca.key -CAcreateserial -days 2 -out "$1.crt" \
      -extfile "$1.ext" 2>/dev/null
    rm -f "$1.csr" "$1.ext"
  }
  leaf server serverAuth "DNS:${SERVICE_DNS},DNS:localhost,IP:127.0.0.1"
  leaf edge-client clientAuth "URI:${GATEWAY_SPIFFE_ID}"
  leaf intruder clientAuth "URI:${INTRUDER_SPIFFE_ID}"
  # Throwaway keys; readable so the non-root container users can read the bind mounts on Linux.
  chmod 0644 ./*.key ./*.crt
)
check "test certificates generated" 0 0

log "5. Edge validates the resources snippet; GitForgeOps validates the tree"
edge_validate=0
docker run --rm --network none --read-only --user "$(id -u):$(id -g)" \
  -v "${ALLOY_DIR}/edge/resources.snippet.yaml:/config/resources.yaml:ro" \
  -v "${WORK}/certs/edge-client.crt:/etc/ferrum/backend-identity/tls.crt:ro" \
  -v "${WORK}/certs/edge-client.key:/etc/ferrum/backend-identity/tls.key:ro" \
  -v "${WORK}/certs/ca.crt:/etc/ferrum/backend-identity/ca.crt:ro" \
  "${EDGE_IMAGE}" validate --mode file --spec /config/resources.yaml > "${WORK}/edge-validate.log" 2>&1 \
  || edge_validate=$?
grep -v '"level":"INFO"' "${WORK}/edge-validate.log" || true
check "ferrum-edge validate --mode file (snippet)" 0 "${edge_validate}"

mkdir -p "${WORK}/gfo-repo"
cp -R "${ALLOY_DIR}/edge/gitforgeops/resources" "${WORK}/gfo-repo/"
gfo_validate=0
docker run --rm --network none --user "$(id -u):$(id -g)" \
  -v "${WORK}/gfo-repo:/repo" \
  -v "${WORK}/certs/edge-client.crt:/etc/ferrum/backend-identity/tls.crt:ro" \
  -v "${WORK}/certs/edge-client.key:/etc/ferrum/backend-identity/tls.key:ro" \
  -v "${WORK}/certs/ca.crt:/etc/ferrum/backend-identity/ca.crt:ro" \
  "${GFO_IMAGE}" validate > "${WORK}/gfo-validate.log" 2>&1 || gfo_validate=$?
grep -v '"level":"INFO"' "${WORK}/gfo-validate.log" || true
check "gitforgeops validate (resources tree)" 0 "${gfo_validate}"

ALLOY_CLI="${ALLOY_CLI_PATH:-$(command -v ferrum-alloy || true)}"
if [[ -n "${ALLOY_CLI}" ]]; then
  alloy_check=0
  (cd "${ALLOY_DIR}/kubernetes" && env -i PATH="${PATH}" \
      FERRUM_ALLOY_MANAGEMENT_TOKEN_FILE="${WORK}/management-token" \
      FERRUM_ALLOY_OTLP_ENABLED=true \
      FERRUM_ALLOY_OTLP_ENDPOINT=http://otel-collector.observability.svc.cluster.local:4318/v1/traces \
      "${ALLOY_CLI}" check --config alloy.toml --features otel,tls,edge) || alloy_check=$?
  check "ferrum-alloy check kubernetes/alloy.toml (+Deployment env)" 0 "${alloy_check}"
  export_check=0
  ALLOY_CLI_PATH="${ALLOY_CLI}" "${ALLOY_DIR}/edge/regenerate.sh" --check || export_check=$?
  check "edge/ is the export of the suite's ferrum-alloy" 0 "${export_check}"
else
  printf 'SKIP  ferrum-alloy check and the comparison of edge/ with a fresh export (no ferrum-alloy CLI; set ALLOY_CLI_PATH)\n'
fi

log "5b. Kubernetes manifests and compose snippet"
if command -v kubectl >/dev/null && command -v kubeconform >/dev/null; then
  kubectl kustomize "${ALLOY_DIR}/kubernetes" > "${WORK}/kubernetes-rendered.yaml"
  kc=0
  kubeconform -strict -ignore-missing-schemas -summary "${WORK}/kubernetes-rendered.yaml" || kc=$?
  check "kubeconform -strict (kustomize output)" 0 "${kc}"
  kc=0
  kubeconform -strict -ignore-missing-schemas -summary \
    "${ALLOY_DIR}/kubernetes/servicemonitor.yaml" "${ALLOY_DIR}/kubernetes/certificates.yaml" || kc=$?
  check "kubeconform (optional CRD files; CRDs are skipped)" 0 "${kc}"
else
  printf 'SKIP  kubeconform (kubectl and kubeconform required)\n'
fi
if docker compose version >/dev/null 2>&1; then COMPOSE=(docker compose); else COMPOSE=(docker-compose); fi
cc=0
"${COMPOSE[@]}" -f "${ALLOY_DIR}/compose/compose.snippet.yaml" config --quiet || cc=$?
check "compose config --quiet (snippet)" 0 "${cc}"

log "6. Verified gateway identity end to end (Edge -> Alloy over mTLS)"
docker network create "${NETWORK}" > "${WORK}/network.id"
docker run -d --cidfile "${WORK}/gateway.cid" --name "${C_GW}" --network "${NETWORK}" --network-alias "${SERVICE_DNS}" \
  --read-only --cap-drop ALL --security-opt no-new-privileges \
  -p "127.0.0.1:${GW_APP_PORT}:8080" -p "127.0.0.1:${GW_MGMT_PORT}:9090" \
  -e FERRUM_ALLOY_CONFIG=/etc/alloy/config/alloy.toml \
  -e FERRUM_ALLOY_MANAGEMENT_TOKEN_FILE=/var/run/secrets/alloy/management-token \
  -v "${ALLOY_DIR}/kubernetes/alloy.toml:/etc/alloy/config/alloy.toml:ro" \
  -v "${WORK}/certs/server.crt:/etc/alloy/tls/tls.crt:ro" \
  -v "${WORK}/certs/server.key:/etc/alloy/tls/tls.key:ro" \
  -v "${WORK}/certs/ca.crt:/etc/alloy/tls/ca.crt:ro" \
  -v "${WORK}/management-token:/var/run/secrets/alloy/management-token:ro" \
  "${IMAGE_TAG}" >/dev/null
TLS=(--cacert "${WORK}/certs/ca.crt")
wait_for "https://127.0.0.1:${GW_APP_PORT}/livez" "${TLS[@]}" || true
check "gateway-mode /livez without client cert (exempt)" 200 "$(status "${TLS[@]}" "https://127.0.0.1:${GW_APP_PORT}/livez")"
check "gateway-mode /hello without client cert" 403 "$(status "${TLS[@]}" "https://127.0.0.1:${GW_APP_PORT}/hello")"
check "gateway-mode /hello with untrusted SPIFFE id" 403 "$(status "${TLS[@]}" \
  --cert "${WORK}/certs/intruder.crt" --key "${WORK}/certs/intruder.key" "https://127.0.0.1:${GW_APP_PORT}/hello")"
check "gateway-mode /hello with gateway SPIFFE id" 200 "$(status "${TLS[@]}" \
  --cert "${WORK}/certs/edge-client.crt" --key "${WORK}/certs/edge-client.key" "https://127.0.0.1:${GW_APP_PORT}/hello")"
check "gateway-mode management /metrics over TLS without token" 401 "$(status "${TLS[@]}" "https://127.0.0.1:${GW_MGMT_PORT}/metrics")"
check "gateway-mode management /metrics over TLS with token" 200 "$(status "${TLS[@]}" -H "$(auth_header)" "https://127.0.0.1:${GW_MGMT_PORT}/metrics")"

docker run -d --cidfile "${WORK}/edge.cid" --name "${C_EDGE}" --network "${NETWORK}" --read-only --cap-drop ALL \
  --security-opt no-new-privileges -p "127.0.0.1:${EDGE_PORT}:8000" \
  -e FERRUM_MODE=file -e FERRUM_FILE_CONFIG_PATH=/config/resources.yaml -e FERRUM_LOG_LEVEL=info \
  -v "${ALLOY_DIR}/edge/resources.snippet.yaml:/config/resources.yaml:ro" \
  -v "${WORK}/certs/edge-client.crt:/etc/ferrum/backend-identity/tls.crt:ro" \
  -v "${WORK}/certs/edge-client.key:/etc/ferrum/backend-identity/tls.key:ro" \
  -v "${WORK}/certs/ca.crt:/etc/ferrum/backend-identity/ca.crt:ro" \
  "${EDGE_IMAGE}" >/dev/null
edge_ready=1
for _ in $(seq 1 60); do
  if docker exec "${C_EDGE}" /app/ferrum-edge health >/dev/null 2>&1; then edge_ready=0; break; fi
  sleep 0.5
done
check "Edge readiness (ferrum-edge health)" 0 "${edge_ready}"
# The upstream's active health check must mark the target healthy first (interval 10 s).
code=000
for _ in $(seq 1 30); do
  code="$(curl -s -o "${WORK}/whoami.json" -D "${WORK}/whoami.headers" -w '%{http_code}' --max-time 10 \
    "http://127.0.0.1:${EDGE_PORT}/reference/whoami" || true)"
  [[ "${code}" == "200" ]] && break
  sleep 1
done
check "through Edge GET /reference/whoami" 200 "${code}"
cat "${WORK}/whoami.json"; echo
check "Alloy saw a verified gateway" true \
  "$(python3 -c 'import json,sys; print(str(json.load(open(sys.argv[1])).get("verified_gateway")).lower())' "${WORK}/whoami.json" 2>/dev/null || echo error)"
check "verified gateway identity" "${GATEWAY_SPIFFE_ID}" \
  "$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1])).get("gateway_identity"))' "${WORK}/whoami.json" 2>/dev/null || echo error)"
check "Edge correlation_id echoes x-request-id" yes \
  "$(grep -qi '^x-request-id:' "${WORK}/whoami.headers" && echo yes || echo no)"
check "through Edge GET /reference/hello" 200 "$(status "http://127.0.0.1:${EDGE_PORT}/reference/hello")"
docker logs "${C_EDGE}" > "${WORK}/edge.log" 2>&1
docker logs "${C_GW}" > "${WORK}/alloy-gateway-mode.log" 2>&1

log "Result"
if [[ "${FAILURES}" -eq 0 ]]; then
  echo "ALL CHECKS PASSED"
  exit 0
fi
echo "${FAILURES} CHECK(S) FAILED (logs in ${WORK})"
exit 1
